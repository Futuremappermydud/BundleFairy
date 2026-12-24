use std::{collections::BTreeMap, fs};

use anyhow::{Result, ensure};
use bundle_fairy::{Limits, Platform};
use bundle_fairy_shader::glsl::parse::parse;
use bundle_fairy_unity::ShaderProgram;

use crate::{Manifest, quest::half, render, root, verified};

pub(crate) fn programs() -> Result<BTreeMap<Vec<u8>, (String, ShaderProgram)>> {
    let manifest = fs::read_to_string(root().join("corpus/manifest.toml"))?;
    let mut unique = BTreeMap::new();
    for asset in toml::from_str::<Manifest>(&manifest)?.asset {
        if asset.kind != "saber_whacker" {
            continue;
        }
        let Some(bytes) = half(&verified(&asset)?, Platform::Android)? else {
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
            for program in render::programs(shader, &Limits::default())? {
                if !program.code.is_empty() && matches!(program.kind, 3 | 4) {
                    unique
                        .entry(program.code.clone())
                        .or_insert_with(|| (name.clone(), program));
                }
            }
        }
    }
    Ok(unique)
}

pub fn check() -> Result<()> {
    let programs = programs()?;
    let limits = Limits::default();
    let mut passed = 0;
    let mut multiview = 0;
    for (index, (source, (name, _))) in programs.iter().enumerate() {
        match std::str::from_utf8(source)
            .map_err(anyhow::Error::from)
            .and_then(|source| Ok(parse(source, &limits)?))
        {
            Ok(parsed) => {
                passed += 1;
                multiview += usize::from(parsed.multiview);
            }
            Err(error) => eprintln!("{index} {name}: {error}"),
        }
    }
    let total = programs.len();
    println!("{passed} of {total} distinct GLES programs parsed ({multiview} multiview)");
    ensure!(passed == total, "{} programs failed", total - passed);
    Ok(())
}
