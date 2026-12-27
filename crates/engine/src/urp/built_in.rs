//! Rewrites Universal Render Pipeline (URP) shaders for Unity's Built-in Render
//! Pipeline (BiRP), on both D3D11 (PC) and GLES3 (Quest).
//!
//! Runs *before* stereo/multiview conversion so that URP-only passes are dropped
//! early, `UnityStereoViewBuffer` is mapped into BiRP's `UnityStereoGlobals`
//! layout, and synthesized `GrabPass` entries are visible to stereo screen-texture
//! handling.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_shader::urp::{BuiltInInput, ConstantOverride, stereo_view_row, to_built_in};
use bundle_fairy_unity::{
    ConstantBufferInfo, SerializedFile, ShaderBinding, ShaderBindingKind, ShaderEntry,
    ShaderParameter, ShaderProgram, StructParameter, Value,
};

use super::{
    D3D11, GLES3, GRAB_PASS, GRAB_TEXTURE, LIGHT_MODE, OPAQUE_TEXTURE, RENDER_PIPELINE,
    SHADOW_CASTER, STEREO_GLOBALS, STEREO_GLOBALS_SIZE, STEREO_VIEW_BUFFER, ShaderOutcome,
    UNIVERSAL_PIPELINE, USE_PASS, compact_player_blob, rewrite_glsl_identifiers, set_tag_ci,
    tag_value, tag_value_ci,
};
use crate::shader_object::{
    Blob, GLES3_PROGRAMS, Names, PlayerBlob, SHADER_CLASS, STAGES, array_mut, blob_index,
    in_shader, integer, keep_programs, set_integer, set_platform, split, stage_variants, unsigned,
};

const FORWARD_BASE: &str = "FORWARDBASE";

/// Rewrites every URP-only `Shader` object in `file` for the built-in render
/// pipeline. Shaders that already contain a built-in SubShader are left alone.
/// Returns `true` if at least one shader changed.
pub fn convert_to_built_in(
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

#[derive(Default)]
struct Stats {
    dropped_passes: usize,
    added_grab_passes: usize,
    remapped_lighting: bool,
    remapped_opaque: bool,
    remapped_screen_params: bool,
    remapped_stereo_view: bool,
    folded_constants: bool,
    has_urp_additional_lights: bool,
    has_urp_shadows: bool,
    has_urp_features: bool,
}

/// Hashable key for deduplicating D3D11 bytecode edits on shared blob entries.
#[derive(Clone, PartialEq, Eq, Hash)]
struct InputKey {
    stereo_view_buffer: Option<u32>,
    constants: Vec<(u32, u32, u8, [u32; 4])>,
}

impl InputKey {
    fn from_input(input: &BuiltInInput) -> Self {
        let mut constants: Vec<_> = input
            .constants
            .iter()
            .map(|c| (c.slot, c.row, c.mask, c.values.map(f32::to_bits)))
            .collect();
        constants.sort_unstable();
        Self {
            stereo_view_buffer: input.stereo_view_buffer,
            constants,
        }
    }
}

fn convert_shader(shader: &mut Value, api: u64, limits: &Limits) -> Result<ShaderOutcome> {
    let form = shader.field("m_ParsedForm")?;
    let sub_shaders = form.field("m_SubShaders")?.as_array().unwrap_or_default();
    if sub_shaders.is_empty() {
        return Ok(ShaderOutcome::Unchanged);
    }

    // If any SubShader has no RenderPipeline tag, BiRP already draws it and
    // skips the URP SubShaders, so leave the shader untouched.
    let mut has_built_in = false;
    let mut other_pipeline = None;
    for sub in sub_shaders {
        match tag_value(sub.field("m_Tags")?, RENDER_PIPELINE) {
            None => {
                has_built_in = true;
                break;
            }
            Some(UNIVERSAL_PIPELINE) => {}
            Some(other) => other_pipeline = Some(other.to_owned()),
        }
    }
    if has_built_in {
        return Ok(ShaderOutcome::Unchanged);
    }
    if let Some(other) = other_pipeline {
        return Err(Error::Unsupported(format!(
            "translating it from {other} to the built-in pipeline"
        )));
    }

    // Read the compiled shader blob BEFORE dropping passes so Unity 2021+
    // `m_ParameterBlobIndices` across all passes are known.
    let platform_count = shader
        .get("platforms")
        .and_then(Value::as_array)
        .map_or(0, <[_]>::len);
    let has_programs = platform_count > 0;
    let modern = shader
        .field("m_ParsedForm")?
        .get("m_KeywordNames")
        .is_some();
    let several = platform_count > 1;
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

    let mut stats = Stats::default();

    // Rewrite SubShaders and filter/update Passes in m_ParsedForm.
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            remove_tag(sub.field_mut("m_Tags")?, RENDER_PIPELINE)?;
            let passes = array_mut(sub.field_mut("m_Passes")?)?;
            let mut kept = Vec::with_capacity(passes.len());
            let mut had_normal = false;
            let mut kept_normal = false;

            for mut pass in passes.drain(..) {
                let Some(kind) = pass.get("m_Type").and_then(Value::as_i64) else {
                    kept.push(pass);
                    continue;
                };
                if several {
                    keep_programs(&mut pass, GLES3_PROGRAMS)?;
                    set_platform(&mut pass, GLES3 as u8);
                }
                if kind == GRAB_PASS {
                    kept.push(pass);
                    continue;
                }
                if kind == USE_PASS {
                    return Err(Error::Unsupported(
                        "UsePass in URP to built-in conversion".into(),
                    ));
                }
                if kind != 0 {
                    return Err(Error::Unsupported(format!("unknown pass type {kind}")));
                }

                had_normal = true;
                let state = pass.field_mut("m_State")?;
                let tags = state.field_mut("m_Tags")?;
                let light_mode = tag_value_ci(tags, LIGHT_MODE).map(str::to_ascii_uppercase);
                match light_mode.as_deref() {
                    None => {
                        remove_tag(tags, RENDER_PIPELINE)?;
                        kept_normal = true;
                        kept.push(pass);
                    }
                    Some("UNIVERSALFORWARD" | "UNIVERSALFORWARDONLY") => {
                        remove_tag(tags, RENDER_PIPELINE)?;
                        set_tag_ci(tags, LIGHT_MODE, FORWARD_BASE)?;
                        kept_normal = true;
                        kept.push(pass);
                    }
                    Some("SRPDEFAULTUNLIT") => {
                        remove_tag(tags, RENDER_PIPELINE)?;
                        remove_tag_ci(tags, LIGHT_MODE)?;
                        kept_normal = true;
                        kept.push(pass);
                    }
                    Some("SHADOWCASTER") => {
                        remove_tag(tags, RENDER_PIPELINE)?;
                        set_tag_ci(tags, LIGHT_MODE, SHADOW_CASTER)?;
                        kept_normal = true;
                        kept.push(pass);
                    }
                    Some(
                        "DEPTHONLY" | "DEPTHNORMALS" | "DEPTHNORMALSONLY" | "UNIVERSALGBUFFER"
                        | "UNIVERSAL2D" | "MOTIONVECTORS" | "XRMOTIONVECTORS" | "META"
                        | "SCENESELECTIONPASS" | "PICKING" | "SCENEPICKINGPASS",
                    ) => {
                        stats.dropped_passes += 1;
                    }
                    Some(other) => {
                        return Err(Error::Unsupported(format!(
                            "unsupported LightMode {other} for built-in pipeline"
                        )));
                    }
                }
            }
            if had_normal && !kept_normal {
                return Err(Error::Unsupported(
                    "no built-in-compatible passes in URP shader".into(),
                ));
            }
            *passes = kept;
        }
    }

    // Decide whether `_CameraOpaqueTexture` can be renamed to `_GrabTexture`
    // without colliding with an existing `_GrabTexture` in the shader.
    let grab_collision = shader_uses_any_name(
        shader,
        player_blob.as_ref(),
        legacy_blob.as_ref(),
        &[GRAB_TEXTURE, "_GrabTexture_TexelSize", "_GrabTexture_ST"],
    )?;
    let grab_name = if grab_collision {
        OPAQUE_TEXTURE
    } else {
        GRAB_TEXTURE
    };

    // Synthesize a `GrabPass` for every SubShader that samples `_CameraOpaqueTexture`
    // and does not already have a GrabPass.
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            let passes = array_mut(sub.field_mut("m_Passes")?)?;
            let has_grab = passes
                .iter()
                .any(|pass| pass.get("m_Type").and_then(Value::as_i64) == Some(GRAB_PASS));
            if has_grab {
                continue;
            }
            let mut uses_opaque = false;
            for pass in passes.iter() {
                if pass_uses_opaque_texture(pass, player_blob.as_ref(), legacy_blob.as_ref())? {
                    uses_opaque = true;
                    break;
                }
            }
            if uses_opaque
                && let Some(template) = passes.first()
                && template.get("m_TextureName").is_some()
            {
                let grab = make_grab_pass(template, grab_name)?;
                passes.insert(0, grab);
                stats.added_grab_passes += 1;
            }
        }
    }

    // Rewrite D3D11 bytecode BEFORE renaming metadata so `UnityStereoViewBuffer`
    // and URP-only uniform names are still intact.
    if api == D3D11 {
        if let Some(blob) = player_blob.as_mut() {
            rewrite_d3d11_player(shader, blob, &mut stats)?;
        } else if let Some(blob) = legacy_blob.as_mut() {
            rewrite_d3d11_legacy(shader, blob, &mut stats)?;
        }
    } else if api == GLES3 {
        check_gles3_stereo_view(shader, player_blob.as_ref(), legacy_blob.as_ref())?;
    }

    // Remap `UnityStereoViewBuffer` parameter byte offsets and sizes into
    // `UnityStereoGlobals` layout across both parsed form and blob metadata.
    remap_parsed_stereo_view_buffers(shader, &mut stats)?;
    if let Some(blob) = player_blob.as_mut() {
        for entry in &mut blob.programs.programs {
            match entry {
                ShaderEntry::Program(program) => {
                    remap_blob_stereo_view_buffers(&mut program.buffers, &mut stats)?;
                }
                ShaderEntry::Parameters(params) => {
                    remap_blob_stereo_view_buffers(&mut params.buffers, &mut stats)?;
                }
            }
        }
    } else if let Some(blob) = legacy_blob.as_mut() {
        for program in &mut blob.programs.programs {
            remap_blob_stereo_view_buffers(&mut program.buffers, &mut stats)?;
        }
    }

    // Build deterministic URP -> BiRP rename table.
    let renames = build_renames(grab_name == GRAB_TEXTURE);

    // Apply renames to every kept pass's `m_NameIndices` (with collision-safe
    // merging if a target name like `_ScreenParams` is already present).
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            for pass in array_mut(sub.field_mut("m_Passes")?)? {
                apply_pass_renames(pass, &renames, &mut stats)?;
            }
        }
    }

    // Apply renames (and GLES3 GLSL constant/identifier rewrites) to blobs.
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

fn build_renames(rename_opaque_to_grab: bool) -> BTreeMap<String, String> {
    let mut renames = BTreeMap::new();
    renames.insert("_MainLightPosition".into(), "_WorldSpaceLightPos0".into());
    renames.insert("_MainLightColor".into(), "_LightColor0".into());
    renames.insert("UnityUrpLighting".into(), "UnityLighting".into());
    renames.insert("_ScaledScreenParams".into(), "_ScreenParams".into());
    renames.insert(STEREO_VIEW_BUFFER.into(), STEREO_GLOBALS.into());
    if rename_opaque_to_grab {
        renames.insert(OPAQUE_TEXTURE.into(), GRAB_TEXTURE.into());
        renames.insert(
            format!("{OPAQUE_TEXTURE}_TexelSize"),
            format!("{GRAB_TEXTURE}_TexelSize"),
        );
        renames.insert(format!("{OPAQUE_TEXTURE}_ST"), format!("{GRAB_TEXTURE}_ST"));
    }
    renames
}

/// URP-only uniforms that BiRP leaves zeroed, and their BiRP fallback values on
/// D3D11 (where render targets are Y-flipped).
fn urp_d3d11_constant(name: &str) -> Option<(u32, [f32; 4])> {
    match name {
        "_GlobalMipBias" => Some((2, [0.0, 1.0, 0.0, 0.0])),
        "_RTHandleScale" => Some((4, [1.0, 1.0, 1.0, 1.0])),
        "_ScaleBiasRt" => Some((4, [-1.0, 1.0, 0.0, 0.0])),
        "_ScaleBias" => Some((4, [1.0, 0.0, 0.0, 0.0])),
        _ => None,
    }
}

fn build_d3d11_input(program: &ShaderProgram) -> Result<BuiltInInput> {
    let slot_of = |name: &str| -> Option<i32> {
        program.bindings.iter().find_map(|binding| {
            let is_buffer = matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_));
            (is_buffer && binding.name == name).then_some(binding.register)
        })
    };
    let stereo_view_buffer = slot_of(STEREO_VIEW_BUFFER).map(unsigned).transpose()?;
    let mut constants = Vec::new();
    for buffer in &program.buffers {
        let Some(slot) = slot_of(&buffer.name) else {
            continue;
        };
        let slot = unsigned(slot)?;
        for param in &buffer.parameters {
            let Some((expected_cols, raw_values)) = urp_d3d11_constant(&param.name) else {
                continue;
            };
            if param.is_matrix != 0 || param.array_size > 1 {
                return Err(Error::Unsupported(format!(
                    "unexpected layout for URP uniform {}",
                    param.name
                )));
            }
            let offset = unsigned(param.offset)?;
            if offset % 4 != 0 {
                return Err(Error::Unsupported(format!(
                    "unaligned URP uniform {}",
                    param.name
                )));
            }
            let row = offset / 16;
            let lane = (offset % 16) / 4;
            let cols = unsigned(param.columns)?.min(expected_cols).max(1);
            if lane + cols > 4 {
                return Err(Error::Unsupported(format!(
                    "URP uniform {} crosses constant buffer rows",
                    param.name
                )));
            }
            let mut mask = 0u8;
            let mut values = [0.0f32; 4];
            for i in 0..cols {
                let dst_lane = (lane + i) as usize;
                let src_lane = i as usize;
                mask |= 1 << dst_lane;
                if let (Some(dst), Some(&src)) =
                    (values.get_mut(dst_lane), raw_values.get(src_lane))
                {
                    *dst = src;
                }
            }
            constants.push(ConstantOverride {
                slot,
                row,
                mask,
                values,
            });
        }
    }
    Ok(BuiltInInput {
        stereo_view_buffer,
        constants,
    })
}

fn rewrite_d3d11_player(
    shader: &mut Value,
    blob: &mut PlayerBlob,
    stats: &mut Stats,
) -> Result<()> {
    // First pass: collect `(old_blob_index, BuiltInInput)` for every kept variant
    // and track how many distinct keys touch each blob index.
    let mut keys_per_blob: HashMap<usize, BTreeSet<usize>> = HashMap::new();
    let mut key_ids: HashMap<InputKey, usize> = HashMap::new();
    let mut inputs_by_id: Vec<BuiltInInput> = Vec::new();

    {
        let form = shader.field("m_ParsedForm")?;
        for sub in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
            for pass in sub.field("m_Passes")?.as_array().unwrap_or_default() {
                for stage in STAGES {
                    for variant in stage_variants(pass, stage)? {
                        let old = blob_index(variant.record)?;
                        let resolved = blob.resolve(pass, stage, &variant)?;
                        let input = build_d3d11_input(&resolved)?;
                        let key = InputKey::from_input(&input);
                        let id = match key_ids.get(&key) {
                            Some(&id) => id,
                            None => {
                                let id = inputs_by_id.len();
                                inputs_by_id.push(input);
                                key_ids.insert(key, id);
                                id
                            }
                        };
                        keys_per_blob.entry(old).or_default().insert(id);
                    }
                }
            }
        }
    }

    // Second pass: rewrite each `(old_blob_index, input_id)` once. If a blob
    // index has only one distinct input, update it in place; otherwise clone.
    let mut rewritten_index: HashMap<(usize, usize), usize> = HashMap::new();
    let mut in_place_done: BTreeSet<usize> = BTreeSet::new();

    let form = shader.field_mut("m_ParsedForm")?;
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            // Snapshot immutable pass metadata for `blob.resolve` before mutating records.
            let pass_snapshot = pass.clone();
            for stage in STAGES {
                let variants_info: Vec<(usize, Option<usize>)> =
                    stage_variants(&pass_snapshot, stage)?
                        .into_iter()
                        .map(|v| Ok((blob_index(v.record)?, v.parameter_index)))
                        .collect::<Result<_>>()?;
                if variants_info.is_empty() {
                    continue;
                }
                let mut new_indices = Vec::with_capacity(variants_info.len());
                for (old, param_idx) in variants_info {
                    let variant_record =
                        find_variant_record(&pass_snapshot, stage, old, param_idx)?;
                    let resolved = blob.resolve(
                        &pass_snapshot,
                        stage,
                        &crate::shader_object::StageVariant {
                            record: variant_record,
                            parameter_index: param_idx,
                            group: 0,
                        },
                    )?;
                    let input = build_d3d11_input(&resolved)?;
                    let id = *key_ids
                        .get(&InputKey::from_input(&input))
                        .ok_or_else(|| Error::Malformed("missing shader input key".into()))?;
                    let target = if let Some(&existing) = rewritten_index.get(&(old, id)) {
                        existing
                    } else {
                        let input = inputs_by_id
                            .get(id)
                            .ok_or_else(|| Error::Malformed("missing shader input".into()))?;
                        let program = blob.programs.program(old)?;
                        if input.stereo_view_buffer.is_none() && input.constants.is_empty() {
                            rewritten_index.insert((old, id), old);
                            old
                        } else {
                            let (prefix, container) = split(program)?;
                            let out = to_built_in(container, input)?;
                            stats.remapped_stereo_view |= out.remapped_stereo_view;
                            stats.folded_constants |= out.folded_constants;
                            if !out.changed {
                                rewritten_index.insert((old, id), old);
                                old
                            } else {
                                let mut code = prefix.to_vec();
                                code.extend(out.container);
                                let shared =
                                    keys_per_blob.get(&old).is_some_and(|set| set.len() > 1);
                                let target = if !shared && in_place_done.insert(old) {
                                    if let Some(ShaderEntry::Program(prog)) =
                                        blob.programs.programs.get_mut(old)
                                    {
                                        prog.code = code;
                                    }
                                    old
                                } else {
                                    let mut cloned = program.clone();
                                    cloned.code = code;
                                    let idx = blob.programs.programs.len();
                                    blob.programs.programs.push(ShaderEntry::Program(cloned));
                                    idx
                                };
                                rewritten_index.insert((old, id), target);
                                target
                            }
                        }
                    };
                    new_indices.push(target);
                }

                // Write updated `m_BlobIndex` values back onto records in order.
                let mut iter = new_indices.into_iter();
                if let Some(stage_val) = pass.get_mut(stage) {
                    if let Some(records) = stage_val.get_mut("m_SubPrograms") {
                        for record in array_mut(records)? {
                            if let Some(target) = iter.next() {
                                set_integer(
                                    record.field_mut("m_BlobIndex")?,
                                    i64::try_from(target).map_err(|_| {
                                        Error::Unsupported("too many blob entries".into())
                                    })?,
                                )?;
                            }
                        }
                    }
                    if let Some(groups) = stage_val.get_mut("m_PlayerSubPrograms") {
                        for group in array_mut(groups)? {
                            for record in array_mut(group)? {
                                if let Some(target) = iter.next() {
                                    set_integer(
                                        record.field_mut("m_BlobIndex")?,
                                        i64::try_from(target).map_err(|_| {
                                            Error::Unsupported("too many blob entries".into())
                                        })?,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn find_variant_record<'a>(
    pass: &'a Value,
    stage: &str,
    blob_idx: usize,
    param_idx: Option<usize>,
) -> Result<&'a Value> {
    for variant in stage_variants(pass, stage)? {
        if blob_index(variant.record)? == blob_idx && variant.parameter_index == param_idx {
            return Ok(variant.record);
        }
    }
    Err(Error::Malformed("missing shader variant record".into()))
}

fn rewrite_d3d11_legacy(shader: &Value, blob: &mut Blob, stats: &mut Stats) -> Result<()> {
    let mut visited = BTreeSet::new();
    let form = shader.field("m_ParsedForm")?;
    for sub in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
        for pass in sub.field("m_Passes")?.as_array().unwrap_or_default() {
            for stage in STAGES {
                for variant in stage_variants(pass, stage)? {
                    let idx = blob_index(variant.record)?;
                    if !visited.insert(idx) {
                        continue;
                    }
                    let Some(program) = blob.programs.programs.get_mut(idx) else {
                        return Err(Error::Malformed(format!("no shader program {idx}")));
                    };
                    let input = build_d3d11_input(program)?;
                    if input.stereo_view_buffer.is_none() && input.constants.is_empty() {
                        continue;
                    }
                    let (prefix, container) = split(program)?;
                    let out = to_built_in(container, &input)?;
                    stats.remapped_stereo_view |= out.remapped_stereo_view;
                    stats.folded_constants |= out.folded_constants;
                    if out.changed {
                        let mut code = prefix.to_vec();
                        code.extend(out.container);
                        program.code = code;
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_gles3_stereo_view(
    shader: &Value,
    player: Option<&PlayerBlob>,
    legacy: Option<&Blob>,
) -> Result<()> {
    if shader_uses_any_name(shader, player, legacy, &[STEREO_VIEW_BUFFER])? {
        return Err(Error::Unsupported(
            "UnityStereoViewBuffer in GLES3 URP shader".into(),
        ));
    }
    Ok(())
}

fn remap_stereo_view_offset(offset: i32) -> Result<i32> {
    if offset < 0 || offset % 16 != 0 {
        return Err(Error::Unsupported(format!(
            "unaligned offset {offset} in UnityStereoViewBuffer"
        )));
    }
    let row = stereo_view_row(unsigned(offset)? / 16)?;
    i32::try_from(row * 16).map_err(|_| Error::Unsupported("stereo buffer offset overflow".into()))
}

fn remap_parsed_stereo_view_buffers(shader: &mut Value, stats: &mut Stats) -> Result<()> {
    let form = shader.field_mut("m_ParsedForm")?;
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            if pass.get("m_NameIndices").is_none() {
                continue;
            }
            let names = Names::new(pass)?;
            let Some(view_buf_idx) = pass
                .field("m_NameIndices")?
                .get(STEREO_VIEW_BUFFER)
                .and_then(Value::as_i64)
            else {
                continue;
            };
            for stage in STAGES {
                let Some(stage_val) = pass.get_mut(stage) else {
                    continue;
                };
                if let Some(common) = stage_val.get_mut("m_CommonParameters")
                    && let Some(cbufs) = common.get_mut("m_ConstantBuffers")
                {
                    remap_parsed_cbuf_list(cbufs, view_buf_idx, &names, stats)?;
                }
                if let Some(records) = stage_val.get_mut("m_SubPrograms") {
                    for record in array_mut(records)? {
                        if let Some(cbufs) = record.get_mut("m_ConstantBuffers") {
                            remap_parsed_cbuf_list(cbufs, view_buf_idx, &names, stats)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn remap_parsed_cbuf_list(
    cbufs: &mut Value,
    view_buf_idx: i64,
    _names: &Names,
    stats: &mut Stats,
) -> Result<()> {
    for cbuf in array_mut(cbufs)? {
        if cbuf.get("m_NameIndex").and_then(Value::as_i64) != Some(view_buf_idx) {
            continue;
        }
        stats.remapped_stereo_view = true;
        set_integer(cbuf.field_mut("m_Size")?, i64::from(STEREO_GLOBALS_SIZE))?;
        for field in ["m_MatrixParams", "m_VectorParams"] {
            let Some(list) = cbuf.get_mut(field) else {
                continue;
            };
            for param in array_mut(list)? {
                let old = i32::try_from(integer(param, "m_Index")?)
                    .map_err(|_| Error::Malformed("shader parameter offset".into()))?;
                let mapped = remap_stereo_view_offset(old)?;
                set_integer(param.field_mut("m_Index")?, i64::from(mapped))?;
            }
        }
    }
    Ok(())
}

fn remap_blob_stereo_view_buffers(
    buffers: &mut [ConstantBufferInfo],
    stats: &mut Stats,
) -> Result<()> {
    for buffer in buffers {
        if buffer.name != STEREO_VIEW_BUFFER {
            continue;
        }
        stats.remapped_stereo_view = true;
        buffer.size = STEREO_GLOBALS_SIZE;
        for param in &mut buffer.parameters {
            param.offset = remap_stereo_view_offset(param.offset)?;
        }
    }
    Ok(())
}

fn shader_uses_any_name(
    shader: &Value,
    player: Option<&PlayerBlob>,
    legacy: Option<&Blob>,
    targets: &[&str],
) -> Result<bool> {
    let form = shader.field("m_ParsedForm")?;
    for sub in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
        for pass in sub.field("m_Passes")?.as_array().unwrap_or_default() {
            if let Some(names) = pass.get("m_NameIndices").and_then(Value::as_map)
                && names
                    .iter()
                    .any(|(k, _)| k.as_str().is_some_and(|s| targets.contains(&s)))
            {
                return Ok(true);
            }
        }
    }
    if let Some(blob) = player {
        for entry in &blob.programs.programs {
            match entry {
                ShaderEntry::Program(p) if program_uses_any_name(p, targets) => return Ok(true),
                ShaderEntry::Parameters(p)
                    if buffers_use_any_name(&p.buffers, targets)
                        || bindings_use_any_name(&p.bindings, targets) =>
                {
                    return Ok(true);
                }
                _ => {}
            }
        }
    }
    if let Some(blob) = legacy {
        for p in &blob.programs.programs {
            if program_uses_any_name(p, targets) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn pass_uses_opaque_texture(
    pass: &Value,
    player: Option<&PlayerBlob>,
    legacy: Option<&Blob>,
) -> Result<bool> {
    const OPAQUE: [&str; 3] = [
        OPAQUE_TEXTURE,
        "_CameraOpaqueTexture_TexelSize",
        "_CameraOpaqueTexture_ST",
    ];
    if let Some(names) = pass.get("m_NameIndices").and_then(Value::as_map)
        && names
            .iter()
            .any(|(k, _)| k.as_str().is_some_and(|s| OPAQUE.contains(&s)))
    {
        return Ok(true);
    }
    for stage in STAGES {
        for variant in stage_variants(pass, stage)? {
            if let Some(blob) = player {
                let idx = blob_index(variant.record)?;
                if let Ok(prog) = blob.programs.program(idx)
                    && program_uses_any_name(prog, &OPAQUE)
                {
                    return Ok(true);
                }
                if let Some(pidx) = variant.parameter_index
                    && let Ok(params) = blob.programs.parameters(pidx)
                    && (buffers_use_any_name(&params.buffers, &OPAQUE)
                        || bindings_use_any_name(&params.bindings, &OPAQUE))
                {
                    return Ok(true);
                }
            }
            if let Some(blob) = legacy {
                let idx = blob_index(variant.record)?;
                if let Some(prog) = blob.programs.programs.get(idx)
                    && program_uses_any_name(prog, &OPAQUE)
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn program_uses_any_name(p: &ShaderProgram, targets: &[&str]) -> bool {
    buffers_use_any_name(&p.buffers, targets) || bindings_use_any_name(&p.bindings, targets)
}

fn buffers_use_any_name(buffers: &[ConstantBufferInfo], targets: &[&str]) -> bool {
    buffers.iter().any(|b| {
        targets.contains(&b.name.as_str())
            || b.parameters
                .iter()
                .any(|p| targets.contains(&p.name.as_str()))
            || b.structs
                .iter()
                .any(|s| s.members.iter().any(|p| targets.contains(&p.name.as_str())))
    })
}

fn bindings_use_any_name(bindings: &[ShaderBinding], targets: &[&str]) -> bool {
    bindings.iter().any(|b| targets.contains(&b.name.as_str()))
}

/// Builds a `GrabPass` matching the shader's exact Unity `SerializedPass` type
/// tree by cloning a normal pass and clearing all program/state metadata.
fn make_grab_pass(template: &Value, texture_name: &str) -> Result<Value> {
    let mut grab = template.clone();
    set_integer(grab.field_mut("m_Type")?, GRAB_PASS)?;
    *grab.field_mut("m_TextureName")? = Value::String(texture_name.as_bytes().to_vec());
    if let Some(use_name) = grab.get_mut("m_UseName") {
        *use_name = Value::String(Vec::new());
    }
    if let Some(names) = grab.get_mut("m_NameIndices") {
        *names = Value::Map(Vec::new());
    }
    if let Some(state) = grab.get_mut("m_State") {
        if let Some(name) = state.get_mut("m_Name") {
            *name = Value::String(Vec::new());
        }
        if let Some(tags) = state.get_mut("m_Tags")
            && let Some(map) = tags.get_mut("tags")
        {
            *map = Value::Map(Vec::new());
        }
    }
    if let Some(mask) = grab.get_mut("m_ProgramMask") {
        set_integer(mask, 0)?;
    }
    for flag in [
        "m_HasInstancingVariant",
        "m_HasProceduralInstancingVariant",
        "m_HasDeformableBufferVariant",
    ] {
        if let Some(slot) = grab.get_mut(flag) {
            *slot = Value::Bool(false);
        }
    }
    if let Some(platforms) = grab.get_mut("m_Platforms") {
        *platforms = Value::Bytes(Vec::new());
    }
    for array_field in [
        "m_LocalKeywordMask",
        "m_GlobalKeywordMask",
        "m_SerializedKeywordStateMask",
        "m_EditorDataHash",
    ] {
        if let Some(slot) = grab.get_mut(array_field)
            && matches!(slot, Value::Array(_))
        {
            *slot = Value::Array(Vec::new());
        }
    }
    for stage in STAGES.into_iter().chain(["progRayTracing"]) {
        let Some(prog) = grab.get_mut(stage) else {
            continue;
        };
        for field in [
            "m_SubPrograms",
            "m_PlayerSubPrograms",
            "m_ParameterBlobIndices",
        ] {
            if let Some(slot) = prog.get_mut(field) {
                *slot = Value::Array(Vec::new());
            }
        }
        if let Some(common) = prog.get_mut("m_CommonParameters")
            && let Value::Struct(fields) = common
        {
            for (_, val) in fields.iter_mut() {
                if matches!(val, Value::Array(_)) {
                    *val = Value::Array(Vec::new());
                }
            }
        }
    }
    Ok(grab)
}

fn apply_pass_renames(
    pass: &mut Value,
    renames: &BTreeMap<String, String>,
    stats: &mut Stats,
) -> Result<()> {
    if pass.get("m_NameIndices").is_none() {
        return Ok(());
    }
    let existing: Vec<(String, i32)> = pass
        .field("m_NameIndices")?
        .as_map()
        .unwrap_or_default()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str()?.to_owned(), i32::try_from(v.as_i64()?).ok()?)))
        .collect();

    let mut map: BTreeMap<String, i32> = existing.iter().cloned().collect();
    let mut merged_indices: Vec<(i32, i32)> = Vec::new();
    let mut changed = false;

    for (old, old_idx) in existing {
        watch_urp_uniform(&old, stats);
        if let Some(new) = renames.get(&old) {
            record_rename_stat(&old, stats);
            map.remove(&old);
            if let Some(&new_idx) = map.get(new) {
                merged_indices.push((old_idx, new_idx));
            } else {
                map.insert(new.clone(), old_idx);
            }
            changed = true;
        }
    }

    if changed {
        *pass.field_mut("m_NameIndices")? = Value::Map(
            map.into_iter()
                .map(|(k, v)| (Value::String(k.into_bytes()), Value::I32(v)))
                .collect(),
        );
        if !merged_indices.is_empty() {
            replace_name_indices_in_pass(pass, &merged_indices)?;
        }
    }
    Ok(())
}

/// Replaces `m_NameIndex` values inside `m_CommonParameters` and legacy
/// `m_SubPrograms` when a rename merges into an already-existing name.
fn replace_name_indices_in_pass(pass: &mut Value, merged: &[(i32, i32)]) -> Result<()> {
    for stage in STAGES.into_iter().chain(["progRayTracing"]) {
        let Some(prog) = pass.get_mut(stage) else {
            continue;
        };
        if let Some(common) = prog.get_mut("m_CommonParameters") {
            replace_name_indices_value(common, merged)?;
        }
        if let Some(records) = prog.get_mut("m_SubPrograms") {
            for record in array_mut(records)? {
                replace_name_indices_value(record, merged)?;
            }
        }
    }
    Ok(())
}

fn replace_name_indices_value(value: &mut Value, merged: &[(i32, i32)]) -> Result<()> {
    match value {
        Value::Struct(fields) => {
            for (name, field) in fields.iter_mut() {
                if name.as_ref() == "m_NameIndex"
                    && let Some(raw) = field.as_i64()
                    && let Ok(idx) = i32::try_from(raw)
                    && let Some(&(_, new_idx)) = merged.iter().find(|&&(old, _)| old == idx)
                {
                    set_integer(field, i64::from(new_idx))?;
                } else {
                    replace_name_indices_value(field, merged)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                replace_name_indices_value(item, merged)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn rename_program(
    program: &mut ShaderProgram,
    api: u64,
    renames: &BTreeMap<String, String>,
    stats: &mut Stats,
) {
    rename_buffers(&mut program.buffers, renames, stats);
    rename_bindings(&mut program.bindings, renames, stats);
    if api == GLES3
        && !program.code.is_empty()
        && let Ok(source) = std::str::from_utf8(&program.code)
    {
        let (folded, did_fold) = rewrite_gles3_urp_constants(source);
        stats.folded_constants |= did_fold;
        let rewritten = rewrite_glsl_identifiers(&folded, renames);
        if rewritten != source {
            program.code = rewritten.into_bytes();
        }
    }
}

/// Replaces loose GLSL ES uniform declarations of URP-only uniforms with
/// `const` fallbacks so they do not read as zero in BiRP.
fn rewrite_gles3_urp_constants(source: &str) -> (String, bool) {
    let mut changed = false;
    let mut out = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(replacement) = gles3_constant_line(trimmed) {
            out.push_str(replacement);
            if line.ends_with('\n') {
                out.push('\n');
            }
            changed = true;
        } else {
            out.push_str(line);
        }
    }
    (out, changed)
}

fn gles3_constant_line(trimmed: &str) -> Option<&'static str> {
    let rest = trimmed.strip_prefix("uniform")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let tokens: Vec<&str> = rest.trim_end_matches(';').split_whitespace().collect();
    if !trimmed.ends_with(';') {
        return None;
    }
    let name = *tokens.last()?;
    let ty = *tokens.get(tokens.len().checked_sub(2)?)?;
    match (ty, name) {
        ("vec2", "_GlobalMipBias") => Some("const vec2 _GlobalMipBias = vec2(0.0, 1.0);"),
        ("vec4", "_RTHandleScale") => Some("const vec4 _RTHandleScale = vec4(1.0, 1.0, 1.0, 1.0);"),
        ("vec4", "_ScaleBiasRt") => Some("const vec4 _ScaleBiasRt = vec4(1.0, 0.0, 0.0, 0.0);"),
        ("vec4", "_ScaleBias") => Some("const vec4 _ScaleBias = vec4(1.0, 0.0, 0.0, 0.0);"),
        _ => None,
    }
}

fn rename_buffers(
    buffers: &mut [ConstantBufferInfo],
    renames: &BTreeMap<String, String>,
    stats: &mut Stats,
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
    stats: &mut Stats,
) {
    for param in params {
        watch_urp_uniform(&param.name, stats);
        if let Some(new) = renames.get(&param.name) {
            record_rename_stat(&param.name, stats);
            param.name = new.clone();
        }
    }
}

fn rename_structs(
    structs: &mut [StructParameter],
    renames: &BTreeMap<String, String>,
    stats: &mut Stats,
) {
    for item in structs {
        rename_params(&mut item.members, renames, stats);
    }
}

fn rename_bindings(
    bindings: &mut [ShaderBinding],
    renames: &BTreeMap<String, String>,
    stats: &mut Stats,
) {
    for binding in bindings {
        watch_urp_uniform(&binding.name, stats);
        if let Some(new) = renames.get(&binding.name) {
            record_rename_stat(&binding.name, stats);
            binding.name = new.clone();
        }
    }
}

fn watch_urp_uniform(name: &str, stats: &mut Stats) {
    match name {
        "_AdditionalLightsCount"
        | "_AdditionalLightsPosition"
        | "_AdditionalLightsColor"
        | "_AdditionalLightsAttenuation"
        | "_AdditionalLightsSpotDir" => {
            stats.has_urp_additional_lights = true;
        }
        "_MainLightShadowmapTexture"
        | "_MainLightWorldToShadow"
        | "_MainLightShadowParams"
        | "_AdditionalLightsShadowmapTexture"
        | "_LightDirection"
        | "_ShadowBias" => {
            stats.has_urp_shadows = true;
        }
        "_DBufferTexture0"
        | "_DBufferTexture1"
        | "_DBufferTexture2"
        | "_ScreenSpaceOcclusionTexture" => {
            stats.has_urp_features = true;
        }
        _ => {}
    }
}

fn record_rename_stat(old: &str, stats: &mut Stats) {
    match old {
        "_MainLightPosition" | "_MainLightColor" | "UnityUrpLighting" => {
            stats.remapped_lighting = true;
        }
        "_ScaledScreenParams" => {
            stats.remapped_screen_params = true;
        }
        STEREO_VIEW_BUFFER => {
            stats.remapped_stereo_view = true;
        }
        _ => {
            stats.remapped_opaque = true;
        }
    }
}

fn format_note(stats: &Stats) -> String {
    let mut parts = vec!["converted from URP to built-in pipeline".to_owned()];
    if stats.dropped_passes > 0 {
        parts.push(format!(
            "dropped {} URP-only pass(es)",
            stats.dropped_passes
        ));
    }
    if stats.added_grab_passes > 0 || stats.remapped_opaque {
        parts.push("mapped _CameraOpaqueTexture to GrabPass/_GrabTexture".into());
    }
    if stats.remapped_stereo_view {
        parts.push("remapped UnityStereoViewBuffer to UnityStereoGlobals".into());
    }
    if stats.remapped_lighting {
        parts.push("mapped URP main light to BiRP _WorldSpaceLightPos0/_LightColor0".into());
    }
    if stats.remapped_screen_params {
        parts.push("mapped _ScaledScreenParams to _ScreenParams".into());
    }
    if stats.folded_constants {
        parts.push("replaced URP-only screen/mip uniforms with built-in defaults".into());
    }
    if stats.has_urp_additional_lights {
        parts.push("URP additional lights are not populated in the built-in pipeline".into());
    }
    if stats.has_urp_shadows {
        parts.push("URP shadow uniforms are not populated in the built-in pipeline".into());
    }
    if stats.has_urp_features {
        parts.push("URP decals/SSAO textures are not populated in the built-in pipeline".into());
    }
    parts.join("; ")
}

fn remove_tag(tag_map: &mut Value, key: &str) -> Result<()> {
    let entries = match tag_map.field_mut("tags")? {
        Value::Map(entries) => entries,
        _ => return Err(Error::Malformed("expected tag map".into())),
    };
    entries.retain(|(k, _)| k.as_str() != Some(key));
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

#[cfg(test)]
mod tests {
    use super::*;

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

    fn make_pass(kind: i32, tags: &[(&str, &str)], names: &[(&str, i32)]) -> Value {
        fields(vec![
            ("m_Type", Value::I32(kind)),
            ("m_TextureName", Value::String(Vec::new())),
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
    fn converts_urp_tags_passes_grab_and_uniforms_and_is_idempotent() {
        let mut shader = fields(vec![
            ("platforms", Value::Array(Vec::new())),
            (
                "m_ParsedForm",
                fields(vec![
                    ("m_Name", Value::String("Demo/URP".into())),
                    (
                        "m_SubShaders",
                        Value::Array(vec![fields(vec![
                            (
                                "m_Tags",
                                tag_map(&[
                                    ("QUEUE", "Transparent"),
                                    ("RenderPipeline", "UniversalPipeline"),
                                ]),
                            ),
                            (
                                "m_Passes",
                                Value::Array(vec![
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "UniversalForward"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[
                                            ("_CameraOpaqueTexture", 0),
                                            ("_MainLightPosition", 1),
                                            ("_MainLightColor", 2),
                                            ("UnityUrpLighting", 3),
                                            ("_ScaledScreenParams", 4),
                                            ("UnityStereoViewBuffer", 5),
                                        ],
                                    ),
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "SRPDefaultUnlit"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[],
                                    ),
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "DepthOnly"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[],
                                    ),
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "DepthNormalsOnly"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[],
                                    ),
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "MotionVectors"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[],
                                    ),
                                    make_pass(
                                        0,
                                        &[
                                            ("LIGHTMODE", "ShadowCaster"),
                                            ("RenderPipeline", "UniversalPipeline"),
                                        ],
                                        &[],
                                    ),
                                ]),
                            ),
                        ])]),
                    ),
                ]),
            ),
        ]);

        let outcome = convert_shader(&mut shader, D3D11, &Limits::default()).unwrap();
        assert!(matches!(outcome, ShaderOutcome::Converted(_)));

        // Second run is a no-op (idempotent).
        let second = convert_shader(&mut shader, D3D11, &Limits::default()).unwrap();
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
            None
        );

        let passes = sub.field("m_Passes").unwrap().as_array().unwrap();
        // GrabPass inserted + ForwardBase + untagged (ex-SRPDefaultUnlit) + ShadowCaster = 4.
        assert_eq!(passes.len(), 4);
        assert_eq!(integer(&passes[0], "m_Type").unwrap(), GRAB_PASS);
        assert_eq!(
            passes[0].field("m_TextureName").unwrap().as_str(),
            Some(GRAB_TEXTURE)
        );
        assert_eq!(
            tag_value(
                passes[1].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some(FORWARD_BASE)
        );
        assert_eq!(
            tag_value(
                passes[1].field("m_State").unwrap().field("m_Tags").unwrap(),
                RENDER_PIPELINE
            ),
            None
        );
        assert_eq!(
            tag_value(
                passes[2].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            None
        );
        assert_eq!(
            tag_value(
                passes[3].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some(SHADOW_CASTER)
        );

        let names: BTreeMap<_, _> = passes[1]
            .field("m_NameIndices")
            .unwrap()
            .as_map()
            .unwrap()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str()?, v.as_i64()?)))
            .collect();
        assert_eq!(names.get("_GrabTexture"), Some(&0));
        assert_eq!(names.get("_WorldSpaceLightPos0"), Some(&1));
        assert_eq!(names.get("_LightColor0"), Some(&2));
        assert_eq!(names.get("UnityLighting"), Some(&3));
        assert_eq!(names.get("_ScreenParams"), Some(&4));
        assert_eq!(names.get("UnityStereoGlobals"), Some(&5));
    }

    #[test]
    fn rewrites_gles3_urp_constants() {
        let src = "uniform \tvec4 _ScaledScreenParams;\nuniform \tvec2 _GlobalMipBias;\nuniform mediump vec4 _RTHandleScale;\nuniform vec4 _ScaleBiasRt;\n";
        let (out, changed) = rewrite_gles3_urp_constants(src);
        assert!(changed);
        assert!(out.contains("uniform \tvec4 _ScaledScreenParams;"));
        assert!(out.contains("const vec2 _GlobalMipBias = vec2(0.0, 1.0);"));
        assert!(out.contains("const vec4 _RTHandleScale = vec4(1.0, 1.0, 1.0, 1.0);"));
        assert!(out.contains("const vec4 _ScaleBiasRt = vec4(1.0, 0.0, 0.0, 0.0);"));
    }

    #[test]
    fn merges_colliding_scaled_screen_params_into_screen_params() {
        let mut pass = fields(vec![
            ("m_Type", Value::I32(0)),
            (
                "m_NameIndices",
                Value::Map(vec![
                    (Value::String("_ScaledScreenParams".into()), Value::I32(10)),
                    (Value::String("_ScreenParams".into()), Value::I32(11)),
                ]),
            ),
            (
                "progFragment",
                fields(vec![(
                    "m_CommonParameters",
                    fields(vec![(
                        "m_ConstantBuffers",
                        Value::Array(vec![fields(vec![(
                            "m_VectorParams",
                            Value::Array(vec![fields(vec![("m_NameIndex", Value::I32(10))])]),
                        )])]),
                    )]),
                )]),
            ),
        ]);
        let renames = build_renames(true);
        let mut stats = Stats::default();
        apply_pass_renames(&mut pass, &renames, &mut stats).unwrap();
        let names = pass.field("m_NameIndices").unwrap().as_map().unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].0.as_str(), Some("_ScreenParams"));
        assert_eq!(names[0].1.as_i64(), Some(11));
        let idx = pass
            .field("progFragment")
            .unwrap()
            .field("m_CommonParameters")
            .unwrap()
            .field("m_ConstantBuffers")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .field("m_VectorParams")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .field("m_NameIndex")
            .unwrap()
            .as_i64();
        assert_eq!(idx, Some(11));
    }
}
