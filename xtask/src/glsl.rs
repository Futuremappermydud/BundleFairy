use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use bundle_fairy::{Limits, Platform, stage_variants};
use bundle_fairy_shader::glsl::parse::parse;
use bundle_fairy_unity::{ShaderProgram, ShaderPrograms, Value};

use crate::{corpus::assets, quest::half, render};

/// Unity's number for OpenGL ES 3.
const GLES3: u64 = 9;
/// Unity's program types for OpenGL ES 3.1 with the extensions that geometry
/// shaders need, 3.1 and 3.0.
const GLES_KINDS: [i64; 3] = [2, 3, 4];

/// What the parser does not support yet, and how many programs need it. All are
/// from Vivify maps.
const REFUSED: [(&str, usize); 4] = [
    ("fragment output name", 10),
    ("varying name gs_", 8),
    ("function declaration int_bitfieldInsert", 4),
    ("local or global array type", 2),
];

pub(crate) fn programs() -> Result<BTreeMap<Vec<u8>, (String, ShaderProgram)>> {
    let mut unique = BTreeMap::new();
    for asset in assets()?.iter().filter(|asset| asset.is_for_quest()) {
        let Some(bytes) = half(&asset.read()?, Platform::Android)? else {
            continue;
        };
        let shaders: BTreeMap<_, _> = render::shaders(&bytes)?.into_iter().collect();
        for shader in shaders.values() {
            let name = shader.field("m_ParsedForm")?.field("m_Name")?;
            let name = format!("{} {}", asset.id, name.as_str().unwrap_or_default());
            if shader
                .field("compressedBlob")?
                .as_bytes()
                .is_some_and(|b| b.is_empty())
            {
                continue;
            }
            for program in gles_programs(shader).with_context(|| name.clone())? {
                unique
                    .entry(program.code.clone())
                    .or_insert_with(|| (name.clone(), program));
            }
        }
    }
    Ok(unique)
}

/// Which of [`REFUSED`] an error is about.
pub(crate) fn refusal(error: &str) -> Option<usize> {
    REFUSED
        .iter()
        .position(|(reason, _)| error.contains(reason))
}

/// The GLES programs of a shader, with their parameters. The library does not
/// read these if a shader from Unity 2021 or later has Vulkan ones too, as it
/// could not write it back.
fn gles_programs(shader: &Value) -> Result<Vec<ShaderProgram>> {
    // The entries of each variant's program and parameters. Those of Vulkan
    // variants count from the start of the programs for Vulkan.
    let mut entries = BTreeMap::new();
    for pass in render::passes(shader)? {
        for stage in render::STAGES.into_iter().chain(["progGeometry"]) {
            for variant in stage_variants(pass, stage)? {
                let number = |field| anyhow::Ok(variant.record.field(field)?.as_i64());
                let kind = number("m_GpuProgramType")?.context("no program type")?;
                if GLES_KINDS.contains(&kind) {
                    let index = number("m_BlobIndex")?.context("no program index")?;
                    entries.insert(usize::try_from(index)?, variant.parameter_index);
                }
            }
        }
    }
    let (data, segmented) = render::program_data(shader, GLES3)?;
    let parameters: BTreeSet<_> = entries.values().flatten().copied().collect();
    let limits = Limits::default();
    let blob = ShaderPrograms::parse_with_parameters(&data, segmented, &parameters, &limits)?;
    let mut programs = Vec::new();
    for (index, parameters) in entries {
        let mut program = blob.program(index)?.clone();
        if program.code.is_empty() {
            continue;
        }
        if let Some(index) = parameters {
            let parameters = blob.parameters(index)?;
            program.buffers.clone_from(&parameters.buffers);
            program.bindings.clone_from(&parameters.bindings);
        }
        programs.push(program);
    }
    Ok(programs)
}

pub fn check() -> Result<()> {
    let programs = programs()?;
    let limits = Limits::default();
    let mut multiview = 0;
    let mut refused = [0; REFUSED.len()];
    let mut failed = 0;
    for (index, (source, (name, _))) in programs.iter().enumerate() {
        match std::str::from_utf8(source)
            .map_err(anyhow::Error::from)
            .and_then(|source| Ok(parse(source, &limits)?))
        {
            Ok(parsed) => multiview += usize::from(parsed.multiview),
            Err(error) => {
                let error = error.to_string();
                let known = refusal(&error).and_then(|index| refused.get_mut(index));
                if let Some(count) = known {
                    *count += 1;
                } else {
                    failed += 1;
                    eprintln!("{index} {name}: {error}");
                }
            }
        }
    }
    let total = programs.len();
    let passed = total - failed - refused.iter().sum::<usize>();
    println!("{passed} of {total} distinct GLES programs parsed ({multiview} multiview)");
    for ((reason, _), count) in REFUSED.iter().zip(refused) {
        println!("  {count} refused: {reason}");
    }
    ensure!(failed == 0, "{failed} programs failed");
    let expected = REFUSED.map(|(_, count)| count);
    ensure!(refused == expected, "expected to refuse {expected:?}");
    Ok(())
}
