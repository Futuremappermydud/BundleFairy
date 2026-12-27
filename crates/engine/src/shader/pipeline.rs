//! Rewrites shaders for another render pipeline.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_unity::{SerializedFile, ShaderEntry, Value};

use crate::shader::object::{
    PlayerBlob, SHADER_CLASS, STAGES, array_mut, blob_index, in_shader, integer, passes,
    set_integer, stage_variants,
};

mod rename;
pub mod to_built_in;
pub mod to_urp;

const USE_PASS: i64 = 1;
const RENDER_PIPELINE: &str = "RenderPipeline";
const UNIVERSAL_PIPELINE: &str = "UniversalPipeline";
const LIGHT_MODE: &str = "LIGHTMODE";
const SHADOW_CASTER: &str = "ShadowCaster";
const OPAQUE_TEXTURE: &str = "_CameraOpaqueTexture";
const GRAB_TEXTURE: &str = "_GrabTexture";
const STEREO_VIEW_BUFFER: &str = "UnityStereoViewBuffer";

enum ShaderOutcome {
    Unchanged,
    Converted(String),
}

/// Converts every shader in `file`, and returns whether any changed.
fn convert_each(
    file: &mut SerializedFile,
    api: u64,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
    convert: fn(&mut Value, u64, &Limits) -> Result<ShaderOutcome>,
) -> Result<bool> {
    let mut changed = false;
    let objects: Vec<_> = file.objects.iter().map(|object| object.path_id).collect();
    for path_id in objects {
        let Some(object) = file.object(path_id) else {
            continue;
        };
        if file.object_type(object)?.class_id != SHADER_CLASS {
            continue;
        }
        let mut shader = file.read_object(object, limits)?;
        let name = shader
            .field("m_ParsedForm")?
            .field("m_Name")?
            .as_str()
            .unwrap_or("")
            .to_owned();
        match convert(&mut shader, api, limits).map_err(|e| in_shader(&name, e))? {
            ShaderOutcome::Unchanged => {}
            ShaderOutcome::Converted(note) => {
                file.replace_object(path_id, &shader)?;
                report.push(ReportEntry {
                    kind: "shader".into(),
                    name,
                    fidelity: Fidelity::Translated,
                    note: Some(note),
                });
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// The programs and parameters that the passes of a shader use. The blob still
/// has those of dropped passes, which must not decide how the rest converts.
fn used_entries(shader: &Value) -> Result<BTreeSet<usize>> {
    let mut used = BTreeSet::new();
    for pass in passes(shader.field("m_ParsedForm")?)? {
        for stage in STAGES.into_iter().chain(["progRayTracing"]) {
            for variant in stage_variants(pass, stage)? {
                used.insert(blob_index(variant.record)?);
                used.extend(variant.parameter_index);
            }
        }
    }
    Ok(used)
}

fn only<'a, T>(entries: &'a mut [T], used: &BTreeSet<usize>) -> impl Iterator<Item = &'a mut T> {
    let entries = entries.iter_mut().enumerate();
    entries.filter_map(|(index, entry)| used.contains(&index).then_some(entry))
}

fn compact_player_blob(shader: &mut Value, blob: &mut PlayerBlob) -> Result<()> {
    let mut remap: BTreeMap<usize, usize> = BTreeMap::new();
    let mut kept = Vec::new();
    let form = shader.field_mut("m_ParsedForm")?;
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            for stage in STAGES.into_iter().chain(["progRayTracing"]) {
                let Some(prog) = pass.get_mut(stage) else {
                    continue;
                };
                if let Some(groups) = prog.get_mut("m_PlayerSubPrograms") {
                    for group in array_mut(groups)? {
                        for record in array_mut(group)? {
                            let old = usize::try_from(integer(record, "m_BlobIndex")?)
                                .map_err(|_| Error::Malformed("negative m_BlobIndex".into()))?;
                            let new =
                                copy_entry(old, &blob.programs.programs, &mut remap, &mut kept)?;
                            set_integer(
                                record.field_mut("m_BlobIndex")?,
                                i64::try_from(new).map_err(|_| {
                                    Error::Unsupported("too many blob entries".into())
                                })?,
                            )?;
                        }
                    }
                }
                if let Some(groups) = prog.get_mut("m_ParameterBlobIndices") {
                    for group in array_mut(groups)? {
                        for item in array_mut(group)? {
                            let Some(raw) = item.as_i64() else {
                                continue;
                            };
                            if raw < 0 {
                                continue;
                            }
                            let old = usize::try_from(raw)
                                .map_err(|_| Error::Malformed("invalid parameter index".into()))?;
                            let new =
                                copy_entry(old, &blob.programs.programs, &mut remap, &mut kept)?;
                            set_integer(
                                item,
                                i64::try_from(new).map_err(|_| {
                                    Error::Unsupported("too many blob entries".into())
                                })?,
                            )?;
                        }
                    }
                }
            }
        }
    }
    blob.programs.programs = kept;
    Ok(())
}

fn copy_entry(
    old: usize,
    source: &[ShaderEntry],
    remap: &mut BTreeMap<usize, usize>,
    kept: &mut Vec<ShaderEntry>,
) -> Result<usize> {
    if let Some(&new) = remap.get(&old) {
        return Ok(new);
    }
    let entry = source
        .get(old)
        .ok_or_else(|| Error::Malformed(format!("missing shader blob entry {old}")))?;
    let new = kept.len();
    kept.push(entry.clone());
    remap.insert(old, new);
    Ok(new)
}

fn tag_value<'a>(tag_map: &'a Value, key: &str) -> Option<&'a str> {
    let entries = tag_map.field("tags").ok()?.as_map()?;
    entries
        .iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .and_then(|(_, v)| v.as_str())
}

fn tag_value_ci<'a>(tag_map: &'a Value, key: &str) -> Option<&'a str> {
    let entries = tag_map.field("tags").ok()?.as_map()?;
    entries
        .iter()
        .find(|(k, _)| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(key)))
        .and_then(|(_, v)| v.as_str())
}

fn set_tag(tag_map: &mut Value, key: &str, value: &str) -> Result<()> {
    let entries = match tag_map.field_mut("tags")? {
        Value::Map(entries) => entries,
        _ => return Err(Error::Malformed("expected tag map".into())),
    };
    for (k, v) in entries.iter_mut() {
        if k.as_str() == Some(key) {
            *v = Value::String(value.as_bytes().to_vec());
            return Ok(());
        }
    }
    entries.push((
        Value::String(key.as_bytes().to_vec()),
        Value::String(value.as_bytes().to_vec()),
    ));
    entries.sort_by(|(a, _), (b, _)| a.as_str().cmp(&b.as_str()));
    Ok(())
}

fn set_tag_ci(tag_map: &mut Value, key: &str, value: &str) -> Result<()> {
    let entries = match tag_map.field_mut("tags")? {
        Value::Map(entries) => entries,
        _ => return Err(Error::Malformed("expected tag map".into())),
    };
    for (k, v) in entries.iter_mut() {
        if k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(key)) {
            *k = Value::String(key.as_bytes().to_vec());
            *v = Value::String(value.as_bytes().to_vec());
            return Ok(());
        }
    }
    entries.push((
        Value::String(key.as_bytes().to_vec()),
        Value::String(value.as_bytes().to_vec()),
    ));
    entries.sort_by(|(a, _), (b, _)| a.as_str().cmp(&b.as_str()));
    Ok(())
}
