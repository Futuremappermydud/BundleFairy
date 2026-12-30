//! Rewrites shaders for another render pipeline.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_unity::{SerializedFile, ShaderEntry, Value};

use crate::shader::object::{
    PlayerBlob, SHADER_CLASS, STAGES, array_mut, blob_index, in_shader, integer, passes,
    set_integer, stage_variants,
};

mod bytecode;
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

/// Converts every shader in `file`, and returns whether any changed. Shaders with
/// `UsePass` come last, because they depend on what became of the passes they name.
fn convert_each(
    file: &mut SerializedFile,
    api: u64,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
    convert: fn(&mut Value, u64, &Limits, &NamedPasses) -> Result<ShaderOutcome>,
) -> Result<bool> {
    let mut changed = false;
    let mut named = NamedPasses::default();
    let mut waiting = Vec::new();
    let objects: Vec<_> = file.objects.iter().map(|object| object.path_id).collect();
    for path_id in objects {
        let Some(object) = file.object(path_id) else {
            continue;
        };
        if file.object_type(object)?.class_id != SHADER_CLASS {
            continue;
        }
        let shader = file.read_object(object, limits)?;
        if has_use_pass(&shader)? {
            named.waiting.insert(shader_name(&shader)?.to_uppercase());
            waiting.push(path_id);
            continue;
        }
        let (is_new, shader) = convert_one(file, path_id, shader, report, |shader| {
            convert(shader, api, limits, &named)
        })?;
        changed |= is_new;
        named.add(&shader)?;
    }
    for path_id in waiting {
        let Some(object) = file.object(path_id) else {
            continue;
        };
        let shader = file.read_object(object, limits)?;
        let (is_new, _) = convert_one(file, path_id, shader, report, |shader| {
            convert(shader, api, limits, &named)
        })?;
        changed |= is_new;
    }
    Ok(changed)
}

/// Converts one shader, and returns whether it changed and what it is now.
fn convert_one(
    file: &mut SerializedFile,
    path_id: i64,
    mut shader: Value,
    report: &mut Vec<ReportEntry>,
    convert: impl Fn(&mut Value) -> Result<ShaderOutcome>,
) -> Result<(bool, Value)> {
    let name = shader_name(&shader)?.to_owned();
    let note = match convert(&mut shader).map_err(|e| in_shader(&name, e))? {
        ShaderOutcome::Unchanged => return Ok((false, shader)),
        ShaderOutcome::Converted(note) => note,
    };
    file.replace_object(path_id, &shader)?;
    report.push(ReportEntry {
        kind: "shader".into(),
        name,
        fidelity: Fidelity::Translated,
        note: Some(note),
    });
    Ok((true, shader))
}

fn shader_name(shader: &Value) -> Result<&str> {
    let name = shader.field("m_ParsedForm")?.field("m_Name")?;
    Ok(name.as_str().unwrap_or(""))
}

fn has_use_pass(shader: &Value) -> Result<bool> {
    let passes = passes(shader.field("m_ParsedForm")?)?;
    let kinds = passes.iter().map(|pass| pass.get("m_Type"));
    Ok(kinds.flatten().any(|kind| kind.as_i64() == Some(USE_PASS)))
}

/// What became of the passes that a `UsePass` can name. Unity ignores case in
/// these names, so all are in upper case.
#[derive(Default)]
struct NamedPasses {
    /// The light mode of each kept pass, by `SHADER/PASS`.
    light_modes: BTreeMap<String, Option<String>>,
    converted: BTreeSet<String>,
    /// Shaders that have a `UsePass` themselves.
    waiting: BTreeSet<String>,
}

/// A pass that a `UsePass` names.
#[derive(Debug, PartialEq, Eq)]
enum Used {
    Kept(Option<String>),
    Dropped,
    /// The shadow pass of a shader that comes with Unity.
    BuiltInShadow,
}

impl NamedPasses {
    fn add(&mut self, shader: &Value) -> Result<()> {
        let shader_name = shader_name(shader)?.to_uppercase();
        for pass in passes(shader.field("m_ParsedForm")?)? {
            let Some(state) = pass.get("m_State") else {
                continue;
            };
            let Some(name) = state.get("m_Name").and_then(Value::as_str) else {
                continue;
            };
            let tags = state.field("m_Tags")?;
            let light_mode = tag_value_ci(tags, LIGHT_MODE).map(str::to_owned);
            self.light_modes
                .entry(format!("{shader_name}/{}", name.to_uppercase()))
                .or_insert(light_mode);
        }
        self.converted.insert(shader_name);
        Ok(())
    }

    fn find(&self, pass: &Value) -> Result<Used> {
        let name = pass.field("m_UseName")?.as_str().unwrap_or("");
        let upper = name.to_uppercase();
        if let Some(light_mode) = self.light_modes.get(&upper) {
            return Ok(Used::Kept(light_mode.clone()));
        }
        let (shader, pass) = upper.rsplit_once('/').unwrap_or(("", &upper));
        if self.waiting.contains(shader) {
            return Err(Error::Unsupported(format!(
                "UsePass of {name}, whose shader has one too"
            )));
        }
        if self.converted.contains(shader) {
            return Ok(Used::Dropped);
        }
        if shader.starts_with("LEGACY SHADERS/") && pass == "SHADOWCASTER" {
            return Ok(Used::BuiltInShadow);
        }
        Err(Error::Unsupported(format!(
            "UsePass of {name}, which is not in the bundle"
        )))
    }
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

fn remove_tag_ci(tag_map: &mut Value, key: &str) -> Result<()> {
    let entries = match tag_map.field_mut("tags")? {
        Value::Map(entries) => entries,
        _ => return Err(Error::Malformed("expected tag map".into())),
    };
    entries.retain(|(k, _)| !k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(key)));
    Ok(())
}
