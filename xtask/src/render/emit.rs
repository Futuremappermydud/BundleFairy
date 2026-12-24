//! Round-trips the corpus through DXBC, without changing its clip space.

use super::*;

use bundle_fairy_shader::{
    emit::{self, EmittedStage, Options, SharedBuffer, Stereo},
    ir::{self, BufferLayout, CameraNames, MemberLayout, Module, Scalar, StageInput},
};
use bundle_fairy_unity::ShaderBinding;

const CAMERAS: CameraNames<'static> = CameraNames {
    matrices: &[
        ("glstate_matrix_projection", "unity_StereoMatrixP"),
        ("unity_MatrixV", "unity_StereoMatrixV"),
        ("unity_MatrixInvV", "unity_StereoMatrixInvV"),
        ("unity_MatrixVP", "unity_StereoMatrixVP"),
        ("unity_CameraProjection", "unity_StereoCameraProjection"),
        (
            "unity_CameraInvProjection",
            "unity_StereoCameraInvProjection",
        ),
        ("unity_WorldToCamera", "unity_StereoWorldToCamera"),
        ("unity_CameraToWorld", "unity_StereoCameraToWorld"),
    ],
    position: "_WorldSpaceCameraPos",
    eye: "unity_StereoEyeIndex",
};
const MODES: [Stereo; 3] = [Stereo::Mono, Stereo::Instanced, Stereo::SinglePass];

struct Variant {
    name: String,
    before: [Option<ShaderProgram>; 4],
    screens: BTreeSet<String>,
    stereo_source: bool,
    tessellated: bool,
}

struct DrawCase<'a> {
    source: &'a Variant,
    after: [Option<ShaderProgram>; 4],
}

pub fn run() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let renderer = build(&root, &work)?;
    let mut variants = Vec::new();
    let mut seen = HashSet::new();
    let mut failures = Vec::new();
    let manifest = fs::read_to_string(root.join("corpus/manifest.toml"))?;
    for asset in toml::from_str::<crate::Manifest>(&manifest)?.asset {
        let data = crate::verified(&asset)?;
        for (_, bundle) in crate::rewrite::bundles(&data)? {
            collect(&bundle, asset.id, &mut variants, &mut seen, &mut failures)?;
        }
    }
    println!(
        "{} distinct pairs, {} shader blobs excluded",
        variants.len(),
        failures.len()
    );
    for mode in MODES {
        let mut cases = Vec::new();
        let mut rejected = BTreeMap::new();
        let mut skipped = 0;
        for variant in &variants {
            if mode != Stereo::Mono && variant.stereo_source {
                skipped += 1;
                continue;
            }
            match translate(variant, mode) {
                Ok(after) => cases.push(DrawCase {
                    source: variant,
                    after,
                }),
                Err(error) => {
                    *rejected.entry(error.to_string()).or_insert(0) += 1;
                    failures.push(format!("{mode:?} {}: {error:#}", variant.name));
                }
            }
        }
        println!(
            "{mode:?}: {} tried, {} emitted, {skipped} already stereo",
            variants.len() - skipped,
            cases.len()
        );
        for (reason, count) in rejected {
            println!("  {count} {reason}");
        }
        draw_all(&renderer, &work, &cases, mode, &mut failures)?;
    }
    fs::write(work.join("emit-failures.txt"), failures.join("\n"))?;
    Ok(())
}

fn collect(
    bundle: &[u8],
    id: u32,
    variants: &mut Vec<Variant>,
    seen: &mut HashSet<[[u8; 16]; 2]>,
    failures: &mut Vec<String>,
) -> Result<()> {
    let limits = Limits::default();
    let shaders = BTreeMap::from_iter(shaders(bundle)?);
    for shader in shaders.values() {
        let platform = shader.field("platforms")?.as_array().unwrap_or_default();
        if !platform.iter().any(|platform| platform.as_u64() == Some(4)) {
            continue;
        }
        let form = shader.field("m_ParsedForm")?;
        let name = form.field("m_Name")?.as_str().unwrap_or_default();
        let programs = match programs(shader, &limits) {
            Ok(programs) => programs,
            Err(error) => {
                failures.push(format!("{id} {name}: {error:#}"));
                continue;
            }
        };
        let passes = passes(shader)?;
        let mut screens = BTreeSet::from([
            "_GrabTexture".into(),
            "_CameraDepthTexture".into(),
            "_CameraDepthNormalsTexture".into(),
            "_CameraMotionVectorsTexture".into(),
        ]);
        for pass in &passes {
            if pass.get("m_Type").and_then(Value::as_i64) == Some(2)
                && let Some(name) = pass.get("m_TextureName").and_then(Value::as_str)
            {
                screens.insert(name.into());
            }
        }
        for (index, pass) in passes.into_iter().enumerate() {
            let vertex = by_keywords(pass, "progVertex", &programs)?;
            let pixel = by_keywords(pass, "progFragment", &programs)?;
            let tessellated = !by_keywords(pass, "progHull", &programs)?.is_empty()
                || !by_keywords(pass, "progDomain", &programs)?.is_empty();
            let combinations: BTreeSet<_> = vertex.keys().chain(pixel.keys()).collect();
            for words in combinations {
                let (Some(vs), Some(ps)) = (matching(&vertex, words), matching(&pixel, words))
                else {
                    continue;
                };
                if !seen.insert([
                    Md5::digest(container(vs)?).into(),
                    Md5::digest(container(ps)?).into(),
                ]) {
                    continue;
                }
                let stereo_source = words.contains("UNITY_SINGLE_PASS_STEREO")
                    || words.contains("STEREO_INSTANCING_ON");
                let mut screens = screens.clone();
                if words.contains("SHADOWS_SCREEN") {
                    screens.insert("_ShadowMapTexture".into());
                }
                let words = words.iter().cloned().collect::<Vec<_>>().join(" ");
                variants.push(Variant {
                    name: format!("{id} {name} pass {index} [{words}]"),
                    before: [Some(vs.clone()), None, None, Some(ps.clone())],
                    screens,
                    stereo_source,
                    tessellated,
                });
            }
        }
    }
    Ok(())
}

fn by_keywords<'a>(
    pass: &Value,
    stage: &str,
    programs: &'a [ShaderProgram],
) -> Result<BTreeMap<BTreeSet<String>, &'a ShaderProgram>> {
    let Some(records) = pass.get(stage).and_then(|stage| stage.get("m_SubPrograms")) else {
        return Ok(BTreeMap::new());
    };
    let mut found = BTreeMap::new();
    for item in records.as_array().context("no programs")? {
        let index = item.field("m_BlobIndex")?.as_u64().context("index")? as usize;
        let program = programs.get(index).context("no such program")?;
        let keywords = program
            .keywords
            .iter()
            .chain(program.local_keywords.iter().flatten())
            .cloned()
            .collect();
        found.insert(keywords, program);
    }
    Ok(found)
}

fn matching<'a>(
    programs: &BTreeMap<BTreeSet<String>, &'a ShaderProgram>,
    words: &BTreeSet<String>,
) -> Option<&'a ShaderProgram> {
    programs
        .iter()
        .filter(|(candidate, _)| candidate.is_subset(words))
        .max_by_key(|(candidate, _)| candidate.len())
        .map(|(_, program)| *program)
}

fn container(program: &ShaderProgram) -> Result<&[u8]> {
    let start = program.code.windows(4).position(|bytes| bytes == b"DXBC");
    Ok(&program.code[start.context("no DXBC in program")?..])
}

fn lower(program: &ShaderProgram) -> Result<Module> {
    let mut buffers = Vec::new();
    let mut resources = Vec::new();
    for binding in &program.bindings {
        let slot = u32::try_from(binding.register)?;
        match binding.kind {
            ShaderBindingKind::ConstantBuffer(_) => {
                let buffer = program
                    .buffers
                    .iter()
                    .find(|buffer| buffer.name == binding.name)
                    .with_context(|| format!("no buffer {}", binding.name))?;
                let element_rows = match buffer.structs.as_slice() {
                    [] => None,
                    [item]
                        if item.offset == 0
                            && item.size % 16 == 0
                            && buffer.parameters.is_empty() =>
                    {
                        Some(u32::try_from(item.size / 16)?)
                    }
                    _ => bail!("unsupported structure in {}", buffer.name),
                };
                let members = buffer
                    .parameters
                    .iter()
                    .map(|item| {
                        Ok(MemberLayout {
                            name: item.name.clone(),
                            offset: u32::try_from(item.offset)?,
                            scalar: if item.component == 0 {
                                Scalar::Float
                            } else {
                                Scalar::Int
                            },
                            columns: u8::try_from(item.columns)?,
                            is_matrix: item.is_matrix != 0,
                            array_size: u32::try_from(item.array_size)?,
                        })
                    })
                    .collect::<Result<_>>()?;
                buffers.push(BufferLayout {
                    slot,
                    name: buffer.name.clone(),
                    members,
                    element_rows,
                });
            }
            ShaderBindingKind::Texture { .. } | ShaderBindingKind::Other { kind: 2, .. } => {
                resources.push((slot, binding.name.clone()))
            }
            _ => {}
        }
    }
    Ok(ir::lower(&StageInput {
        container: container(program)?,
        buffers,
        resources,
        projections: &["glstate_matrix_projection", "unity_MatrixVP"],
    })?)
}

fn translate(variant: &Variant, mode: Stereo) -> Result<[Option<ShaderProgram>; 4]> {
    let vertex = variant.before[0].as_ref().context("no vertex stage")?;
    let pixel = variant.before[3].as_ref().context("no pixel stage")?;
    let (mut vs, mut ps) = (lower(vertex)?, lower(pixel)?);
    ensure!(
        !variant.tessellated,
        "tessellation requires hull and domain stages"
    );
    if mode != Stereo::Mono {
        let screen = |name: &str| variant.screens.contains(name);
        ir::multiview(&mut vs, &CAMERAS, screen)?;
        ir::multiview(&mut ps, &CAMERAS, screen)?;
    }
    let mut shared: BTreeMap<String, SharedBuffer> = BTreeMap::new();
    for program in [vertex, pixel] {
        for buffer in &program.buffers {
            if buffer.name.is_empty() || buffer.name == "$Globals" || !buffer.structs.is_empty() {
                continue;
            }
            let size = u32::try_from(buffer.size)?.next_multiple_of(16);
            let entry = shared
                .entry(buffer.name.clone())
                .or_insert_with(|| SharedBuffer {
                    layout: BufferLayout {
                        slot: 0,
                        name: buffer.name.clone(),
                        members: Vec::new(),
                        element_rows: None,
                    },
                    size,
                });
            entry.size = entry.size.max(size);
            for item in &buffer.parameters {
                if entry
                    .layout
                    .members
                    .iter()
                    .any(|known| known.name == item.name)
                {
                    continue;
                }
                entry.layout.members.push(MemberLayout {
                    name: item.name.clone(),
                    offset: u32::try_from(item.offset)?,
                    scalar: if item.component == 0 {
                        Scalar::Float
                    } else {
                        Scalar::Int
                    },
                    columns: u8::try_from(item.columns)?,
                    is_matrix: item.is_matrix != 0,
                    array_size: u32::try_from(item.array_size)?,
                });
            }
        }
    }
    let emitted = emit::emit(
        &vs,
        &ps,
        &Options {
            stereo: mode,
            shader_model_5: false,
            screen_textures: variant.screens.iter().cloned().collect(),
            layouts: shared.into_values().collect(),
        },
    )?;
    Ok([
        Some(metadata(vertex, emitted.vertex)?),
        None,
        None,
        Some(metadata(pixel, emitted.pixel)?),
    ])
}

fn metadata(source: &ShaderProgram, stage: EmittedStage) -> Result<ShaderProgram> {
    let mut program = source.with_code(source.kind, stage.container);
    program.buffers.clear();
    for buffer in stage.buffers {
        let parameters = buffer
            .members
            .into_iter()
            .map(|member| ShaderParameter {
                name: member.name,
                component: i32::from(member.scalar != Scalar::Float),
                rows: if member.is_matrix { 4 } else { 1 },
                columns: i32::from(member.columns),
                is_matrix: i32::from(member.is_matrix),
                array_size: member.array_size as i32,
                offset: member.offset as i32,
            })
            .collect();
        let structs = if buffer.element_rows.is_some() {
            source
                .buffers
                .iter()
                .find(|old| old.name == buffer.name)
                .context("missing instancing parameters")?
                .structs
                .clone()
        } else {
            Vec::new()
        };
        program.bindings.push(ShaderBinding {
            name: buffer.name.clone(),
            register: buffer.slot as i32,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
        program.buffers.push(ConstantBufferInfo {
            name: buffer.name,
            parameters,
            structs,
            size: buffer.size as i32,
        });
    }
    for binding in stage.textures {
        program.bindings.push(ShaderBinding {
            name: binding.texture.name,
            register: binding.register as i32,
            kind: ShaderBindingKind::Texture {
                dimension: 0,
                sampler: binding.sampler.map_or(-1, |slot| slot as i32),
                multisampled: false,
            },
        });
    }
    for (slot, name) in stage.structured {
        program.bindings.push(ShaderBinding {
            name,
            register: slot as i32,
            kind: ShaderBindingKind::Other { kind: 2, value: 0 },
        });
    }
    Ok(program)
}

fn draw_all(
    program: &Path,
    work: &Path,
    cases: &[DrawCase<'_>],
    mode: Stereo,
    failures: &mut Vec<String>,
) -> Result<()> {
    let mut selected: Vec<_> = (0..cases.len()).collect();
    let mut outcomes = BTreeMap::new();
    let mut setup = BTreeMap::new();
    for seed in 0..SEEDS {
        let batches: Vec<_> = selected.chunks(32).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| -> Result<()> {
            let workers: Vec<_> = (0..WORKERS)
                .map(|worker| {
                    let (next, batches) = (&next, &batches);
                    scope.spawn(move || -> Result<_> {
                        let mut results = Vec::new();
                        while let Some(batch) =
                            batches.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                        {
                            results.extend(draw_batch(
                                program, work, cases, mode, batch, seed, worker,
                            )?);
                        }
                        Ok(results)
                    })
                })
                .collect();
            for worker in workers {
                for (index, result) in worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("render worker panicked"))??
                {
                    match result {
                        Ok(outcome) => {
                            outcomes.insert(index, outcome);
                        }
                        Err(error) => {
                            setup.insert(index, error);
                        }
                    }
                }
            }
            Ok(())
        })?;
        selected.retain(|index| {
            outcomes.get(index).is_some_and(|outcome| {
                outcome.error.is_none()
                    && outcome.covered.contains(&0)
                    && outcome.different == [0, 0]
            })
        });
        if selected.is_empty() {
            break;
        }
    }
    let (mut accepted, mut matched, mut blank, mut different) = (0, 0, 0, 0);
    let mut rejected = BTreeMap::new();
    for (index, case) in cases.iter().enumerate() {
        if let Some(error) = setup.get(&index).map(String::as_str).or_else(|| {
            outcomes
                .get(&index)
                .and_then(|outcome| outcome.error.as_deref())
        }) {
            let reason = error.lines().next().unwrap_or_default();
            *rejected.entry(reason).or_insert(0) += 1;
            failures.push(format!("{mode:?} {}: {error}", case.source.name));
        } else if let Some(outcome) = outcomes.get(&index) {
            accepted += 1;
            if outcome.different != [0, 0] {
                different += 1;
                failures.push(format!(
                    "{mode:?} {}: {:?} of {:?} pixels differ, by up to {:?}",
                    case.source.name, outcome.different, outcome.covered, outcome.largest
                ));
            } else if outcome.covered.contains(&0) {
                blank += 1;
                failures.push(format!("{mode:?} {}: drew nothing", case.source.name));
            } else {
                matched += 1;
            }
        }
    }
    println!(
        "{mode:?}: {accepted} accepted by D3D11, {matched} matched at 0.1%, {blank} blank, {different} differed"
    );
    for (reason, count) in rejected {
        println!("  {count} {reason}");
    }
    Ok(())
}

type DrawResult = (usize, Result<Outcome, String>);

fn draw_batch(
    program: &Path,
    work: &Path,
    cases: &[DrawCase<'_>],
    mode: Stereo,
    selected: &[usize],
    seed: u64,
    worker: usize,
) -> Result<Vec<DrawResult>> {
    let mut jobs = String::new();
    let mut results = Vec::new();
    for index in selected {
        match job(&cases[*index], *index, mode, seed) {
            Ok(job) => writeln!(jobs, "{job}")?,
            Err(error) => results.push((*index, Err(error.to_string()))),
        }
    }
    if jobs.is_empty() {
        return Ok(results);
    }
    let input = work.join(format!("emit-jobs-{worker}.jsonl"));
    let output = work.join(format!("emit-results-{worker}.jsonl"));
    fs::write(&input, jobs)?;
    if output.exists() {
        fs::remove_file(&output)?;
    }
    start(program, work, &input, &output, worker)?;
    for line in fs::read_to_string(&output)?.lines() {
        let outcome: Outcome = serde_json::from_str(line)?;
        results.push((outcome.name.parse()?, Ok(outcome)));
    }
    Ok(results)
}

fn job(case: &DrawCase<'_>, index: usize, mode: Stereo, seed: u64) -> Result<serde_json::Value> {
    let screen = |_: usize, _: u32, name: &str| case.source.screens.contains(name);
    let describe_eye = |programs, view| {
        describe(
            programs,
            Scene {
                view,
                seed,
                depth: Depth::Forward,
                nudged: false,
            },
            false,
            &screen,
        )
    };
    let source_layout = if case.source.stereo_source {
        Layout::Packed
    } else {
        Layout::Separate
    };
    let before = [
        describe_eye(&case.source.before, View::Eye(0, source_layout))?,
        describe_eye(&case.source.before, View::Eye(1, source_layout))?,
    ];
    Ok(if mode == Stereo::Instanced {
        json!({ "name": index.to_string(), "eyes": before, "stereo": describe_eye(&case.after, View::Both)? })
    } else {
        let layout = if mode == Stereo::SinglePass {
            Layout::Packed
        } else {
            source_layout
        };
        json!({ "name": index.to_string(), "eyes": before,
            "separate": [describe_eye(&case.after, View::Eye(0, layout))?,
                describe_eye(&case.after, View::Eye(1, layout))?],
        })
    })
}
