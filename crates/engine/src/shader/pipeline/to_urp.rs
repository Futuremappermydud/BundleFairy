//! Rewrites Built-in Render Pipeline (BiRP) shaders for Unity's Universal Render
//! Pipeline (URP), on both D3D11 (PC) and GLES3 (Quest).
//!
//! Runs *after* stereo/multiview conversion so that `GrabPass` screen textures
//! have already been promoted to texture arrays before the `GrabPass` is dropped
//! and renamed to `_CameraOpaqueTexture`.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::RangeInclusive,
};

use bundle_fairy_core::{Error, Limits, ReportEntry, Result};
use bundle_fairy_shader::urp::negate_constants;
use bundle_fairy_unity::{SerializedFile, ShaderProgram, Value};

use super::{
    GRAB_TEXTURE, LIGHT_MODE, NamedPasses, OPAQUE_TEXTURE, RENDER_PIPELINE, SHADOW_CASTER,
    ShaderOutcome, UNIVERSAL_PIPELINE, USE_PASS, Used,
    bytecode::{edit_legacy, edit_player, texel_heights},
    compact_player_blob, convert_each, only, remove_tag_ci,
    rename::Renames,
    set_tag, set_tag_ci, tag_value, tag_value_ci,
    to_built_in::shader_uses_any_name,
    used_entries,
};
use crate::{
    shader::object::{
        Blob, D3D11, GLES3, GLES3_PROGRAMS, GRAB_PASS, PlayerBlob, SHADER_CLASS, array_mut,
        integer, keep_programs, set_platform,
    },
    shaderlab::constant,
};

/// The light modes of the passes that URP draws on objects, in the order it draws
/// them. It gives a pass without one the first place too, and that is the only
/// kind it draws in a skybox. It draws one pass for each.
const FORWARD: [&str; 3] = [
    "SRPDefaultUnlit",
    "UniversalForward",
    "UniversalForwardOnly",
];
const QUEUE: &str = "QUEUE";
/// The render queues that URP draws. BiRP draws them all.
const QUEUES: RangeInclusive<i64> = 0..=5000;

/// Rewrites every BiRP `Shader` object in `file` for URP.
/// Returns `true` if at least one shader changed.
pub fn convert_shaders(
    file: &mut SerializedFile,
    api: u64,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
) -> Result<bool> {
    convert_each(file, api, limits, report, convert_shader)
}

/// Verifies every shader in `file` is already URP and `convert_shaders` is a no-op.
pub fn check_shaders(file: &SerializedFile, api: u64, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id != SHADER_CLASS {
            continue;
        }
        let mut shader = file.read_object(object, limits)?;
        if !matches!(
            convert_shader(&mut shader, api, limits, &NamedPasses::default())?,
            ShaderOutcome::Unchanged
        ) {
            return Err(Error::Malformed("URP shader did not verify".into()));
        }
    }
    Ok(())
}

#[derive(Default)]
struct ShaderStats {
    grab_passes: usize,
    dropped_passes: usize,
    built_in_shadows: usize,
    drawn_by_number: bool,
    moved_queue: bool,
}

/// What URP should do with a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Grab,
    Drop,
    /// Stays as it is, because its light mode is another shader's.
    Use,
    ShadowCaster,
    /// Has no light mode, as in a skybox.
    Untagged,
    /// A place in [`FORWARD`].
    Forward(usize),
}

/// Chooses what to do with each pass of a subshader.
fn roles(sub: &Value, named: &NamedPasses, stats: &mut ShaderStats) -> Result<Vec<Role>> {
    const WRONG_ORDER: &str = "the order of a UsePass and the passes around it";
    struct Drawn {
        index: usize,
        /// Set if another shader decides the place.
        fixed: Option<usize>,
        /// The first place that suits it.
        wanted: usize,
    }
    let passes = sub.field("m_Passes")?.as_array().unwrap_or_default();
    let (mut roles, mut drawn) = (Vec::with_capacity(passes.len()), Vec::new());
    let mut by_number = true;
    let (mut has_pixel_lights, mut with_vertex_lights) = (false, Vec::new());
    for (index, pass) in passes.iter().enumerate() {
        let kind = integer(pass, "m_Type")?;
        if kind == USE_PASS {
            by_number = false;
            let mode = match named.find(pass)? {
                Used::Dropped => {
                    roles.push(Role::Drop);
                    continue;
                }
                Used::BuiltInShadow => {
                    stats.built_in_shadows += 1;
                    Some(SHADOW_CASTER.to_owned())
                }
                Used::Kept(mode) => mode,
            };
            roles.push(Role::Use);
            let fixed = match mode.as_deref() {
                Some(SHADOW_CASTER) => continue,
                Some(mode) => FORWARD.iter().position(|known| *known == mode),
                None => Some(0),
            };
            let fixed =
                fixed.ok_or_else(|| Error::Unsupported("the light mode of a UsePass".into()))?;
            // Only a pass that had a light mode is likely to have one now.
            has_pixel_lights |= mode.is_some();
            drawn.push(Drawn {
                index,
                fixed: Some(fixed),
                wanted: fixed,
            });
            continue;
        }
        if kind == GRAB_PASS {
            roles.push(Role::Grab);
            continue;
        }
        if kind != 0 {
            return Err(Error::Unsupported(format!("unknown pass type {kind}")));
        }
        let state = pass.field("m_State")?;
        let light_mode = tag_value_ci(state.field("m_Tags")?, LIGHT_MODE);
        let light_mode = light_mode.map(str::to_ascii_uppercase);
        by_number &= light_mode.is_none() && covers_the_screen(state);
        has_pixel_lights |= matches!(light_mode.as_deref(), Some("FORWARDBASE" | "FORWARDADD"));
        if is_lit_by_vertex(light_mode.as_deref(), state) {
            with_vertex_lights.push(index);
        }
        let role = match light_mode.as_deref() {
            None | Some("ALWAYS" | "VERTEX") => Role::Forward(0),
            // Converting back makes the later places FORWARDBASE again.
            Some("FORWARDBASE") => Role::Forward(1),
            Some("SHADOWCASTER") => Role::ShadowCaster,
            Some(
                "FORWARDADD" | "DEFERRED" | "META" | "PREPASSBASE" | "PREPASSFINAL"
                // For objects with a lightmap.
                | "VERTEXLM" | "VERTEXLMRGBM"
                // For the editor's scene view.
                | "SCENESELECTIONPASS" | "PICKING"
                // URP draws this one, but the built-in pipeline never does.
                | "DEPTHONLY"
                // No pipeline draws this one.
                | "NEVER",
            ) => Role::Drop,
            Some(other) => {
                return Err(Error::Unsupported(format!(
                    "unsupported LightMode {other} for URP"
                )));
            }
        };
        if let Role::Forward(wanted) = role {
            drawn.push(Drawn {
                index,
                fixed: None,
                wanted,
            });
        }
        roles.push(role);
    }

    // BiRP draws the ones with vertex lights only if there are none of the others.
    if has_pixel_lights {
        for index in &with_vertex_lights {
            if let Some(role) = roles.get_mut(*index) {
                *role = Role::Drop;
            }
        }
        drawn.retain(|pass| !with_vertex_lights.contains(&pass.index));
    }

    let preview = tag_value_ci(sub.field("m_Tags")?, "PreviewType");
    let is_skybox = preview.is_some_and(|kind| kind.eq_ignore_ascii_case("Skybox"));
    by_number &= drawn.len() > FORWARD.len();
    if is_skybox || by_number {
        for pass in drawn.iter().filter(|pass| pass.fixed.is_none()) {
            if let Some(role) = roles.get_mut(pass.index) {
                *role = Role::Untagged;
            }
        }
        stats.drawn_by_number |= by_number && !is_skybox;
        return Ok(roles);
    }

    let count = drawn.len();
    let too_many = || {
        Error::Unsupported(if count > FORWARD.len() {
            "more than three forward passes in a subshader".into()
        } else {
            WRONG_ORDER.into()
        })
    };
    // The last place that leaves room for the passes after it.
    let mut last = Vec::with_capacity(drawn.len());
    let mut end = FORWARD.len();
    for pass in drawn.iter().rev() {
        end = end.checked_sub(1).ok_or_else(too_many)?;
        end = pass.fixed.unwrap_or(end).min(end);
        last.push(end);
    }
    let mut next = 0;
    for (pass, last) in drawn.iter().zip(last.into_iter().rev()) {
        let place = pass.wanted.max(next).min(last);
        if place < next || pass.fixed.is_some_and(|fixed| fixed != place) {
            return Err(Error::Unsupported(WRONG_ORDER.into()));
        }
        next = place + 1;
        if pass.fixed.is_none()
            && let Some(role) = roles.get_mut(pass.index)
        {
            *role = Role::Forward(place);
        }
    }
    Ok(roles)
}

/// Whether BiRP takes a pass for one with vertex lights. It does so by the light
/// mode, or if there is none, by `Lighting On`, even if the pass has programs.
fn is_lit_by_vertex(light_mode: Option<&str>, state: &Value) -> bool {
    match light_mode {
        Some(mode) => mode == "VERTEX",
        None => matches!(state.get("lighting"), Some(Value::Bool(true))),
    }
}

/// Moves a render queue that URP does not draw to the nearest one that it does.
/// Returns whether it had to.
fn move_queue(tags: &mut Value) -> Result<bool> {
    let queue = tag_value_ci(tags, QUEUE).and_then(queue_number);
    let nearest = match queue {
        Some(queue) if queue > *QUEUES.end() => "Overlay+1000",
        Some(queue) if queue < *QUEUES.start() => "Background-1000",
        _ => return Ok(false),
    };
    set_tag_ci(tags, QUEUE, nearest)?;
    Ok(true)
}

/// The number of a queue such as `Transparent+10`.
fn queue_number(tag: &str) -> Option<i64> {
    let at = tag.find(['+', '-']).unwrap_or(tag.len());
    let (name, offset) = tag.split_at_checked(at)?;
    let base = match name.trim().to_ascii_lowercase().as_str() {
        "background" => 1000,
        "geometry" => 2000,
        "alphatest" => 2450,
        "transparent" => 3000,
        "overlay" => 4000,
        _ => return None,
    };
    let offset = match offset {
        "" => 0,
        offset => offset.parse::<i32>().ok()?,
    };
    Some(base + i64::from(offset))
}

/// Whether a pass ignores depth and draws both sides, as those do that scripts
/// draw over a whole image by their number.
fn covers_the_screen(state: &Value) -> bool {
    const ALWAYS: f32 = 8.0;
    [("culling", 0.0), ("zTest", ALWAYS), ("zWrite", 0.0)]
        .into_iter()
        .all(|(field, wanted)| {
            state
                .get(field)
                .is_some_and(|value| constant(value, wanted))
        })
}

fn convert_shader(
    shader: &mut Value,
    api: u64,
    limits: &Limits,
    named: &NamedPasses,
) -> Result<ShaderOutcome> {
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
            let tags = sub.field_mut("m_Tags")?;
            set_tag(tags, RENDER_PIPELINE, UNIVERSAL_PIPELINE)?;
            stats.moved_queue |= move_queue(tags)?;
            let roles = roles(sub, named, &mut stats)?;
            let passes = array_mut(sub.field_mut("m_Passes")?)?;
            let mut kept = Vec::with_capacity(passes.len());
            for (mut pass, role) in passes.drain(..).zip(roles) {
                if several {
                    keep_programs(&mut pass, GLES3_PROGRAMS)?;
                    set_platform(&mut pass, GLES3 as u8);
                }
                match role {
                    Role::Grab => {
                        let name = pass.get("m_TextureName").and_then(Value::as_str);
                        let name = name.filter(|name| !name.is_empty());
                        grabbed_textures.insert(name.unwrap_or(GRAB_TEXTURE).to_owned());
                        stats.grab_passes += 1;
                        continue;
                    }
                    Role::Drop => {
                        stats.dropped_passes += 1;
                        continue;
                    }
                    Role::Use => {}
                    Role::ShadowCaster | Role::Untagged | Role::Forward(_) => {
                        let state = pass.field_mut("m_State")?;
                        let tags = state.field_mut("m_Tags")?;
                        let mode = match role {
                            Role::ShadowCaster => Some(SHADOW_CASTER),
                            Role::Forward(place) if place > 0 => FORWARD.get(place).copied(),
                            _ => None,
                        };
                        match mode {
                            Some(mode) => set_tag_ci(tags, LIGHT_MODE, mode)?,
                            None => remove_tag_ci(tags, LIGHT_MODE)?,
                        }
                        set_tag(tags, RENDER_PIPELINE, UNIVERSAL_PIPELINE)?;
                        move_queue(tags)?;
                        // It would stand for a light mode that URP does not draw.
                        if mode.is_none()
                            && let Some(lighting) = state.get_mut("lighting")
                        {
                            *lighting = Value::Bool(false);
                        }
                    }
                }
                kept.push(pass);
            }
            *passes = kept;
        }
    }

    if api == D3D11 {
        turn_texel_heights(
            shader,
            player_blob.as_mut(),
            legacy_blob.as_mut(),
            &grabbed_textures,
        )?;
    }

    // Build deterministic BiRP -> URP rename table for this shader.
    let mut renames = Renames::new(build_renames(&grabbed_textures));

    // Apply renames to every kept pass's m_NameIndices.
    {
        let form = shader.field_mut("m_ParsedForm")?;
        for sub in array_mut(form.field_mut("m_SubShaders")?)? {
            for pass in array_mut(sub.field_mut("m_Passes")?)? {
                renames.pass(pass)?;
            }
        }
    }

    // Apply renames to compiled shader blob metadata (and GLSL source for GLES3).
    let used = used_entries(shader)?;
    if let Some(mut blob) = player_blob.take() {
        for entry in only(&mut blob.programs.programs, &used) {
            renames.entry(entry, api)?;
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
        for program in only(&mut blob.programs.programs, &used) {
            renames.program(program, api)?;
        }
        blob.write(shader)?;
    }

    Ok(ShaderOutcome::Converted(format_note(&stats, &renames)))
}

/// Has programs read the height of a texel of the screen with the sign it had in
/// BiRP. This goes by the names of the grab textures, so it comes before renaming.
fn turn_texel_heights(
    shader: &mut Value,
    player: Option<&mut PlayerBlob>,
    legacy: Option<&mut Blob>,
    grabbed_textures: &BTreeSet<String>,
) -> Result<()> {
    let textures = grabbed_textures.iter().map(String::as_str);
    let sizes: Vec<_> = textures
        .chain([GRAB_TEXTURE])
        .map(|name| format!("{name}_TexelSize"))
        .collect();
    let sizes: Vec<_> = sizes.iter().map(String::as_str).collect();
    if !shader_uses_any_name(shader, player.as_deref(), legacy.as_deref(), &sizes)? {
        return Ok(());
    }
    let plan = |program: &ShaderProgram| texel_heights(program, &sizes);
    let edit = |container: &[u8], lanes: &Vec<_>| negate_constants(container, lanes);
    if let Some(blob) = player {
        edit_player(shader, blob, plan, edit)
    } else if let Some(blob) = legacy {
        edit_legacy(shader, blob, plan, edit)
    } else {
        Ok(())
    }
}

pub(super) fn build_renames(grabbed_textures: &BTreeSet<String>) -> BTreeMap<String, String> {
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

fn format_note(stats: &ShaderStats, renames: &Renames) -> String {
    const LIGHTING: [&str; 3] = ["_WorldSpaceLightPos0", "_LightColor0", "UnityLighting"];
    let mut parts = vec!["converted to URP".to_owned()];
    if stats.grab_passes > 0 || renames.replaced_besides(&LIGHTING) {
        parts.push("mapped GrabPass to _CameraOpaqueTexture (captures opaques only)".into());
    }
    if stats.dropped_passes > 0 {
        parts.push(format!(
            "dropped {} built-in-only pass(es)",
            stats.dropped_passes
        ));
    }
    if stats.moved_queue {
        parts.push("moved its render queue into the 0 to 5000 that URP draws".into());
    }
    if stats.built_in_shadows > 0 {
        parts.push("casts shadows only if the game has Unity's legacy shader for them".into());
    }
    if stats.drawn_by_number {
        parts.push("has more passes than URP draws on an object, so scripts must draw them".into());
    }
    if renames.saw(&LIGHTING) {
        parts.push("mapped BiRP main light to URP _MainLightPosition/_MainLightColor".into());
    }
    if renames.saw(&["unity_4LightPosX0", "unity_LightColor"]) {
        parts.push("BiRP vertex lights are not populated in URP".into());
    }
    if renames.saw(&["_ShadowMapTexture", "unity_WorldToShadow"]) {
        parts.push("BiRP shadow uniforms may differ in URP".into());
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use bundle_fairy_shader::glsl;
    use bundle_fairy_unity::ShaderEntry;

    use super::*;
    use crate::{
        shader::api::to_d3d11::tests::player::{
            UNITYS, direct3d_drawing, pixel_code, shader, shader_drawing,
        },
        shader::object::{passes, stage_variants, variant_keywords},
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

        let outcome =
            convert_shader(&mut shader, 4, &Limits::default(), &NamedPasses::default()).unwrap();
        assert!(matches!(outcome, ShaderOutcome::Converted(_)));

        // Second run is a no-op (idempotent).
        let second =
            convert_shader(&mut shader, 4, &Limits::default(), &NamedPasses::default()).unwrap();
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
        // GrabPass, FORWARDADD and the two that are never drawn dropped; 3 passes remain, in the order that URP draws them.
        assert_eq!(passes.len(), 3);
        assert_eq!(
            tag_value(
                passes[0].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some("UniversalForward")
        );
        assert_eq!(
            tag_value(
                passes[1].field("m_State").unwrap().field("m_Tags").unwrap(),
                LIGHT_MODE
            ),
            Some("UniversalForwardOnly")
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

    /// A pass with a name and, for `UsePass`, the name of the pass it borrows.
    fn named_pass(kind: i32, name: &str, tags: &[(&str, &str)], state: [f32; 3]) -> Value {
        let setting = |value| {
            fields(vec![
                ("val", Value::F32(value)),
                ("name", Value::String("<noninit>".into())),
            ])
        };
        let [cull, test, write] = state.map(setting);
        let own = if kind == 0 { name } else { "" };
        fields(vec![
            ("m_Type", Value::I32(kind)),
            ("m_UseName", Value::String(name.into())),
            (
                "m_State",
                fields(vec![
                    ("m_Name", Value::String(own.into())),
                    ("m_Tags", tag_map(tags)),
                    ("culling", cull),
                    ("zTest", test),
                    ("zWrite", write),
                ]),
            ),
        ])
    }

    const OBJECT: [f32; 3] = [2.0, 4.0, 1.0];
    const SCREEN: [f32; 3] = [0.0, 8.0, 0.0];

    fn choose(tags: &[(&str, &str)], passes: Vec<Value>, named: &NamedPasses) -> Result<Vec<Role>> {
        let sub = fields(vec![
            ("m_Tags", tag_map(tags)),
            ("m_Passes", Value::Array(passes)),
        ]);
        roles(&sub, named, &mut ShaderStats::default())
    }

    fn own(modes: &[&str], state: [f32; 3]) -> Vec<Value> {
        let passes = modes.iter().map(|mode| match *mode {
            "" => named_pass(0, "", &[], state),
            mode => named_pass(0, "", &[("LIGHTMODE", mode)], state),
        });
        passes.collect()
    }

    /// Measured in Unity 6000.4.7f1: URP draws a pass without a light mode, then
    /// `UniversalForward`, then `UniversalForwardOnly`, whatever their order.
    #[test]
    fn passes_keep_their_order() {
        use Role::Forward;
        let none = NamedPasses::default();
        for (modes, expected) in [
            (&[""][..], &[Forward(0)][..]),
            (&["ALWAYS"], &[Forward(0)]),
            (&["FORWARDBASE"], &[Forward(1)]),
            (&["", ""], &[Forward(0), Forward(1)]),
            (&["FORWARDBASE", ""], &[Forward(1), Forward(2)]),
            (&["", "FORWARDBASE"], &[Forward(0), Forward(1)]),
            (
                &["FORWARDBASE", "FORWARDBASE", "FORWARDBASE"],
                &[Forward(0), Forward(1), Forward(2)],
            ),
            (
                &["", "NEVER", "FORWARDADD", "", "SHADOWCASTER"],
                &[
                    Forward(0),
                    Role::Drop,
                    Role::Drop,
                    Forward(1),
                    Role::ShadowCaster,
                ],
            ),
        ] {
            assert_eq!(
                choose(&[], own(modes, OBJECT), &none).unwrap(),
                expected,
                "{modes:?}"
            );
        }
        assert!(choose(&[], own(&[""; 4], OBJECT), &none).is_err());
    }

    /// The same passes with `Lighting On`.
    fn lit(mut passes: Vec<Value>) -> Vec<Value> {
        for pass in &mut passes {
            let Value::Struct(state) = pass.field_mut("m_State").unwrap() else {
                panic!("a state is a struct");
            };
            state.push(("lighting".into(), Value::Bool(true)));
        }
        passes
    }

    /// Measured in Unity 6000.4.7f1: what BiRP draws of passes with vertex lights.
    #[test]
    fn passes_with_vertex_lights_stay_if_none_has_pixel_lights() {
        use Role::{Drop, Forward};
        let none = NamedPasses::default();
        for (modes, expected) in [
            (&["VERTEX"][..], &[Forward(0)][..]),
            (&["VERTEXLM"], &[Drop]),
            (&["Vertex", "VertexLM"], &[Forward(0), Drop]),
            (&["VERTEX", "VERTEX"], &[Forward(0), Forward(1)]),
            (&["VERTEX", ""], &[Forward(0), Forward(1)]),
            (&["ALWAYS", "VERTEX"], &[Forward(0), Forward(1)]),
            (&["VERTEX", "FORWARDBASE"], &[Drop, Forward(1)]),
            (&["ForwardBase", "Vertex"], &[Forward(1), Drop]),
            (&["VERTEX", "FORWARDADD"], &[Drop, Drop]),
            (
                &["VERTEX", "SHADOWCASTER"],
                &[Forward(0), Role::ShadowCaster],
            ),
            (&["VERTEX", "DEFERRED"], &[Forward(0), Drop]),
        ] {
            let passes = own(modes, OBJECT);
            assert_eq!(choose(&[], passes, &none).unwrap(), expected, "{modes:?}");
        }
        // `Lighting On` counts as a light mode for passes that have none.
        for (modes, expected) in [
            (&[""][..], &[Forward(0)][..]),
            (&["", ""], &[Forward(0), Forward(1)]),
            (&["", "FORWARDBASE"], &[Drop, Forward(1)]),
            (&["ALWAYS", "FORWARDBASE"], &[Forward(0), Forward(1)]),
        ] {
            let passes = lit(own(modes, OBJECT));
            assert_eq!(choose(&[], passes, &none).unwrap(), expected, "{modes:?}");
        }
    }

    /// Converts a shader with one subshader and no programs.
    fn converted(tags: &[(&str, &str)], passes: Vec<Value>) -> (Value, String) {
        let sub_shader = fields(vec![
            ("m_Tags", tag_map(tags)),
            ("m_Passes", Value::Array(passes)),
        ]);
        let form = fields(vec![("m_SubShaders", Value::Array(vec![sub_shader]))]);
        let mut shader = fields(vec![
            ("platforms", Value::Array(Vec::new())),
            ("m_ParsedForm", form),
        ]);
        let (limits, named) = (Limits::default(), NamedPasses::default());
        let outcome = convert_shader(&mut shader, D3D11, &limits, &named).unwrap();
        let ShaderOutcome::Converted(note) = outcome else {
            panic!("the shader was not for URP");
        };
        (shader, note)
    }

    /// URP takes a pass with `Lighting On` and no light mode for one that it does
    /// not draw.
    #[test]
    fn passes_without_a_light_mode_have_no_lighting() {
        let passes_ = lit(own(&["", "ALWAYS", "SHADOWCASTER"], OBJECT));
        let (shader, _) = converted(&[], passes_);
        let found: Vec<_> = passes(shader.field("m_ParsedForm").unwrap())
            .unwrap()
            .into_iter()
            .map(|pass| {
                let state = pass.field("m_State").unwrap();
                let mode = tag_value(state.field("m_Tags").unwrap(), LIGHT_MODE);
                (mode, state.field("lighting").unwrap().clone())
            })
            .collect();
        let expected = [
            (None, Value::Bool(false)),
            (Some("UniversalForward"), Value::Bool(true)),
            (Some(SHADOW_CASTER), Value::Bool(true)),
        ];
        assert_eq!(found, expected);
    }

    /// Measured in Unity 6000.4.7f1: URP draws the queues from 0 to 5000.
    #[test]
    fn queues_that_urp_does_not_draw_move_to_the_nearest() {
        for (queue, expected) in [
            ("Overlay+28767", "Overlay+1000"),
            ("Transparent+2001", "Overlay+1000"),
            ("transparent+3000", "Overlay+1000"),
            ("Background-1001", "Background-1000"),
        ] {
            let pass = named_pass(0, "", &[("QUEUE", queue)], OBJECT);
            let (shader, note) = converted(&[("QUEUE", queue)], vec![pass]);
            assert!(note.contains("render queue"), "{note}");
            let form = shader.field("m_ParsedForm").unwrap();
            let sub_shader = &form.field("m_SubShaders").unwrap().as_array().unwrap()[0];
            let state = passes(form).unwrap()[0].field("m_State").unwrap();
            for tags in [sub_shader, state].map(|owner| owner.field("m_Tags").unwrap()) {
                assert_eq!(tag_value(tags, "QUEUE"), Some(expected), "{queue}");
            }
        }
        for queue in [
            "Transparent+2000",
            "Overlay",
            "Background-1000",
            "Geometry+1",
            "Something+9999",
            "Overlay+",
            "",
        ] {
            let (shader, note) = converted(&[("QUEUE", queue)], own(&[""], OBJECT));
            assert!(!note.contains("render queue"), "{note}");
            let form = shader.field("m_ParsedForm").unwrap();
            let sub_shader = &form.field("m_SubShaders").unwrap().as_array().unwrap()[0];
            let tags = sub_shader.field("m_Tags").unwrap();
            assert_eq!(tag_value(tags, "QUEUE"), Some(queue));
        }
    }

    /// `_TexelSize.y` of the screen is negative in BiRP on Direct3D, and positive
    /// in URP.
    #[test]
    fn programs_see_the_texel_height_that_they_had() {
        let (limits, named) = (Limits::default(), NamedPasses::default());
        let uniforms = "uniform vec4 _GrabTexture_TexelSize;\n\
             uniform vec4 _SceneColor_TexelSize;\n\
             uniform vec4 _MainTex_TexelSize;\n";
        for (size, grab, is_turned) in [
            ("_GrabTexture_TexelSize", None, true),
            ("_SceneColor_TexelSize", Some("_SceneColor"), true),
            ("_SceneColor_TexelSize", None, false),
            ("_MainTex_TexelSize", Some("_SceneColor"), false),
        ] {
            let mut shader = direct3d_drawing(&[&[2]], uniforms, size);
            let before = pixel_code(&shader);
            let form = shader.field_mut("m_ParsedForm").unwrap();
            let sub_shaders = array_mut(form.field_mut("m_SubShaders").unwrap()).unwrap();
            let passes_ = array_mut(sub_shaders[0].field_mut("m_Passes").unwrap()).unwrap();
            passes_.extend(grab.map(|name| make_pass(2, &[], name, &[])));

            convert_shader(&mut shader, D3D11, &limits, &named).unwrap();
            let after = pixel_code(&shader);
            assert_eq!(after != before, is_turned, "{size}");
            assert_eq!(after[0].contains(".y, -cb0["), is_turned, "{}", after[0]);
        }

        // OpenGL has the same sign in both.
        let mut quest = shader_drawing(UNITYS, &[&[]], uniforms, "_GrabTexture_TexelSize");
        convert_shader(&mut quest, GLES3, &limits, &named).unwrap();
        assert!(sources(&quest)[0].contains("SV_Target0 = _CameraOpaqueTexture_TexelSize;"));
    }

    /// URP leaves out a skybox whose passes have a light mode.
    #[test]
    fn passes_of_skyboxes_and_whole_images_have_no_light_mode() {
        let none = NamedPasses::default();
        let skybox = [("PreviewType", "Skybox")];
        let six = choose(&skybox, own(&[""; 6], OBJECT), &none).unwrap();
        assert_eq!(six, [Role::Untagged; 6]);
        let lit = choose(&skybox, own(&["FORWARDBASE"], OBJECT), &none).unwrap();
        assert_eq!(lit, [Role::Untagged]);
        let blits = choose(&[], own(&[""; 6], SCREEN), &none).unwrap();
        assert_eq!(blits, [Role::Untagged; 6]);
        // One of these is for an object.
        let mut mixed = own(&[""; 5], SCREEN);
        mixed.extend(own(&[""], OBJECT));
        assert!(choose(&[], mixed, &none).is_err());
    }

    #[test]
    fn borrowed_passes_keep_the_place_that_their_own_shader_gives_them() {
        let form = |name: &str, passes| {
            fields(vec![(
                "m_ParsedForm",
                fields(vec![
                    ("m_Name", Value::String(name.into())),
                    (
                        "m_SubShaders",
                        Value::Array(vec![fields(vec![("m_Passes", Value::Array(passes))])]),
                    ),
                ]),
            )])
        };
        let mut named = NamedPasses::default();
        let lit = [("LIGHTMODE", "UniversalForward")];
        let lender = vec![
            named_pass(0, "Plain", &[], OBJECT),
            named_pass(0, "Lit", &lit, OBJECT),
            named_pass(0, "Shadow", &[("LIGHTMODE", SHADOW_CASTER)], OBJECT),
        ];
        named.add(&form("Some/Lender", lender)).unwrap();
        named.waiting.insert("SOME/BORROWER".into());
        let borrow = |name| named_pass(1, name, &[], OBJECT);
        let plain = || named_pass(0, "", &[], OBJECT);
        let vertex = || named_pass(0, "", &[("LIGHTMODE", "VERTEX")], OBJECT);

        use Role::{Drop, Forward, Use};
        for (passes, expected) in [
            (
                vec![borrow("Some/Lender/PLAIN"), plain()],
                vec![Use, Forward(1)],
            ),
            (
                vec![borrow("Some/Lender/LIT"), plain()],
                vec![Use, Forward(2)],
            ),
            (
                vec![plain(), borrow("Some/Lender/LIT")],
                vec![Forward(0), Use],
            ),
            (
                vec![plain(), borrow("Some/Lender/SHADOW")],
                vec![Forward(0), Use],
            ),
            (
                vec![plain(), borrow("Some/Lender/GONE")],
                vec![Forward(0), Drop],
            ),
            (
                vec![plain(), borrow("Legacy Shaders/VertexLit/SHADOWCASTER")],
                vec![Forward(0), Use],
            ),
            (
                vec![vertex(), borrow("Some/Lender/SHADOW")],
                vec![Forward(0), Use],
            ),
            (vec![vertex(), borrow("Some/Lender/LIT")], vec![Drop, Use]),
        ] {
            assert_eq!(choose(&[], passes, &named).unwrap(), expected);
        }
        for refused in [
            vec![plain(), borrow("Some/Lender/PLAIN")],
            vec![borrow("Some/Lender/LIT"), borrow("Some/Lender/PLAIN")],
            vec![borrow("Some/Borrower/LIT")],
            vec![borrow("Standard/FORWARD")],
        ] {
            assert!(matches!(
                choose(&[], refused, &named),
                Err(Error::Unsupported(_))
            ));
        }
    }

    /// The names of a pass, and the numbers that its textures refer to them by.
    fn textures(pass: &Value) -> (Vec<(&str, i64)>, Vec<i64>) {
        let names = pass.field("m_NameIndices").unwrap().as_map().unwrap();
        let names = names.iter();
        let common = pass.field("progFragment").unwrap();
        let common = common.field("m_CommonParameters").unwrap();
        let textures = common.field("m_TextureParams").unwrap().as_array().unwrap();
        let textures = textures.iter();
        (
            names
                .map(|(name, index)| (name.as_str().unwrap(), index.as_i64().unwrap()))
                .collect(),
            textures
                .map(|texture| integer(texture, "m_NameIndex").unwrap())
                .collect(),
        )
    }

    /// URP keeps one image of the screen, however many a pass reads.
    #[test]
    fn two_grab_textures_in_one_pass_become_one() {
        let texture = |index| fields(vec![("m_NameIndex", Value::I32(index))]);
        let list = Value::Array(vec![texture(4), texture(7)]);
        let common = fields(vec![("m_TextureParams", list)]);
        let names = [("_GrabTexture", 4), ("_SceneColor", 7)];
        let Value::Struct(mut pass) = make_pass(0, &[], "", &names) else {
            panic!("a pass is a struct");
        };
        let stage = fields(vec![
            ("m_SubPrograms", Value::Array(vec![])),
            ("m_CommonParameters", common),
        ]);
        pass.push(("progFragment".into(), stage));
        let grab = |name| make_pass(2, &[], name, &[]);
        let all = vec![grab(""), grab("_SceneColor"), Value::Struct(pass)];
        let sub_shader = fields(vec![
            ("m_Tags", tag_map(&[])),
            ("m_Passes", Value::Array(all)),
        ]);
        let form = fields(vec![("m_SubShaders", Value::Array(vec![sub_shader]))]);
        let mut shader = fields(vec![
            ("platforms", Value::Array(Vec::new())),
            ("m_ParsedForm", form),
        ]);

        convert_shader(
            &mut shader,
            D3D11,
            &Limits::default(),
            &NamedPasses::default(),
        )
        .unwrap();
        let passes = passes(shader.field("m_ParsedForm").unwrap()).unwrap();
        assert_eq!(passes.len(), 1);
        let expected = (vec![("_CameraOpaqueTexture", 4)], vec![4, 4]);
        assert_eq!(textures(passes[0]), expected);
    }

    /// The GLSL of each program for OpenGL ES.
    fn sources(shader: &Value) -> Vec<String> {
        let blob = Blob::read_player(shader, GLES3, &Limits::default()).unwrap();
        let programs = blob.programs.programs.into_iter();
        programs
            .filter_map(|entry| match entry {
                ShaderEntry::Program(program) => Some(String::from_utf8(program.code).unwrap()),
                ShaderEntry::Parameters(_) => None,
            })
            .collect()
    }

    #[test]
    fn glsl_declares_two_grab_textures_once() {
        let uniforms = "uniform vec4 _GrabTexture_TexelSize;\n\
             uniform vec4 _SceneColor_TexelSize;\n\
             uniform mediump sampler2D _GrabTexture;\n\
             uniform highp sampler2D _SceneColor;\n";
        let color = "texture(_GrabTexture, _GrabTexture_TexelSize.xy) \
             + texture(_SceneColor, _SceneColor_TexelSize.xy)";
        let mut shader = shader_drawing(UNITYS, &[&[]], uniforms, color);
        let form = shader.field_mut("m_ParsedForm").unwrap();
        let sub_shaders = array_mut(form.field_mut("m_SubShaders").unwrap()).unwrap();
        let passes = array_mut(sub_shaders[0].field_mut("m_Passes").unwrap()).unwrap();
        passes.insert(0, make_pass(2, &[], "_SceneColor", &[]));

        convert_shader(
            &mut shader,
            GLES3,
            &Limits::default(),
            &NamedPasses::default(),
        )
        .unwrap();
        let sources = sources(&shader);
        assert_eq!(sources.len(), 1);
        let parsed = glsl::parse::parse(&sources[0], &Limits::default()).unwrap();
        let textures = parsed.fragment.textures.iter();
        let names: Vec<_> = textures.map(|texture| texture.name.as_str()).collect();
        assert_eq!(names, ["_CameraOpaqueTexture"]);
    }

    /// A pass that URP does not draw cannot make a shader fail to convert.
    #[test]
    fn programs_of_dropped_passes_are_left_alone() {
        let uniforms = "uniform highp sampler2D _GrabTexture;\n\
             uniform highp sampler2DArray _SceneColor;\n";
        let convert = |mode: &str| {
            let mut shader = shader_drawing(UNITYS, &[&[]], uniforms, "vec4(1.0)");
            let form = shader.field_mut("m_ParsedForm").unwrap();
            let sub_shaders = array_mut(form.field_mut("m_SubShaders").unwrap()).unwrap();
            let passes = array_mut(sub_shaders[0].field_mut("m_Passes").unwrap()).unwrap();
            let state = passes[0].field_mut("m_State").unwrap();
            *state.field_mut("m_Tags").unwrap() = tag_map(&[("LIGHTMODE", mode)]);
            passes.push(make_pass(2, &[], "_SceneColor", &[]));
            convert_shader(
                &mut shader,
                GLES3,
                &Limits::default(),
                &NamedPasses::default(),
            )
        };
        assert!(matches!(convert("FORWARDBASE"), Err(Error::Unsupported(_))));
        assert!(matches!(
            convert("FORWARDADD"),
            Ok(ShaderOutcome::Converted(_))
        ));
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
        let outcome =
            convert_shader(&mut converted, GLES3, &limits, &NamedPasses::default()).unwrap();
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
        let again =
            convert_shader(&mut converted, GLES3, &limits, &NamedPasses::default()).unwrap();
        assert!(matches!(again, ShaderOutcome::Unchanged));
    }
}
