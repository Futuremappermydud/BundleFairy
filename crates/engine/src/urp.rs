//! Rewrites Built-in Render Pipeline (BiRP) shaders for Unity's Universal Render
//! Pipeline (URP), on both D3D11 (PC) and GLES3 (Quest).
//!
//! Runs *after* stereo/multiview conversion so that `GrabPass` screen textures
//! have already been promoted to texture arrays before the `GrabPass` is dropped
//! and renamed to `_CameraOpaqueTexture`.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_unity::{
    ConstantBufferInfo, SerializedFile, ShaderBinding, ShaderEntry, ShaderParameter, ShaderProgram,
    StructParameter, Value,
};

use crate::shader_object::{
    Blob, D3D11, GLES3_PROGRAMS, GRAB_PASS, Names, PlayerBlob, SHADER_CLASS, STAGES, array_mut,
    in_shader, integer, keep_programs, set_integer, set_platform,
};

mod built_in;
pub use built_in::convert_to_built_in;

const GLES3: u64 = 9;
const USE_PASS: i64 = 1;
const RENDER_PIPELINE: &str = "RenderPipeline";
const UNIVERSAL_PIPELINE: &str = "UniversalPipeline";
const LIGHT_MODE: &str = "LIGHTMODE";
const UNIVERSAL_FORWARD: &str = "UniversalForward";
const SRP_DEFAULT_UNLIT: &str = "SRPDefaultUnlit";
const SHADOW_CASTER: &str = "ShadowCaster";
const OPAQUE_TEXTURE: &str = "_CameraOpaqueTexture";
const GRAB_TEXTURE: &str = "_GrabTexture";
const HLSLCC_ZCMP: &str = "hlslcc_zcmp";
const STEREO_VIEW_BUFFER: &str = "UnityStereoViewBuffer";
const STEREO_GLOBALS: &str = "UnityStereoGlobals";
const STEREO_GLOBALS_SIZE: i32 = 68 * 16;

/// Rewrites every BiRP `Shader` object in `file` for URP.
/// Returns `true` if at least one shader changed.
pub fn convert_shaders(
    file: &mut SerializedFile,
    api: u64,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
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
        match convert_shader(&mut shader, api, limits).map_err(|e| in_shader(&name, e))? {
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

/// Refuses shaders that the built-in pipeline cannot draw. It skips each
/// SubShader made for another pipeline, so one of its own has to be there.
pub fn check_built_in(file: &SerializedFile, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id != SHADER_CLASS {
            continue;
        }
        let shader = file.read_fields(object, limits, |field| field == "m_ParsedForm")?;
        let form = shader.field("m_ParsedForm")?;
        let mut other = None;
        for sub in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
            other = tag_value(sub.field("m_Tags")?, RENDER_PIPELINE);
            if other.is_none() {
                break;
            }
        }
        if let Some(pipeline) = other {
            let name = form.field("m_Name")?.as_str().unwrap_or_default();
            return Err(Error::Unsupported(format!(
                "shader {name}: translating it from {pipeline} to the built-in pipeline"
            )));
        }
    }
    Ok(())
}

/// Verifies every shader in `file` is already URP and `convert_shaders` is a no-op.
pub fn check_shaders(file: &SerializedFile, api: u64, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id != SHADER_CLASS {
            continue;
        }
        let mut shader = file.read_object(object, limits)?;
        if !matches!(
            convert_shader(&mut shader, api, limits)?,
            ShaderOutcome::Unchanged
        ) {
            return Err(Error::Malformed("URP shader did not verify".into()));
        }
    }
    Ok(())
}

enum ShaderOutcome {
    Unchanged,
    Converted(String),
}

#[derive(Default)]
struct ShaderStats {
    grab_passes: usize,
    dropped_passes: usize,
    remapped_lighting: bool,
    remapped_grab: bool,
    has_birp_vertex_lights: bool,
    has_birp_shadows: bool,
}

fn convert_shader(shader: &mut Value, api: u64, limits: &Limits) -> Result<ShaderOutcome> {
    let form = shader.field("m_ParsedForm")?;
    let sub_shaders = form.field("m_SubShaders")?.as_array().unwrap_or_default();
    if sub_shaders.is_empty() {
        return Ok(ShaderOutcome::Unchanged);
    }

    // Check existing RenderPipeline tags across SubShaders.
    let mut all_urp = true;
    for sub in sub_shaders {
        match tag_value(sub.field("m_Tags")?, RENDER_PIPELINE) {
            Some(UNIVERSAL_PIPELINE) => {}
            Some(other) => {
                return Err(Error::Unsupported(format!(
                    "shader targets another render pipeline ({other})"
                )));
            }
            None => all_urp = false,
        }
    }
    if all_urp {
        return Ok(ShaderOutcome::Unchanged);
    }

    // Read the compiled shader blob BEFORE dropping passes, because Unity 2021+
    // `Blob::read_player` uses `m_ParameterBlobIndices` across all passes to
    // distinguish `Parameters` entries from `Program` entries in the blob table.
    let has_programs = !shader
        .field("platforms")?
        .as_array()
        .unwrap_or_default()
        .is_empty();
    let modern = shader
        .field("m_ParsedForm")?
        .get("m_KeywordNames")
        .is_some();
    // Quest files can have GLES2 or Vulkan programs too. The first cannot be used
    // by URP, and the second not be read.
    let several = shader.field("platforms")?.as_array().map_or(0, <[_]>::len) > 1;
    if several && api != GLES3 {
        return Err(Error::Unsupported("several graphics APIs".into()));
    }
    let mut player_blob = if has_programs && (modern || several) {
        Some(Blob::read_among(shader, api, limits)?)
    } else {
        None
    };
    let mut legacy_blob = if has_programs && !modern && !several {
        Some(Blob::read(shader, api, limits)?)
    } else {
        None
    };

    let mut stats = ShaderStats::default();
    let mut grabbed_textures = BTreeSet::new();

    // Rewrite SubShaders and Passes in m_ParsedForm.
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            set_tag(
                sub.field_mut("m_Tags")?,
                RENDER_PIPELINE,
                UNIVERSAL_PIPELINE,
            )?;
            let passes = array_mut(sub.field_mut("m_Passes")?)?;
            let mut kept = Vec::with_capacity(passes.len());
            let mut forward_count = 0usize;

            for mut pass in passes.drain(..) {
                let kind = integer(&pass, "m_Type")?;
                if several {
                    keep_programs(&mut pass, GLES3_PROGRAMS)?;
                    set_platform(&mut pass, GLES3 as u8);
                }
                if kind == GRAB_PASS {
                    let tex = pass
                        .get("m_TextureName")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let name = if tex.is_empty() { GRAB_TEXTURE } else { tex };
                    grabbed_textures.insert(name.to_owned());
                    stats.grab_passes += 1;
                    continue;
                }
                if kind == USE_PASS {
                    return Err(Error::Unsupported("UsePass in URP conversion".into()));
                }
                if kind != 0 {
                    return Err(Error::Unsupported(format!("unknown pass type {kind}")));
                }

                let state = pass.field_mut("m_State")?;
                let tags = state.field_mut("m_Tags")?;
                let light_mode = tag_value_ci(tags, LIGHT_MODE).map(str::to_ascii_uppercase);
                match light_mode.as_deref() {
                    None | Some("FORWARDBASE" | "ALWAYS") => {
                        let target_mode = match forward_count {
                            0 => UNIVERSAL_FORWARD,
                            1 => SRP_DEFAULT_UNLIT,
                            _ => {
                                return Err(Error::Unsupported(
                                    "more than two forward passes in a subshader".into(),
                                ));
                            }
                        };
                        forward_count += 1;
                        set_tag_ci(tags, LIGHT_MODE, target_mode)?;
                        set_tag(tags, RENDER_PIPELINE, UNIVERSAL_PIPELINE)?;
                        kept.push(pass);
                    }
                    Some("SHADOWCASTER") => {
                        set_tag_ci(tags, LIGHT_MODE, SHADOW_CASTER)?;
                        set_tag(tags, RENDER_PIPELINE, UNIVERSAL_PIPELINE)?;
                        kept.push(pass);
                    }
                    Some(
                        "FORWARDADD" | "DEFERRED" | "META" | "PREPASSBASE" | "PREPASSFINAL"
                        | "VERTEX" | "VERTEXLM" | "VERTEXLMRGBM"
                        // For the editor's scene view.
                        | "SCENESELECTIONPASS" | "PICKING"
                        // URP draws this one, but the built-in pipeline never does.
                        | "DEPTHONLY",
                    ) => {
                        stats.dropped_passes += 1;
                    }
                    Some(other) => {
                        return Err(Error::Unsupported(format!(
                            "unsupported LightMode {other} for URP"
                        )));
                    }
                }
            }
            *passes = kept;
        }
    }

    // Build deterministic BiRP -> URP rename table for this shader.
    let renames = build_renames(&grabbed_textures);

    // Apply renames to every kept pass's m_NameIndices and note watched BiRP uniforms.
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            for pass in array_mut(sub.field_mut("m_Passes")?)? {
                apply_pass_renames(pass, &renames, &mut stats)?;
            }
        }
    }

    // Apply renames to compiled shader blob metadata (and GLSL source for GLES3).
    if let Some(mut blob) = player_blob.take() {
        for entry in &mut blob.programs.programs {
            match entry {
                ShaderEntry::Program(program) => {
                    rename_program(program, api, &renames, &mut stats);
                }
                ShaderEntry::Parameters(params) => {
                    rename_buffers(&mut params.buffers, &renames, &mut stats);
                    rename_bindings(&mut params.bindings, &renames, &mut stats);
                }
            }
        }
        if stats.dropped_passes > 0 && modern {
            compact_player_blob(shader, &mut blob)?;
        }
        if several {
            blob.write_only(shader, GLES3 as u32)?;
        } else {
            blob.write(shader)?;
        }
    } else if let Some(mut blob) = legacy_blob.take() {
        for program in &mut blob.programs.programs {
            rename_program(program, api, &renames, &mut stats);
        }
        blob.write(shader)?;
    }

    Ok(ShaderOutcome::Converted(format_note(&stats)))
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

fn build_renames(grabbed_textures: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut renames = BTreeMap::new();
    renames.insert("_WorldSpaceLightPos0".into(), "_MainLightPosition".into());
    renames.insert("_LightColor0".into(), "_MainLightColor".into());
    renames.insert("UnityLighting".into(), "UnityUrpLighting".into());
    // Always map default _GrabTexture in case a shader reads another shader's grab pass.
    insert_grab_renames(&mut renames, GRAB_TEXTURE);
    for name in grabbed_textures {
        insert_grab_renames(&mut renames, name);
    }
    renames
}

fn insert_grab_renames(renames: &mut BTreeMap<String, String>, name: &str) {
    if name == OPAQUE_TEXTURE {
        return;
    }
    renames.insert(name.to_owned(), OPAQUE_TEXTURE.to_owned());
    renames.insert(
        format!("{name}_TexelSize"),
        format!("{OPAQUE_TEXTURE}_TexelSize"),
    );
    renames.insert(format!("{name}_ST"), format!("{OPAQUE_TEXTURE}_ST"));
}

fn apply_pass_renames(
    pass: &mut Value,
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) -> Result<()> {
    if pass.get("m_NameIndices").is_none() {
        return Ok(());
    }
    let mut names = Names::new(pass)?;
    let existing: Vec<String> = pass
        .field("m_NameIndices")?
        .as_map()
        .unwrap_or_default()
        .iter()
        .filter_map(|(k, _)| k.as_str().map(str::to_owned))
        .collect();
    let mut changed = false;
    for old in existing {
        if old == "unity_4LightPosX0" || old == "unity_LightColor" {
            stats.has_birp_vertex_lights = true;
        }
        if old == "_ShadowMapTexture" || old == "unity_WorldToShadow" {
            stats.has_birp_shadows = true;
        }
        if let Some(new) = renames.get(&old) {
            record_rename_stat(&old, stats);
            names.rename(&old, new)?;
            changed = true;
        }
    }
    if changed {
        names.write(pass)?;
    }
    Ok(())
}

fn rename_program(
    program: &mut ShaderProgram,
    api: u64,
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) {
    rename_buffers(&mut program.buffers, renames, stats);
    rename_bindings(&mut program.bindings, renames, stats);
    if api == GLES3
        && !program.code.is_empty()
        && let Ok(source) = std::str::from_utf8(&program.code)
    {
        let rewritten = rewrite_glsl_identifiers(source, renames);
        if rewritten != source {
            program.code = rewritten.into_bytes();
        }
    }
}

fn rename_buffers(
    buffers: &mut [ConstantBufferInfo],
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) {
    for buffer in buffers {
        if let Some(new) = renames.get(&buffer.name) {
            record_rename_stat(&buffer.name, stats);
            buffer.name = new.clone();
        }
        rename_params(&mut buffer.parameters, renames, stats);
        rename_structs(&mut buffer.structs, renames, stats);
    }
}

fn rename_params(
    params: &mut [ShaderParameter],
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) {
    for param in params {
        if let Some(new) = renames.get(&param.name) {
            record_rename_stat(&param.name, stats);
            param.name = new.clone();
        }
    }
}

fn rename_structs(
    structs: &mut [StructParameter],
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) {
    for item in structs {
        rename_params(&mut item.members, renames, stats);
    }
}

fn rename_bindings(
    bindings: &mut [ShaderBinding],
    renames: &BTreeMap<String, String>,
    stats: &mut ShaderStats,
) {
    for binding in bindings {
        if let Some(new) = renames.get(&binding.name) {
            record_rename_stat(&binding.name, stats);
            binding.name = new.clone();
        }
    }
}

fn record_rename_stat(old: &str, stats: &mut ShaderStats) {
    if old == "_WorldSpaceLightPos0" || old == "_LightColor0" || old == "UnityLighting" {
        stats.remapped_lighting = true;
    } else {
        stats.remapped_grab = true;
    }
}

fn format_note(stats: &ShaderStats) -> String {
    let mut parts = vec!["converted to URP".to_owned()];
    if stats.grab_passes > 0 || stats.remapped_grab {
        parts.push("mapped GrabPass to _CameraOpaqueTexture (captures opaques only)".into());
    }
    if stats.dropped_passes > 0 {
        parts.push(format!(
            "dropped {} built-in-only pass(es)",
            stats.dropped_passes
        ));
    }
    if stats.remapped_lighting {
        parts.push("mapped BiRP main light to URP _MainLightPosition/_MainLightColor".into());
    }
    if stats.has_birp_vertex_lights {
        parts.push("BiRP vertex lights are not populated in URP".into());
    }
    if stats.has_birp_shadows {
        parts.push("BiRP shadow uniforms may differ in URP".into());
    }
    parts.join("; ")
}

/// Replaces complete GLSL identifiers matching `renames` (and `hlslcc_zcmp<old>`),
/// skipping line/block comments and preserving all other source bytes.
fn rewrite_glsl_identifiers(source: &str, renames: &BTreeMap<String, String>) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        let Some(&b) = bytes.get(i) else {
            break;
        };
        // Skip line comments.
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            i += 2;
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b'\n' {
                    break;
                }
            }
            if let Some(slice) = source.get(start..i) {
                out.push_str(slice);
            }
            continue;
        }
        // Skip block comments.
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i < bytes.len() {
                if bytes.get(i) == Some(&b'*') && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if let Some(slice) = source.get(start..i) {
                out.push_str(slice);
            }
            continue;
        }
        // Identifier token.
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while bytes.get(i).copied().is_some_and(is_ident_continue) {
                i += 1;
            }
            if let Some(ident) = source.get(start..i) {
                if let Some(new) = renames.get(ident) {
                    out.push_str(new);
                } else if let Some(rest) = ident.strip_prefix(HLSLCC_ZCMP)
                    && let Some(new) = renames.get(rest)
                {
                    out.push_str(HLSLCC_ZCMP);
                    out.push_str(new);
                } else {
                    out.push_str(ident);
                }
            }
            continue;
        }
        // Copy UTF-8 char.
        if let Some(ch) = source.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        d3d11::tests::player::{UNITYS, shader},
        shader_object::{passes, stage_variants, variant_keywords},
    };

    fn fields(fields: Vec<(&str, Value)>) -> Value {
        Value::Struct(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    fn tag_map(pairs: &[(&str, &str)]) -> Value {
        fields(vec![(
            "tags",
            Value::Map(
                pairs
                    .iter()
                    .map(|(k, v)| (Value::String((*k).into()), Value::String((*v).into())))
                    .collect(),
            ),
        )])
    }

    fn make_pass(kind: i32, tags: &[(&str, &str)], grab: &str, names: &[(&str, i32)]) -> Value {
        fields(vec![
            ("m_Type", Value::I32(kind)),
            ("m_TextureName", Value::String(grab.into())),
            ("m_State", fields(vec![("m_Tags", tag_map(tags))])),
            (
                "m_NameIndices",
                Value::Map(
                    names
                        .iter()
                        .map(|(k, v)| (Value::String((*k).into()), Value::I32(*v)))
                        .collect(),
                ),
            ),
        ])
    }

    #[test]
    fn rewrites_tags_drops_grab_and_legacy_passes_and_is_idempotent() {
        let mut shader = fields(vec![
            ("platforms", Value::Array(Vec::new())),
            (
                "m_ParsedForm",
                fields(vec![
                    ("m_Name", Value::String("Demo/BiRP".into())),
                    (
                        "m_SubShaders",
                        Value::Array(vec![fields(vec![
                            ("m_Tags", tag_map(&[("QUEUE", "Transparent")])),
                            (
                                "m_Passes",
                                Value::Array(vec![
                                    make_pass(2, &[], "_SceneColor", &[]),
                                    make_pass(
                                        0,
                                        &[("LIGHTMODE", "FORWARDBASE")],
                                        "",
                                        &[
                                            ("_SceneColor", 0),
                                            ("_WorldSpaceLightPos0", 1),
                                            ("_LightColor0", 2),
                                            ("UnityLighting", 3),
                                        ],
                                    ),
                                    make_pass(0, &[("LIGHTMODE", "FORWARDADD")], "", &[]),
                                    make_pass(0, &[("LIGHTMODE", "SceneSelectionPass")], "", &[]),
                                    make_pass(0, &[("LIGHTMODE", "DepthOnly")], "", &[]),
                                    make_pass(0, &[], "", &[]),
                                    make_pass(0, &[("LIGHTMODE", "SHADOWCASTER")], "", &[]),
                                ]),
                            ),
                        ])]),
                    ),
                ]),
            ),
        ]);

        let outcome = convert_shader(&mut shader, 4, &Limits::default()).unwrap();
        assert!(matches!(outcome, ShaderOutcome::Converted(_)));

        // Second run is a no-op (idempotent).
        let second = convert_shader(&mut shader, 4, &Limits::default()).unwrap();
        assert!(matches!(second, ShaderOutcome::Unchanged));

        let sub = &shader
            .field("m_ParsedForm")
            .unwrap()
            .field("m_SubShaders")
            .unwrap()
            .as_array()
            .unwrap()[0];
        assert_eq!(
            tag_value(sub.field("m_Tags").unwrap(), RENDER_PIPELINE),
            Some(UNIVERSAL_PIPELINE)
        );
        let passes = sub.field("m_Passes").unwrap().as_array().unwrap();
        // GrabPass, FORWARDADD and the two that are never drawn dropped; 3 passes remain: UniversalForward, SRPDefaultUnlit, ShadowCaster.
        assert_eq!(passes.len(), 3);
        assert_eq!(
            tag_value(
                passes[0].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some(UNIVERSAL_FORWARD)
        );
        assert_eq!(
            tag_value(
                passes[1].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some(SRP_DEFAULT_UNLIT)
        );
        assert_eq!(
            tag_value(
                passes[2].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some(SHADOW_CASTER)
        );

        let names: BTreeMap<_, _> = passes[0]
            .field("m_NameIndices")
            .unwrap()
            .as_map()
            .unwrap()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str()?, v.as_i64()?)))
            .collect();
        assert_eq!(names.get("_CameraOpaqueTexture"), Some(&0));
        assert_eq!(names.get("_MainLightPosition"), Some(&1));
        assert_eq!(names.get("_MainLightColor"), Some(&2));
        assert_eq!(names.get("UnityUrpLighting"), Some(&3));
    }

    #[test]
    fn keeps_the_programs_of_one_graphics_api() {
        let record = |kind| fields(vec![("m_GpuProgramType", Value::I8(kind))]);
        let pass = |kinds: &[i8]| {
            let records = kinds.iter().copied().map(record).collect();
            let stage = fields(vec![("m_SubPrograms", Value::Array(records))]);
            fields(vec![("progVertex", stage)])
        };
        let mut mixed = pass(&[5, 4, 5, 3]);
        keep_programs(&mut mixed, GLES3_PROGRAMS).unwrap();
        assert_eq!(mixed, pass(&[4, 3]));
        assert!(keep_programs(&mut pass(&[5]), GLES3_PROGRAMS).is_err());
        assert!(keep_programs(&mut pass(&[]), GLES3_PROGRAMS).is_ok());
    }

    /// Unity 2021 usually builds Quest shaders for Vulkan too.
    #[test]
    fn keeps_only_opengl_es_of_a_shader_with_vulkan() {
        let limits = Limits::default();
        let both = [&[][..], &[2], &[3]];
        let mut converted = shader(UNITYS, &both);
        let outcome = convert_shader(&mut converted, GLES3, &limits).unwrap();
        assert!(matches!(outcome, ShaderOutcome::Converted(_)));
        assert_eq!(
            *converted.field("platforms").unwrap(),
            Value::Array(vec![Value::U32(GLES3 as u32)])
        );
        assert_eq!(
            *converted.field("stageCounts").unwrap(),
            Value::Array(vec![Value::U32(1)])
        );
        let form = converted.field("m_ParsedForm").unwrap();
        let pass = passes(form).unwrap()[0];
        assert_eq!(*pass.field("m_Platforms").unwrap(), Value::Bytes(vec![9]));
        // One for each hardware tier, and none of the three Vulkan ones.
        let blob = Blob::read_player(&converted, GLES3, &limits).unwrap();
        let variants = stage_variants(pass, "progVertex").unwrap();
        let groups: Vec<_> = variants.iter().map(|variant| variant.group).collect();
        assert_eq!(groups, [0, 0, 0, 1, 1, 1, 2, 2, 2]);
        for variant in &variants {
            let program = blob.resolve(pass, "progVertex", variant).unwrap();
            assert_eq!(program.kind, 4);
            let words = variant_keywords(form, pass, variant.record).unwrap();
            assert_eq!(words, program.keywords);
        }
        // Nothing is left to do.
        let again = convert_shader(&mut converted, GLES3, &limits).unwrap();
        assert!(matches!(again, ShaderOutcome::Unchanged));
    }

    #[test]
    fn rewrites_glsl_identifiers_without_touching_comments_or_substrings() {
        let mut grabs = BTreeSet::new();
        grabs.insert("_SceneColor".into());
        let renames = build_renames(&grabs);
        let src = "// _WorldSpaceLightPos0 in comment\nuniform vec4 _WorldSpaceLightPos0;\nuniform vec4 _WorldSpaceLightPos0Extra;\nuniform sampler2DArray _SceneColor;\nuniform sampler2DShadow hlslcc_zcmp_SceneColor;\n/* _LightColor0 */ col = _LightColor0.rgb;\n";
        let out = rewrite_glsl_identifiers(src, &renames);
        assert!(out.contains("// _WorldSpaceLightPos0 in comment"));
        assert!(out.contains("uniform vec4 _MainLightPosition;"));
        assert!(out.contains("uniform vec4 _WorldSpaceLightPos0Extra;"));
        assert!(out.contains("uniform sampler2DArray _CameraOpaqueTexture;"));
        assert!(out.contains("uniform sampler2DShadow hlslcc_zcmp_CameraOpaqueTexture;"));
        assert!(out.contains("/* _LightColor0 */ col = _MainLightColor.rgb;"));
    }
}
