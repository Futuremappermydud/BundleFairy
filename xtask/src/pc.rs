//! Converts Quest bundles for PC. For a `.whacker`, compares the result with the
//! PC half that Unity made from the same project.

#![allow(clippy::indexing_slicing)]

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Container, Limits, Platform, TargetProfile, convert, inspect};
use bundle_fairy_unity::{Bundle, SerializedFile, Value};

use crate::{
    corpus::{Asset, count, expect, note, unitys_pc_version},
    quest::{TEXTURES, check_archive, half, number, pixels, psnr, text, without},
    render::{passes, shaders},
    serialized::check_components,
};

const SHADER: i32 = 48;
const ASSET_BUNDLE: i32 = 142;
const TARGETS: [&str; 2] = ["pc-birp-spi", "pc-birp-sp"];
/// Why Quest shaders with a geometry stage cannot be converted yet.
const QUEST_GEOMETRY: &str = "tessellation and geometry shaders from Quest";
/// The bit of a geometry stage in `m_ProgramMask`.
const GEOMETRY_BIT: u64 = 1 << 3;

pub fn dir() -> PathBuf {
    crate::root().join("target/pc")
}

pub fn prepare() -> Result<()> {
    let dir = dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

/// Assets without a Quest half are converted to Quest first. All of those have to
/// make it back, except the ones with a geometry shader.
pub fn check(asset: &Asset, bytes: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let id = asset.id;
    let save =
        |kind: &str, bundle: &[u8]| fs::write(dir().join(format!("{id}-{kind}.bundle")), bundle);
    let mut unity = half(bytes, Platform::Windows)?;
    let has_quest = half(bytes, Platform::Android)?.is_some();
    let input = if has_quest {
        without(bytes, Platform::Windows)?
    } else {
        let quest = TargetProfile::by_id("quest-birp-multiview")?;
        let Some(quest) = asset.convert(bytes, quest)? else {
            return Ok(());
        };
        without(&quest.bytes, Platform::Windows)?
    };
    let quest = half(&input, Platform::Android)?.context("no Quest bundle")?;
    save("quest", &quest)?;
    // The version to draw next to ours, see `render pc`.
    if let Some(original) = &unity {
        save(if has_quest { "unity" } else { "original" }, original)?;
    } else if let Some(other) = unitys_pc_version(asset)? {
        let other = other.read()?;
        save("unity", &other)?;
        unity = Some(other);
    }
    // Without a Quest half by Unity there is nothing to compare metadata with.
    let unity = unity.filter(|_| has_quest);
    let from = if has_quest {
        "Unity's Quest"
    } else {
        "our own Quest"
    };
    let refusal = has_geometry(&quest)?.then_some(QUEST_GEOMETRY);
    for target in TARGETS {
        let profile = TargetProfile::by_id(target)?;
        let output = if has_quest {
            asset.convert(&input, profile)?
        } else {
            let output = convert(&input, profile, &limits);
            let output = expect(output, refusal).context(target)?;
            if let Some(output) = &output {
                check_components(&output.bytes).context(target)?;
            }
            output
        };
        let Some(output) = output else {
            note(format!("{id} {target} from {from}: refused"));
            count(format!("{target} from {from}: refused"));
            continue;
        };
        ensure!(
            convert(&input, profile, &limits)?.bytes == output.bytes,
            "output is not deterministic"
        );
        if inspect(&input, &limits)?.container == Container::Archive {
            check_archive(&input, &output.bytes)?;
        }
        let ours = half(&output.bytes, Platform::Windows)?.context("no PC bundle")?;
        save(target, &ours)?;
        if let Some(unity) = &unity {
            compare(id, &quest, &ours, unity).with_context(|| target)?;
        }
        count(format!("{target} from {from}: converted"));
    }
    Ok(())
}

fn has_geometry(bundle: &[u8]) -> Result<bool> {
    for shader in shaders(bundle)?.values() {
        for pass in passes(shader)? {
            let mask = pass.field("m_ProgramMask")?.as_u64().unwrap_or_default();
            if mask & GEOMETRY_BIT != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Compares our PC bundle with Unity's. If another version of Unity made that
/// one, its objects have other fields, and only the textures are compared.
fn compare(id: u32, quest: &[u8], ours: &[u8], unity: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let bundles = [
        Bundle::parse(quest, &limits)?,
        Bundle::parse(ours, &limits)?,
        Bundle::parse(unity, &limits)?,
    ];
    let mut files = Vec::new();
    for bundle in &bundles {
        let entry = bundle.files.iter().find(|entry| entry.flags & 4 != 0);
        let entry = entry.context("no serialized file")?;
        files.push(SerializedFile::parse(bundle.contents(entry), &limits)?);
    }
    let [_, ours, unity] = files.as_slice() else {
        bail!("expected three files");
    };
    ensure!(ours.raw_target == unity.raw_target, "target differs");
    let is_same_version = ours.unity_version == unity.unity_version;
    ensure!(
        !is_same_version || ours.types == unity.types,
        "types differ"
    );
    for object in &unity.objects {
        let class = unity.object_type(object)?.class_id;
        if !is_same_version && !TEXTURES.contains(&class) {
            continue;
        }
        let mut values = Vec::new();
        for file in &files {
            let object = file.object(object.path_id).context("missing object")?;
            values.push(file.read_object(object, &limits)?);
        }
        if class == SHADER {
            continue;
        }
        if TEXTURES.contains(&class) {
            let name = text(values[0].get("m_Name"));
            let formats = [
                number(&values[1], "m_TextureFormat")?,
                number(&values[2], "m_TextureFormat")?,
            ];
            count(format!(
                "textures: format {} for Unity's {}",
                formats[0], formats[1]
            ));
            let mut decoded = Vec::new();
            for (bundle, value) in bundles.iter().zip(&values) {
                decoded.push(pixels(bundle, value)?);
            }
            let (before, after) = (
                psnr(&decoded[0], &decoded[2]),
                psnr(&decoded[1], &decoded[2]),
            );
            count(match before - after {
                loss if loss <= 1.0 => {
                    "textures: within 1 dB of the Quest one's distance to Unity's"
                }
                loss if loss <= 3.0 => "textures: 1 to 3 dB further than the Quest one",
                _ => "textures: over 3 dB further than the Quest one",
            });
            if after < 30.0 {
                note(format!(
                    "{id} texture {name}: {after:.1} dB, Quest {before:.1} dB"
                ));
            }
            if !is_same_version {
                continue;
            }
            for value in &mut values {
                for field in ["m_TextureFormat", "m_CompleteImageSize", "image data"] {
                    *value.field_mut(field)? = Value::Bool(false);
                }
            }
        }
        for value in &mut values {
            if let Some(stream) = value.get_mut("m_StreamData") {
                *stream = Value::Bool(false);
            }
            if class == ASSET_BUNDLE {
                for field in ["m_Name", "m_AssetBundleName"] {
                    *value.field_mut(field)? = Value::Bool(false);
                }
            }
        }
        ensure!(
            values[1] == values[2],
            "object {} of class {class} differs",
            object.path_id
        );
        count("objects equal to Unity's");
    }
    Ok(())
}
