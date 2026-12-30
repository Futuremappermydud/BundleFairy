//! D3D11 pixel tests for URP -> SP BiRP shader conversion (both mono URP and
//! SPI URP with `UnityStereoViewBuffer`).

use bundle_fairy::{TargetProfile, convert};
use bundle_fairy_unity::Compression;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Runtime {
    Urp,
    Birp,
}

/// Renders URP demo bundles (mono URP and SPI URP probe if present) before and
/// after conversion to `pc-birp-sp`, verifying both eyes match pixel-for-pixel
/// when BiRP zeroes all URP-only uniforms.
pub fn run() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    let program = build(&root, &work)?;

    let mut bundles: Vec<(&str, Vec<u8>, bool)> = Vec::new();
    let mono_path = root.join("target/urp-demo/urp-pc.bundle");
    if mono_path.exists() {
        bundles.push(("mono-urp", fs::read(&mono_path)?, false));
    }
    let spi_path = root.join("target/urp-spi-probe/out/urp-spi-probe.bundle");
    if spi_path.exists() {
        bundles.push(("spi-urp", tag_spi_probe(&fs::read(&spi_path)?)?, true));
    }
    ensure!(
        !bundles.is_empty(),
        "no URP demo bundle found in target/urp-demo or target/urp-spi-probe"
    );

    let target = TargetProfile::by_id("pc-birp-sp")?;
    let limits = Limits::default();
    let mut jobs = String::new();
    let mut names = Vec::new();

    for (label, input, is_spi) in bundles {
        let converted = convert(&input, target, &limits)
            .with_context(|| format!("converting {label} to pc-birp-sp"))?;
        let before_shaders = shaders(&input)?;
        let after_shaders = shaders(&converted.bytes)?;
        for (id, before_shader) in &before_shaders {
            let shader_name = before_shader
                .field("m_ParsedForm")?
                .field("m_Name")?
                .as_str()
                .context("shader name")?;
            if !shader_name.starts_with("DemoSaber/URP/") {
                continue;
            }
            let after_shader = after_shaders.get(id).context("converted shader missing")?;
            let before_passes = d3d11_variants(before_shader, &limits)?;
            let after_passes = d3d11_variants(after_shader, &limits)?;
            // After conversion, Distortion gains a GrabPass at index 0 with no programs.
            let before_pass = before_passes
                .iter()
                .find(|p| !p[0].is_empty())
                .context("no drawable URP pass")?;
            let after_pass = after_passes
                .iter()
                .find(|p| !p[0].is_empty())
                .context("no drawable BiRP pass")?;

            let pick = |stage: &[ShaderProgram], kw: Option<&str>| -> Result<ShaderProgram> {
                stage
                    .iter()
                    .find(|p| match kw {
                        Some(k) => p.has_keyword(k),
                        None => p.keywords.is_empty(),
                    })
                    .cloned()
                    .context("missing expected variant")
            };
            let urp_kw = is_spi.then_some(SPI);
            let before_stages: Stages = [
                Some(pick(&before_pass[0], urp_kw)?),
                None,
                None,
                None,
                Some(pick(&before_pass[PIXEL], urp_kw)?),
            ];
            let after_stages: Stages = [
                Some(pick(&after_pass[0], Some(SP))?),
                None,
                None,
                None,
                Some(pick(&after_pass[PIXEL], Some(SP))?),
            ];

            let case_name = format!("{label} {shader_name}");
            let idx = names.len();
            names.push(case_name);
            let mut job = json!({
                "name": idx.to_string(),
                "reversed": true,
            });
            if is_spi {
                job["both"] = draw_urp_or_birp(&before_stages, View::Both, Runtime::Urp, false)?;
            } else {
                job["eyes"] = json!([
                    draw_urp_or_birp(
                        &before_stages,
                        View::Eye(0, Layout::Separate),
                        Runtime::Urp,
                        true
                    )?,
                    draw_urp_or_birp(
                        &before_stages,
                        View::Eye(1, Layout::Separate),
                        Runtime::Urp,
                        true
                    )?,
                ]);
            }
            job["separate"] = json!([
                draw_urp_or_birp(
                    &after_stages,
                    View::Eye(0, Layout::Packed),
                    Runtime::Birp,
                    false
                )?,
                draw_urp_or_birp(
                    &after_stages,
                    View::Eye(1, Layout::Packed),
                    Runtime::Birp,
                    false
                )?,
            ]);
            writeln!(jobs, "{job}")?;
        }
    }

    let input_path = work.join("jobs-urp.jsonl");
    let output_path = work.join("results-urp.jsonl");
    fs::write(&input_path, jobs)?;
    let mut failed = 0usize;
    for outcome in start(&program, &work, &input_path, &output_path)? {
        let idx: usize = outcome.name.parse()?;
        let name = &names[idx];
        if let Some(error) = &outcome.error {
            eprintln!("FAIL {name}: {error}");
            failed += 1;
            continue;
        }
        let covered = outcome.covered[0].min(outcome.covered[1]);
        let diff = outcome.different[0] + outcome.different[1];
        println!(
            "{} {name}: covered={:?} diff={:?} max={:?} between_eyes={}",
            if covered > 0 && diff == 0 {
                "PASS"
            } else {
                "FAIL"
            },
            outcome.covered,
            outcome.different,
            outcome.largest,
            outcome.between_eyes
        );
        if covered == 0 || diff > 0 {
            failed += 1;
        }
    }
    ensure!(failed == 0, "{failed} URP->BiRP render case(s) failed");
    Ok(())
}

/// Tags the Unity-compiled SPI URP probe shaders (`#define STEREO_INSTANCING_ON 1`)
/// with the `STEREO_INSTANCING_ON` keyword index (0) on their variant records so
/// they have the same serialized keyword metadata as an XR-enabled build.
fn tag_spi_probe(bytes: &[u8]) -> Result<Vec<u8>> {
    let limits = Limits::default();
    let bundle = Bundle::parse(bytes, &limits)?;
    let mut rebuilt = BTreeMap::new();
    for entry in &bundle.files {
        if entry.flags & crate::serialized::IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), &limits)?;
        let mut changed = false;
        for object in file.objects.clone() {
            if file.object_type(&object)?.class_id != 48 {
                continue;
            }
            let mut shader = file.read_object(&object, &limits)?;
            let name = shader
                .field("m_ParsedForm")?
                .field("m_Name")?
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if !name.starts_with("DemoSaber/URP/") {
                continue;
            }
            let form = shader.field_mut("m_ParsedForm")?;
            let spi_index =
                form.field("m_KeywordNames")?
                    .as_array()
                    .context("m_KeywordNames")?
                    .iter()
                    .position(|w| w.as_str() == Some(SPI))
                    .context("STEREO_INSTANCING_ON not in m_KeywordNames")? as u16;
            if let Value::Array(subs) = form.field_mut("m_SubShaders")? {
                for sub in subs {
                    if let Value::Array(passes) = sub.field_mut("m_Passes")? {
                        for pass in passes {
                            if let Some(Value::Array(mask)) =
                                pass.get_mut("m_SerializedKeywordStateMask")
                            {
                                mask.push(Value::U16(spi_index));
                            }
                            for stage in STAGES {
                                if let Some(s) = pass.get_mut(stage)
                                    && let Some(Value::Array(groups)) =
                                        s.get_mut("m_PlayerSubPrograms")
                                {
                                    for group in groups {
                                        if let Value::Array(records) = group {
                                            for rec in records {
                                                if let Some(Value::Array(kws)) =
                                                    rec.get_mut("m_KeywordIndices")
                                                {
                                                    kws.push(Value::U16(spi_index));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            file.replace_object(object.path_id, &shader)?;
            changed = true;
        }
        if changed {
            rebuilt.insert(entry.path.clone(), file.write_parts()?);
        }
    }
    Ok(bundle.write_replacing(Compression::Lz4, rebuilt)?)
}

fn draw_urp_or_birp(
    stages: &Stages,
    view: View,
    runtime: Runtime,
    mono: bool,
) -> Result<serde_json::Value> {
    let seed = 0;
    let scene = Scene {
        view,
        seed,
        depth: Depth::Reversed,
        nudge: Nudge::Nothing,
        split: true,
    };
    let mut inputs = Vec::new();
    let mut described = Vec::new();
    for (index, program) in stages.iter().enumerate() {
        let Some(program) = program else {
            described.push(serde_json::Value::Null);
            continue;
        };
        let start = program.code.windows(4).position(|bytes| bytes == b"DXBC");
        let container = program.code[start.context("not DXBC")?..].to_vec();
        let mut code = None;
        for chunk in dxbc::chunks(&container)? {
            match &chunk.tag {
                b"SHDR" | b"SHEX" => code = Some(Program::decode(chunk.data)?),
                b"ISGN" if index == 0 => {
                    for item in Signature::decode(chunk.tag, chunk.data)?.elements {
                        if item.system == SignatureSemantic::None {
                            inputs.push(json!({
                                "name": item.name, "index": item.index,
                                "attribute": vertex_attribute(&item.name, item.index),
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
                    let slot = register
                        .register()
                        .and_then(|item| item.1)
                        .context("slot")?;
                    let data = urp_or_birp_buffer(program, slot as i32, scene, runtime)?;
                    buffers.push(json!({ "slot": slot, "data": base64(&data) }));
                }
                Declaration::Sampler { mode, register } => {
                    let slot = register
                        .register()
                        .and_then(|item| item.1)
                        .context("slot")? as usize;
                    samplers.resize(samplers.len().max(slot + 1), 0);
                    samplers[slot] = i32::from(*mode == SamplerMode::Comparison);
                }
                Declaration::Resource {
                    dimension,
                    register,
                    ..
                } => {
                    let slot = register
                        .register()
                        .and_then(|item| item.1)
                        .context("slot")?;
                    let raw_name = texture_name(program, slot);
                    let canonical = if raw_name == "_CameraOpaqueTexture" {
                        "_GrabTexture"
                    } else {
                        raw_name.as_str()
                    };
                    let is_screen = matches!(canonical, "_GrabTexture" | "_CameraDepthTexture");
                    textures.push(texture(
                        canonical, slot, *dimension, is_screen, scene, mono,
                    )?);
                }
                _ => {}
            }
        }
        described.push(json!({
            "code": base64(&container),
            "buffers": buffers,
            "textures": textures,
            "samplers": samplers,
        }));
    }
    let instances = if view == View::Both { 4 } else { 2 };
    Ok(json!({
        "instances": instances,
        "points": 3,
        "stages": described,
        "inputs": inputs,
    }))
}

fn urp_or_birp_buffer(
    program: &ShaderProgram,
    slot: i32,
    scene: Scene,
    runtime: Runtime,
) -> Result<Vec<u8>> {
    let binding = program.bindings.iter().find(|binding| {
        matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_)) && binding.register == slot
    });
    let name = &binding
        .with_context(|| format!("cb{slot} is not bound"))?
        .name;
    let info = program
        .buffers
        .iter()
        .find(|buffer| buffer.name == *name)
        .with_context(|| format!("no contents for {name}"))?;

    // BiRP never populates URP's `UnityStereoViewBuffer`.
    if runtime == Runtime::Birp && name == "UnityStereoViewBuffer" {
        return Ok(vec![0; (info.size as usize).next_multiple_of(16)]);
    }

    let mut data = vec![0; (info.size as usize).next_multiple_of(16)];
    for item in &info.parameters {
        let is_matrix = item.is_matrix != 0;
        let stride = if is_matrix { 64 } else { 16 };
        let count = item.array_size.max(1);
        for element in 0..count {
            let bytes = urp_or_birp_value(item, element as usize, scene, runtime);
            let start = (item.offset + element * stride) as usize;
            data.get_mut(start..start + bytes.len())
                .context("parameter out of range")?
                .copy_from_slice(&bytes);
        }
    }
    Ok(data)
}

fn urp_or_birp_value(
    item: &ShaderParameter,
    element: usize,
    scene: Scene,
    runtime: Runtime,
) -> Vec<u8> {
    let count = if item.is_matrix != 0 {
        16
    } else {
        item.columns as usize
    };
    let fixed = |vals: &[f32]| -> Vec<u8> {
        let mut out = vals.to_vec();
        out.truncate(count);
        floats(out)
    };
    match (runtime, item.name.as_str()) {
        // URP-only uniforms: populated in URP, ZEROED in BiRP!
        (Runtime::Urp, "_GlobalMipBias") => fixed(&[0.0, 1.0, 0.0, 0.0]),
        (Runtime::Urp, "_RTHandleScale") => fixed(&[1.0, 1.0, 1.0, 1.0]),
        (Runtime::Urp, "_ScaleBiasRt") => fixed(&[-1.0, 1.0, 0.0, 0.0]),
        (Runtime::Urp, "_ScaleBias") => fixed(&[1.0, 0.0, 0.0, 0.0]),
        (
            Runtime::Birp,
            "_GlobalMipBias"
            | "_RTHandleScale"
            | "_ScaleBiasRt"
            | "_ScaleBias"
            | "_ScaledScreenParams"
            | "_MainLightPosition"
            | "_MainLightColor"
            | "_CameraOpaqueTexture_TexelSize",
        ) => vec![0; count * 4],
        // Canonical shared lighting & screen uniforms across URP and BiRP:
        (Runtime::Urp, "_MainLightPosition") | (Runtime::Birp, "_WorldSpaceLightPos0") => {
            fixed(&[0.577, 0.577, -0.577, 0.0])
        }
        (Runtime::Urp, "_MainLightColor") | (Runtime::Birp, "_LightColor0") => {
            fixed(&[0.95, 0.85, 0.75, 1.0])
        }
        (Runtime::Urp, "_ScaledScreenParams") | (_, "_ScreenParams") => {
            fixed(&[128.0, 128.0, 1.0 + 1.0 / 128.0, 1.0 + 1.0 / 128.0])
        }
        // Measured in Unity 6000.4.7f1: only this one has a negative height.
        (Runtime::Birp, "_GrabTexture_TexelSize") => {
            fixed(&[1.0 / 128.0, -1.0 / 128.0, 128.0, 128.0])
        }
        (Runtime::Urp, "_CameraOpaqueTexture_TexelSize") | (_, "_CameraDepthTexture_TexelSize") => {
            fixed(&[1.0 / 128.0, 1.0 / 128.0, 128.0, 128.0])
        }
        // Perspective camera (unity_OrthoParams.w == 0) in both URP and BiRP.
        (_, "unity_OrthoParams") => fixed(&[128.0, 128.0, 0.0, 0.0]),
        // Realistic distortion strength from `URP_Distortion.shader` so packed
        // UVs stay within each eye's half of the double-wide texture.
        (_, "_Strength") => fixed(&[0.05]),
        _ => values(item, element, scene),
    }
}
