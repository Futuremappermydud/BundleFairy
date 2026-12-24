//! Draws every translated shader variant with D3D11 and compares both eyes with
//! the original. See `harness/README.md`.

// A failed index here is a bug in a test tool, not a way to crash a host.
#![allow(clippy::indexing_slicing)]

mod emit;
mod pc;
mod quest;
mod single_pass;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::Limits;
use bundle_fairy_shader::{
    dxbc::{self, Signature, SignatureSemantic},
    sm5::{Declaration, Dimension, Instruction, Program, SamplerMode},
};
use bundle_fairy_unity::{
    Bundle, ConstantBufferInfo, SerializedFile, ShaderBindingKind, ShaderParameter, ShaderProgram,
    ShaderPrograms, Value,
};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::json;

pub use emit::run as run_emit;
pub use pc::{run as run_pc, run_unity as run_pc_unity};
pub use quest::run as run_quest;
pub use quest::run_glsl;
pub use single_pass::run as run_single_pass;

const WORKERS: usize = 4;
/// A shader can discard everything for some inputs, so blank images are tried
/// again with other values.
const SEEDS: u64 = 12;
/// Width and height of test textures.
const TEXELS: u32 = 8;
const STAGES: [&str; 4] = ["progVertex", "progHull", "progDomain", "progFragment"];

/// One variant of one pass, before and after.
struct Case {
    name: String,
    mono: bool,
    before: [Option<ShaderProgram>; 4],
    after: [Option<ShaderProgram>; 4],
}

#[derive(Clone, Copy)]
enum Comparison {
    ToInstanced,
    FromInstanced,
    SinglePassRoundTrip,
}

#[derive(Deserialize)]
struct Outcome {
    name: String,
    error: Option<String>,
    covered: [u32; 2],
    different: [u32; 2],
    largest: [f32; 2],
    between_eyes: u32,
}

/// `packed` draws the originals as single-pass stereo does, with both eyes'
/// screen textures side by side. Shaders that use screen positions for anything
/// else then differ, because instanced stereo does not squeeze them.
pub fn run(packed: bool) -> Result<()> {
    let layout = if packed {
        Layout::Packed
    } else {
        Layout::Separate
    };
    let root = crate::root().canonicalize()?;
    let converted = root.join("target/convert");
    ensure!(
        converted.join("converted").exists(),
        "run `cargo xtask corpus convert` first"
    );
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let program = build(&root, &work)?;

    let mut cases = Vec::new();
    let mut seen = HashSet::new();
    let mut paths: Vec<_> = fs::read_dir(converted.join("original"))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    paths.sort();
    for path in paths {
        let file = path.file_name().context("no file name")?;
        collect(
            &path,
            &converted.join("converted").join(file),
            &mut seen,
            &mut cases,
        )
        .with_context(|| path.display().to_string())?;
    }
    render_cases(&program, &work, &cases, layout, Comparison::ToInstanced)
}

fn render_cases(
    program: &Path,
    work: &Path,
    cases: &[Case],
    layout: Layout,
    comparison: Comparison,
) -> Result<()> {
    println!("{} distinct variants to draw", cases.len());
    let mut results: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        for (index, outcome) in draw(program, work, cases, &left, seed, layout, comparison)? {
            results.insert(index, outcome);
        }
        left.retain(|index| {
            results
                .get(index)
                .is_some_and(|item| item.error.is_none() && item.covered.contains(&0))
        });
        if left.is_empty() {
            break;
        }
    }
    summarize(cases, &results)
}

fn summarize(cases: &[Case], results: &BTreeMap<usize, Outcome>) -> Result<()> {
    let (mut matched, mut blank, mut failed, mut flat) = (0, 0, 0, 0);
    for (index, case) in cases.iter().enumerate() {
        let Some(result) = results.get(&index) else {
            failed += 1;
            println!("{}: no result", case.name);
            continue;
        };
        if let Some(error) = &result.error {
            failed += 1;
            println!(
                "{}: {}",
                case.name,
                error.lines().next().unwrap_or_default()
            );
        } else if result.different != [0, 0] {
            failed += 1;
            println!(
                "{}: {:?} of {:?} pixels differ, by up to {:?}",
                case.name, result.different, result.covered, result.largest
            );
        } else if result.covered.contains(&0) {
            blank += 1;
            println!("{}: drew nothing", case.name);
        } else {
            matched += 1;
            flat += usize::from(result.between_eyes == 0);
        }
    }
    let mono = cases.iter().filter(|case| case.mono).count();
    println!(
        "{matched} of {} variants match in both eyes ({mono} from single-eye variants)",
        cases.len()
    );
    println!("{blank} drew nothing, {failed} failed, {flat} look the same from both eyes");
    ensure!(failed == 0, "{failed} variants failed");
    Ok(())
}

/// Builds the renderer, a Windows program.
fn build(root: &Path, work: &Path) -> Result<PathBuf> {
    let output = work.join("app");
    crate::run(
        Command::new("dotnet")
            .args(["publish", "-c", "Release", "-v", "q", "--nologo", "-o"])
            .arg(&output)
            .current_dir(root.join("harness/d3d11")),
    )?;
    Ok(output.join("StereoRender.exe"))
}

/// Draws the chosen cases in several processes at once.
fn draw(
    program: &Path,
    work: &Path,
    cases: &[Case],
    chosen: &[usize],
    seed: u64,
    layout: Layout,
    comparison: Comparison,
) -> Result<Vec<(usize, Outcome)>> {
    let look = (layout, Depth::Forward, comparison);
    draw_as(program, work, cases, chosen, seed, look)
}

fn draw_as(
    program: &Path,
    work: &Path,
    cases: &[Case],
    chosen: &[usize],
    seed: u64,
    (layout, depth, comparison): (Layout, Depth, Comparison),
) -> Result<Vec<(usize, Outcome)>> {
    let chunks = chosen.chunks(chosen.len().div_ceil(WORKERS).max(1));
    thread::scope(|scope| {
        let workers: Vec<_> = chunks
            .enumerate()
            .map(|(worker, chunk)| {
                scope.spawn(move || {
                    let look = (seed, layout, depth, comparison);
                    draw_chunk(program, work, cases, chunk, look, worker)
                })
            })
            .collect();
        let mut all = Vec::new();
        for worker in workers {
            match worker.join() {
                Ok(results) => all.extend(results?),
                Err(_) => bail!("a render worker panicked"),
            }
        }
        Ok(all)
    })
}

fn draw_chunk(
    program: &Path,
    work: &Path,
    cases: &[Case],
    chunk: &[usize],
    (seed, layout, depth, comparison): (u64, Layout, Depth, Comparison),
    worker: usize,
) -> Result<Vec<(usize, Outcome)>> {
    let mut jobs = String::new();
    for index in chunk {
        let case = cases.get(*index).context("no such case")?;
        let eyes = |stages| -> Result<_> {
            Ok([
                draw_json(stages, View::Eye(0, layout), case, seed, depth)?,
                draw_json(stages, View::Eye(1, layout), case, seed, depth)?,
            ])
        };
        let job = match comparison {
            Comparison::ToInstanced => json!({
                "name": index.to_string(),
                "eyes": eyes(&case.before)?,
                "stereo": draw_json(&case.after, View::Both, case, seed, depth)?,
            }),
            Comparison::FromInstanced => json!({
                "name": index.to_string(),
                "eyes": eyes(&case.after)?,
                "stereo": draw_json(&case.before, View::Both, case, seed, depth)?,
            }),
            Comparison::SinglePassRoundTrip => json!({
                "name": index.to_string(),
                "eyes": eyes(&case.before)?,
                "separate": eyes(&case.after)?,
            }),
        };
        writeln!(jobs, "{job}")?;
    }
    let input = work.join(format!("jobs-{worker}.jsonl"));
    let output = work.join(format!("results-{worker}.jsonl"));
    fs::write(&input, jobs)?;
    if output.exists() {
        fs::remove_file(&output)?;
    }
    start(program, work, &input, &output, worker)?;
    fs::read_to_string(&output)?
        .lines()
        .map(|line| {
            let outcome: Outcome = serde_json::from_str(line)?;
            Ok((outcome.name.parse()?, outcome))
        })
        .collect()
}

/// Runs the renderer, through Wine unless this is Windows.
fn start(program: &Path, work: &Path, input: &Path, output: &Path, worker: usize) -> Result<()> {
    let mut command = if cfg!(windows) {
        Command::new(program)
    } else {
        let wine = env::var_os("WINE64").unwrap_or_else(|| {
            "/Applications/Game Porting Toolkit.app/Contents/Resources/wine/bin/wine64".into()
        });
        let mut command = Command::new(wine);
        command
            .arg(program)
            .env("WINEPREFIX", work.join("prefix"))
            .env("WINEDEBUG", "-all");
        command
    };
    let log = fs::File::create(work.join(format!("log-{worker}.txt")))?;
    let status = command
        .arg(input)
        .arg(output)
        .stdout(log.try_clone()?)
        .stderr(log)
        .status()
        .context("starting the renderer")?;
    ensure!(
        status.success(),
        "the renderer failed with {status}; see target/render/log-{worker}.txt"
    );
    Ok(())
}

// Pairing variants

fn collect(
    before: &Path,
    after: &Path,
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<Case>,
) -> Result<()> {
    let limits = Limits::default();
    let (before_bytes, after_bytes) = (fs::read(before)?, fs::read(after)?);
    if before_bytes == after_bytes {
        return Ok(());
    }
    let (old, new) = (shaders(&before_bytes)?, shaders(&after_bytes)?);
    for (id, old) in &old {
        let new = new.get(id).context("shader is missing")?;
        if old == new {
            continue;
        }
        let name = old
            .field("m_ParsedForm")?
            .field("m_Name")?
            .as_str()
            .unwrap_or_default();
        let (old_programs, new_programs) = (programs(old, &limits)?, programs(new, &limits)?);
        for (index, (old, new)) in passes(old)?.into_iter().zip(passes(new)?).enumerate() {
            let stages = STAGES.map(|stage| {
                stage_cases(old, new, stage, &old_programs, &new_programs).unwrap_or_default()
            });
            let [vertex, .., pixel] = &stages;
            // A keyword can matter to one stage only, so start from both ends.
            let combinations: BTreeSet<_> = vertex.pairs.keys().chain(pixel.pairs.keys()).collect();
            for keywords in combinations {
                let mut case = Case {
                    name: format!(
                        "{} {name} pass {index} [{}]",
                        before.file_stem().unwrap_or_default().to_string_lossy(),
                        keywords.join(" ")
                    ),
                    mono: vertex.mono,
                    before: Default::default(),
                    after: Default::default(),
                };
                for (slot, stage) in stages.iter().enumerate() {
                    if let Some((old, new)) = stage.closest(keywords) {
                        case.before[slot] = Some(old.clone());
                        case.after[slot] = Some(new.clone());
                    }
                }
                ensure!(case.before[3].is_some(), "{}: no pixel program", case.name);
                let mut hash = Vec::new();
                for program in case.before.iter().chain(&case.after) {
                    let bytes = program.as_ref().map(ShaderProgram::write).transpose()?;
                    hash.extend(Md5::digest(bytes.unwrap_or_default()));
                }
                if seen.insert(hash) {
                    cases.push(case);
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct StageCases {
    mono: bool,
    pairs: BTreeMap<Vec<String>, (ShaderProgram, ShaderProgram)>,
}

impl StageCases {
    /// The variant with the most keywords in common and the fewest others.
    fn closest(&self, keywords: &[String]) -> Option<&(ShaderProgram, ShaderProgram)> {
        let score = |found: &[String]| {
            let common = found.iter().filter(|item| keywords.contains(item)).count() as i32;
            2 * common - found.len() as i32
        };
        let best = self.pairs.iter().max_by_key(|(found, _)| score(found));
        best.map(|(_, pair)| pair)
    }
}

/// Matches the variants of a stage, following how the converter orders them.
fn stage_cases(
    old: &Value,
    new: &Value,
    stage: &str,
    old_programs: &[ShaderProgram],
    new_programs: &[ShaderProgram],
) -> Result<StageCases> {
    let list = |pass: &Value, programs: &[ShaderProgram]| -> Result<Vec<ShaderProgram>> {
        let parsed = pass.field(stage)?.field("m_SubPrograms")?;
        let parsed = parsed.as_array().context("no programs")?;
        parsed
            .iter()
            .map(|item| {
                let index = item.field("m_BlobIndex")?.as_u64().context("index")?;
                programs
                    .get(index as usize)
                    .cloned()
                    .context("no such program")
            })
            .collect()
    };
    let (old, new) = (list(old, old_programs)?, list(new, new_programs)?);
    let mono = !old
        .iter()
        .any(|program| program.has_keyword("UNITY_SINGLE_PASS_STEREO"));
    let skip = if mono { old.len() } else { 0 };
    let mut pairs = BTreeMap::new();
    let mut originals = old
        .into_iter()
        .filter(|program| mono || program.has_keyword("UNITY_SINGLE_PASS_STEREO"));
    for new in new.into_iter().skip(skip) {
        if !new.has_keyword("STEREO_INSTANCING_ON") {
            continue;
        }
        let old = originals
            .next()
            .context("instanced variant without an original")?;
        let mut keywords = new.keywords.clone();
        keywords.extend(new.local_keywords.iter().flatten().cloned());
        pairs.insert(keywords, (old, new));
    }
    Ok(StageCases { mono, pairs })
}

pub(crate) fn shaders(bundle: &[u8]) -> Result<HashMap<i64, Value>> {
    let limits = Limits::default();
    let bundle = Bundle::parse(bundle, &limits)?;
    let mut found = HashMap::new();
    for entry in &bundle.files {
        if entry.flags & crate::serialized::IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), &limits)?;
        for object in &file.objects {
            if file.object_type(object)?.class_id == 48 {
                found.insert(object.path_id, file.read_object(object, &limits)?);
            }
        }
    }
    Ok(found)
}

pub(crate) fn programs(shader: &Value, limits: &Limits) -> Result<Vec<ShaderProgram>> {
    let number = |field: &str| -> Result<(usize, bool)> {
        let first = shader
            .field(field)?
            .as_array()
            .and_then(|list| list.first());
        let first = first.context("no programs")?;
        let nested = first.as_array().and_then(|list| list.first());
        let value = nested.unwrap_or(first).as_u64().context("not a number")?;
        Ok((value as usize, nested.is_some()))
    };
    let ((start, segmented), (length, _)) = (number("offsets")?, number("compressedLengths")?);
    let (size, _) = number("decompressedLengths")?;
    let blob = shader.field("compressedBlob")?.as_bytes();
    let data = blob.and_then(|blob| blob.get(start..start + length));
    let data = lz4_flex::block::decompress(data.context("no blob")?, size)?;
    Ok(ShaderPrograms::parse(&data, segmented, limits)?.programs)
}

fn passes(shader: &Value) -> Result<Vec<&Value>> {
    let mut found = Vec::new();
    let form = shader.field("m_ParsedForm")?;
    for sub_shader in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
        found.extend(sub_shader.field("m_Passes")?.as_array().unwrap_or_default());
    }
    Ok(found)
}

// Inputs. Both versions of a program must see the same values.

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Separate,
    Packed,
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    /// One eye of the original.
    Eye(usize, Layout),
    Both,
}

/// How projection matrices map depth.
#[derive(Clone, Copy, PartialEq)]
enum Depth {
    /// 0 to 1, as Direct3D defines it.
    Forward,
    /// 1 to 0, as Unity uses Direct3D. It also draws into textures upside down.
    Reversed,
    /// -1 to 1, as OpenGL defines it.
    Gl,
}

#[derive(Clone, Copy)]
struct Scene {
    view: View,
    seed: u64,
    depth: Depth,
    /// Move every setting by [`NUDGE`], and the image by [`SHIFT`].
    nudged: bool,
}

/// Relative change that a stable shader should not show: some 16 times the
/// precision of a float.
const NUDGE: f32 = 2e-6;
/// A 256th of a pixel in clip space, which is how exactly Direct3D places
/// vertices.
const SHIFT: f32 = 2.0 / 128.0 / 256.0;

fn draw_json(
    stages: &[Option<ShaderProgram>; 4],
    view: View,
    case: &Case,
    seed: u64,
    depth: Depth,
) -> Result<serde_json::Value> {
    let scene = Scene {
        view,
        seed,
        depth,
        nudged: false,
    };
    let is_screen = |stage: usize, _: u32, name: &str| {
        let changed = screen_textures(case, stage);
        changed.iter().any(|changed| changed == name)
    };
    describe(stages, scene, case.mono, &is_screen)
}

/// Everything a draw needs. `is_screen` tells which textures differ by eye,
/// from the stage, slot and name.
fn describe(
    stages: &[Option<ShaderProgram>; 4],
    scene: Scene,
    mono: bool,
    is_screen: &dyn Fn(usize, u32, &str) -> bool,
) -> Result<serde_json::Value> {
    let Scene { view, seed, .. } = scene;
    let mut inputs = Vec::new();
    let mut described = Vec::new();
    for (index, program) in stages.iter().enumerate() {
        let Some(program) = program else {
            described.push(serde_json::Value::Null);
            continue;
        };
        let start = program.code.windows(4).position(|bytes| bytes == b"DXBC");
        let container = &program.code[start.context("not DXBC")?..];
        let mut code = None;
        for chunk in dxbc::chunks(container)? {
            match &chunk.tag {
                b"SHDR" | b"SHEX" => code = Some(Program::decode(chunk.data)?),
                b"ISGN" if index == 0 => {
                    for item in Signature::decode(chunk.tag, chunk.data)?.elements {
                        if item.system == SignatureSemantic::None {
                            let attribute = match item.name.as_str() {
                                "POSITION" => 0,
                                "NORMAL" => 1,
                                "TANGENT" => 2,
                                "COLOR" => 3,
                                _ => 4 + item.index.min(7),
                            };
                            inputs.push(json!({
                                "name": item.name, "index": item.index, "attribute": attribute,
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
        let code = code.context("no program")?;
        let (mut buffers, mut textures, mut samplers) = (Vec::new(), Vec::new(), Vec::new());
        for instruction in &code.instructions {
            let Instruction::Declaration(declaration) = instruction else {
                continue;
            };
            match declaration {
                Declaration::ConstantBuffer { register, .. } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("buffer slot")?;
                    let data = buffer(program, slot as i32, scene)?;
                    buffers.push(json!({ "slot": slot, "data": base64(&data) }));
                }
                Declaration::Sampler { mode, register } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("sampler slot")? as usize;
                    samplers.resize(samplers.len().max(slot + 1), 0);
                    samplers[slot] = i32::from(*mode == SamplerMode::Comparison);
                }
                Declaration::Resource {
                    dimension,
                    register,
                    ..
                } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("texture slot")?;
                    let name = texture_name(program, slot);
                    let is_screen = is_screen(index, slot, &name);
                    let mut described =
                        texture(&name, slot, *dimension, is_screen, view, mono, seed)?;
                    if name == "_ShadowMapTexture" && samplers.contains(&1) {
                        described["single"] = true.into();
                        // Unity reverses depth here too. A shader compares
                        // with a reversed value of its own for point lights,
                        // and with one from a matrix for others, so only the
                        // first can be tested with the same settings.
                        if scene.depth == Depth::Reversed && *dimension == Dimension::TextureCube {
                            for sampler in &mut samplers {
                                *sampler *= 2;
                            }
                            let value = |i| 1.0 - (0.2 + 0.8 * noise(&name, i, seed));
                            let data = floats((0..TEXELS * TEXELS * 6 * 4).map(value));
                            described["data"] = base64(&data).into();
                        }
                    }
                    textures.push(described);
                }
                Declaration::ResourceStructured { register, stride } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("buffer slot")?;
                    let name = texture_name(program, slot);
                    let data = floats((0..64 * stride / 4).map(|i| noise(&name, i, seed)));
                    textures.push(json!({
                        "slot": slot, "kind": "structured", "stride": stride, "width": 1,
                        "height": 1, "depth": 1, "data": base64(&data),
                    }));
                }
                _ => {}
            }
        }
        described.push(json!({
            "code": base64(container), "buffers": buffers, "textures": textures,
            "samplers": samplers,
        }));
    }
    // Two instances of everything, so instanced variants are tested properly.
    let instances = if view == View::Both { 4 } else { 2 };
    Ok(json!({ "instances": instances, "stages": described, "inputs": inputs }))
}

/// The textures that became arrays.
fn screen_textures(case: &Case, stage: usize) -> Vec<String> {
    let dimensions = |program: &Option<ShaderProgram>| -> HashMap<String, i32> {
        let bindings = program.iter().flat_map(|program| &program.bindings);
        bindings
            .filter_map(|binding| match binding.kind {
                ShaderBindingKind::Texture { dimension, .. } => {
                    Some((binding.name.clone(), dimension))
                }
                _ => None,
            })
            .collect()
    };
    let (old, new) = (
        dimensions(&case.before[stage]),
        dimensions(&case.after[stage]),
    );
    let changed = new
        .into_iter()
        .filter(|(name, new)| old.get(name).is_some_and(|old| old != new));
    changed.map(|(name, _)| name).collect()
}

fn texture_name(program: &ShaderProgram, slot: u32) -> String {
    let mut bindings = program.bindings.iter();
    let found = bindings.find(|binding| {
        !matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
            && binding.register == slot as i32
    });
    found.map_or_else(|| format!("t{slot}"), |binding| binding.name.clone())
}

fn texture(
    name: &str,
    slot: u32,
    dimension: Dimension,
    is_screen: bool,
    view: View,
    mono: bool,
    seed: u64,
) -> Result<serde_json::Value> {
    const N: u32 = TEXELS;
    let texels =
        |layer: u32, x: u32, y: u32| (0..4).map(move |c| (layer * N * N + y * N + x) * 4 + c);
    let pixels = |width: u32, layers: u32, layer_of: &dyn Fn(u32, u32) -> (u32, u32)| {
        let mut data = Vec::new();
        for layer in 0..layers {
            for y in 0..N {
                for x in 0..width {
                    let (source, x) = layer_of(layer, x);
                    data.extend(texels(source, x, y).map(|i| 0.2 + 0.8 * noise(name, i, seed)));
                }
            }
        }
        data
    };
    let same = |layer, x| (layer, x);
    let (kind, width, layers, data) = match (dimension, is_screen, view) {
        (Dimension::Texture2dArray, true, View::Both) => ("2darray", N, 2, pixels(N, 2, &same)),
        // Single-pass stereo keeps both eyes side by side in one texture.
        (Dimension::Texture2d, true, View::Eye(_, Layout::Packed)) if !mono => {
            ("2d", 2 * N, 1, pixels(2 * N, 1, &|_, x| (x / N, x % N)))
        }
        (Dimension::Texture2d, true, View::Eye(eye, _)) => {
            ("2d", N, 1, pixels(N, 1, &|_, x| (eye as u32, x)))
        }
        (Dimension::Texture2d, false, _) => ("2d", N, 1, pixels(N, 1, &same)),
        (Dimension::Texture3d, false, _) => ("3d", N, N, pixels(N, N, &same)),
        (Dimension::TextureCube, false, _) => ("cube", N, 6, pixels(N, 6, &same)),
        _ => bail!("cannot draw with a {dimension} for {name}"),
    };
    Ok(json!({
        "slot": slot, "kind": kind, "width": width, "height": N, "depth": layers,
        "stride": 0, "data": base64(&floats(data)),
    }))
}

fn buffer(program: &ShaderProgram, slot: i32, scene: Scene) -> Result<Vec<u8>> {
    let binding = program.bindings.iter().find(|binding| {
        matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_)) && binding.register == slot
    });
    let name = &binding
        .with_context(|| format!("cb{slot} is not bound"))?
        .name;
    let info = program.buffers.iter().find(|buffer| buffer.name == *name);
    contents(
        info.with_context(|| format!("no contents for {name}"))?,
        scene,
    )
}

fn contents(info: &ConstantBufferInfo, scene: Scene) -> Result<Vec<u8>> {
    let mut data = vec![0; (info.size as usize).next_multiple_of(16)];
    let mut put = |item: &ShaderParameter, base: i32| -> Result<()> {
        let is_matrix = item.is_matrix != 0;
        let stride = if is_matrix { 64 } else { 16 };
        for element in 0..item.array_size.max(1) {
            let values = values(item, element as usize, scene);
            let start = (base + item.offset + element * stride) as usize;
            let target = data.get_mut(start..start + values.len());
            target
                .context("parameter out of range")?
                .copy_from_slice(&values);
        }
        Ok(())
    };
    for item in &info.parameters {
        put(item, 0)?;
    }
    for group in &info.structs {
        for element in 0..group.array_size.max(1) {
            for member in &group.members {
                put(member, group.offset + element * group.size)?;
            }
        }
    }
    Ok(data)
}

/// One element of a parameter, as it lies in memory.
fn values(item: &ShaderParameter, element: usize, scene: Scene) -> Vec<u8> {
    let Scene {
        view,
        seed,
        depth,
        nudged,
    } = scene;
    let count = if item.is_matrix != 0 {
        16
    } else {
        item.columns as usize
    };
    // A translated program must not read these single-eye values any more, so
    // it gets a third eye that matches neither.
    let eye = match view {
        View::Eye(eye, _) => eye,
        View::Both => 2,
    };
    if item.name == "unity_StereoEyeIndex" {
        return (eye as i32).to_le_bytes().to_vec();
    }
    // How Unity's own multiview programs learn the eye.
    if item.name == "unity_StereoEyeIndices" {
        return floats([element as f32, 0.0, 0.0, 0.0]);
    }
    if item.name == "unity_BaseInstanceID" {
        return 0i32.to_le_bytes().to_vec();
    }
    if item.name == "unity_StereoScaleOffset" {
        return if matches!(view, View::Eye(_, Layout::Packed)) {
            floats([0.5, 1.0, 0.5 * element as f32, 0.0])
        } else {
            floats([1.0, 1.0, 0.0, 0.0])
        };
    }
    let known = match item.name.strip_prefix("unity_Stereo") {
        Some(name) => camera(name, element, depth),
        None => match item.name.as_str() {
            "glstate_matrix_projection" => camera("MatrixP", eye, depth),
            "_WorldSpaceCameraPos" => camera("WorldSpaceCameraPos", eye, depth),
            name => name
                .strip_prefix("unity_")
                .and_then(|name| camera(name, eye, depth)),
        },
    };
    let known = known.or_else(|| match item.name.as_str() {
        "unity_ObjectToWorld" | "unity_ObjectToWorldArray" => Some(OBJECT_TO_WORLD.to_vec()),
        "unity_WorldToObject" | "unity_WorldToObjectArray" => Some(WORLD_TO_OBJECT.to_vec()),
        "_ProjectionParams" => {
            let flip = if depth == Depth::Reversed { -1.0 } else { 1.0 };
            Some(vec![flip, 0.3, 100.0, 0.01])
        }
        "_ScreenParams" => Some(vec![128.0, 128.0, 1.0 + 1.0 / 128.0, 1.0 + 1.0 / 128.0]),
        _ => None,
    });
    match known {
        Some(mut values) => {
            if nudged
                && matches!(
                    item.name.as_str(),
                    "unity_MatrixVP" | "glstate_matrix_projection"
                )
            {
                // Clip-space w is minus the view depth, from a camera at z = 4.
                values[8] -= SHIFT;
                if item.name == "unity_MatrixVP" {
                    values[12] += 4.0 * SHIFT;
                }
            }
            values.truncate(count);
            floats(values)
        }
        // Never zero, which some shaders divide by.
        None if item.component != 0 => (0..count)
            .flat_map(|i| (1 + i32::from(noise(&item.name, i as u32, seed) > 0.5)).to_le_bytes())
            .collect(),
        None => floats((0..count).map(|i| {
            let value = noise(&item.name, (element * 16 + i) as u32, seed);
            // Some shaders discard everything unless a setting is outside 0..=1.
            let value = if seed < 4 { value } else { value * 6.0 - 3.0 };
            if nudged { value * (1.0 + NUDGE) } else { value }
        })),
    }
}

// A quarter turn about Y with a small move, and its inverse, by columns.
const OBJECT_TO_WORLD: [f32; 16] = [
    0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.1, 0.2, 0.3, 1.0,
];
const WORLD_TO_OBJECT: [f32; 16] = [
    0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.3, -0.2, -0.1, 1.0,
];

/// Camera values for an eye, by columns. The camera looks down -Z from z = 4.
fn camera(name: &str, eye: usize, depth: Depth) -> Option<Vec<f32>> {
    let x = [-0.4, 0.4, 7.0].get(eye).copied()?;
    let z = 4.0;
    let shift = [0.1, -0.1, 0.5].get(eye).copied()?;
    let (near, far) = (0.3f32, 100.0f32);
    // Unity gives `CameraProjection` the same way everywhere, so it only
    // follows `depth` where the test has no reference made by Unity.
    let is_adapted = matches!(name, "MatrixP" | "MatrixVP");
    let (a, b) = match depth {
        Depth::Reversed if is_adapted => (near / (far - near), near * far / (far - near)),
        Depth::Gl if is_adapted => ((far + near) / (near - far), 2.0 * near * far / (near - far)),
        _ => (far / (near - far), near * far / (near - far)),
    };
    let scale = 2.0;
    let up = if depth == Depth::Reversed && is_adapted {
        -scale
    } else {
        scale
    };
    #[rustfmt::skip]
    let values = match name {
        "MatrixV" | "WorldToCamera" => vec![
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  -x, 0.0, -z, 1.0,
        ],
        "MatrixInvV" | "CameraToWorld" => vec![
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  x, 0.0, z, 1.0,
        ],
        "MatrixP" | "CameraProjection" => vec![
            scale, 0.0, 0.0, 0.0,  0.0, up, 0.0, 0.0,  shift, 0.0, a, -1.0,  0.0, 0.0, b, 0.0,
        ],
        "CameraInvProjection" => vec![
            1.0 / scale, 0.0, 0.0, 0.0,  0.0, 1.0 / scale, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0 / b,  shift / scale, 0.0, -1.0, a / b,
        ],
        "MatrixVP" => vec![
            scale, 0.0, 0.0, 0.0,  0.0, up, 0.0, 0.0,  shift, 0.0, a, -1.0,
            -x * scale - z * shift, 0.0, -z * a + b, z,
        ],
        "WorldSpaceCameraPos" => vec![x, 0.0, z],
        "ScaleOffset" => vec![0.5, 1.0, 0.5 * eye as f32, 0.0],
        _ => return None,
    };
    Some(values)
}

/// A value from 0 to 1 that depends only on its arguments.
fn noise(name: &str, index: u32, seed: u64) -> f32 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for byte in name.bytes().chain(index.to_le_bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    ((hash >> 48) as f32) / 65535.0
}

fn floats(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}

fn base64(data: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..4 {
            if index <= chunk.len() {
                let digit = bits >> (18 - 6 * index) & 0x3f;
                out.push(char::from(DIGITS[digit as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}
