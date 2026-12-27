//! Turns D3D11 shaders into GLSL ES ones with multiview variants, for Quest.
//!
//! The output has the shape Unity 2019.3 gives the same shaders on Android. Each
//! vertex entry holds the text of a whole program, and fragment entries are
//! empty. See `docs/shaders.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_shader::{
    glsl::{self, Linked, Options, STEREO_MATRICES},
    ir::{
        self, BufferLayout, CameraNames, MemberLayout, Scalar, StageInput, TextureShape, Uniform,
    },
};
use bundle_fairy_unity::{
    ConstantBufferInfo, SerializedFile, ShaderBinding, ShaderBindingKind, ShaderEntry,
    ShaderParameter, ShaderParameters, ShaderProgram, ShaderPrograms, StructParameter, Value,
};

use crate::shader_object::*;

mod arrays;
mod fullscreen;
mod geometry;
pub(crate) mod instancing;
mod layers;
pub(crate) mod point_mesh;
mod samplers;
mod shadows;

/// Unity's number for GLES3 among graphics APIs.
pub const GLES3: u32 = 9;
/// Program types.
const GLES31_PROGRAM: i32 = 3;
const GLES3_PROGRAM: i32 = 4;
const SM5_PROGRAMS: [i32; 2] = [16, 18];

/// Shadows from a screen-sized image, which Unity does not make on Android. The
/// same keyword there means reading the light's own shadow map.
pub const SCREEN_SHADOWS: &str = "SHADOWS_SCREEN";
pub const MULTIVIEW: &str = "STEREO_MULTIVIEW_ON";
/// What Unity adds to a variant's `m_ShaderRequirements` for multiview.
pub const MULTIVIEW_REQUIREMENTS: i64 = 0xfeb;
/// Unity stores every Android variant once for each of its hardware tiers.
const TIERS: i64 = 3;

const TESSELLATION_NOTE: &str = "tessellation is evaluated at triangle corners, so displacement between vertices and patch culling are lost";
/// The hull/domain bits of the pass mask and requirements word.
const PATCH_PROGRAMS: i64 = 0x30;
const PATCH_REQUIREMENTS: i64 = 0x30000;

const LOOSE: &str = "$Globals";
const CAMERA_DEPTH: &str = "_CameraDepthTexture";
const CAMERA_DEPTH_TAG: &str = "BundleFairyCameraDepth";
const STEREO_GLOBALS: &str = "UnityStereoGlobals";
const STEREO_GLOBALS_SIZE: i32 = 1088;
/// Unity scales screen positions by this, whose sign is that of the platform.
pub const PROJECTION_PARAMETERS: &str = "_ProjectionParams";

/// Single-eye matrices and their names in stereo.
const CAMERA_MATRICES: [(&str, &str); 8] = [
    ("glstate_matrix_projection", "unity_StereoMatrixP"),
    ("unity_MatrixV", "unity_StereoMatrixV"),
    ("unity_MatrixInvV", "unity_StereoMatrixInvV"),
    ("unity_MatrixVP", "unity_StereoMatrixVP"),
    ("unity_CameraProjection", "unity_StereoCameraProjection"),
    (
        "unity_CameraInvProjection",
        "unity_StereoCameraInvProjection",
    ),
    ("unity_WorldToCamera", "unity_StereoWorldToCamera"),
    ("unity_CameraToWorld", "unity_StereoCameraToWorld"),
];
const CAMERA: CameraNames = CameraNames {
    matrices: &CAMERA_MATRICES,
    position: "_WorldSpaceCameraPos",
    eye: "unity_StereoEyeIndex",
};
/// Matrices whose depth Unity adapts to the graphics API. The
/// `unity_CameraProjection` pair always follows OpenGL.
const PROJECTIONS: [&str; 2] = ["glstate_matrix_projection", "unity_MatrixVP"];

/// Converts each D3D11 shader. Returns local paths with ordinary draw
/// alternatives and those requiring direct point draws on BiRP.
pub fn convert_shaders(
    file: &mut SerializedFile,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
    mut defaults: Option<&mut crate::bump::BumpDefaults>,
    closed: Option<&bundle_fairy_unity::Bundle>,
) -> Result<(BTreeSet<i64>, BTreeSet<i64>)> {
    let mut ordinary = BTreeSet::new();
    let fullscreen = closed
        .and_then(|_| fullscreen::inspect(file, limits))
        .unwrap_or_default();
    let unbound = closed
        .and_then(|_| samplers::inspect(file, limits))
        .unwrap_or_default();
    let mut point_shaders = BTreeSet::new();
    for object in file.objects.clone() {
        if file.object_type(&object)?.class_id != SHADER_CLASS {
            continue;
        }
        let mut shader = file.read_object(&object, limits)?;
        let name = shader
            .field("m_ParsedForm")?
            .field("m_Name")?
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let defaults_for_shader = unbound.get(&object.path_id).cloned().unwrap_or_default();
        let blit = fullscreen
            .get(&object.path_id)
            .and_then(|&dep| fullscreen::eligible(&shader, dep));
        let mut converted = convert_shader(
            &mut shader,
            limits,
            defaults.is_some(),
            blit,
            &defaults_for_shader,
            &BTreeMap::new(),
        )
        .map_err(|error| in_shader(&name, error))?;
        // Never change the material or re-encode its textures if ordinary
        // lowering already fits. Commit the retry only when every pass fits.
        if let Some(bundle) = closed
            && converted.2.need.save > 0
            && let Some((packed, groups, mut candidate)) =
                arrays::pack(bundle, file, object.path_id, &converted.2.need, limits)
            && let Ok(retry) = convert_shader(
                &mut candidate,
                limits,
                true,
                None,
                &defaults_for_shader,
                &groups,
            )
            && retry.2.need.save == 0
        {
            *file = packed;
            shader = candidate;
            converted = retry;
        }
        let (fidelity, note, draws) = converted;
        if draws.paired {
            ordinary.insert(object.path_id);
        }
        if draws.points {
            point_shaders.insert(object.path_id);
        }
        if let Some(defaults) = defaults.as_deref_mut() {
            defaults.record_shader(object.path_id, shader.field_mut("m_ParsedForm")?);
        }
        file.replace_object(object.path_id, &shader)?;
        entries.push(ReportEntry {
            kind: "shader".into(),
            name,
            fidelity,
            note: Some(note),
        });
    }
    Ok((ordinary, point_shaders))
}

/// Checks that every shader in a finished file is for GLES3 and can be read.
pub fn check_shaders(file: &SerializedFile, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id == SHADER_CLASS {
            let shader = file.read_object(object, limits)?;
            Blob::read_player(&shader, GLES3.into(), limits)?;
        }
    }
    Ok(())
}

/// A shader may consist entirely of empty passes, external references or
/// parameter records. A readable blob alone does not prove any code ran
/// through the translator.
fn shader_report(programs: &[ShaderEntry], notes: BTreeSet<&str>) -> (Fidelity, String) {
    let has_code = programs
        .iter()
        .any(|entry| matches!(entry, ShaderEntry::Program(p) if !p.code.is_empty()));
    let mut note = if has_code {
        String::from("from its Direct3D 11 variants")
    } else {
        String::from("no executable program emitted from the source passes")
    };
    let fidelity = if !has_code
        || notes.contains(TESSELLATION_NOTE)
        || notes.contains(samplers::SHARED)
        || notes.contains(samplers::EXCESS)
    {
        Fidelity::Fallback
    } else {
        Fidelity::Translated
    };
    for extra in notes {
        note.push_str("; ");
        note.push_str(extra);
    }
    (fidelity, note)
}

struct Draws {
    paired: bool,
    points: bool,
    need: arrays::Need,
}

fn convert_shader(
    shader: &mut Value,
    limits: &Limits,
    birp: bool,
    blit: Option<fullscreen::Mode>,
    defaults: &samplers::Defaults,
    groups: &BTreeMap<String, Vec<String>>,
) -> Result<(Fidelity, String, Draws)> {
    let form = shader.field("m_ParsedForm")?;
    let mut grabbed = BTreeSet::from(["_GrabTexture".to_owned()]);
    for pass in passes(form)? {
        if integer(pass, "m_Type")? == GRAB_PASS
            && let Some(name) = pass.field("m_TextureName")?.as_str()
            && !name.is_empty()
        {
            grabbed.insert(name.to_owned());
        }
    }
    let global_depth = birp && camera_depth_is_global(form, &grabbed);
    let source = Blob::read_player(shader, D3D11, limits)?;
    let keyword_form = match form.get("m_KeywordNames") {
        Some(_) => {
            let form = shader.field_mut("m_ParsedForm")?;
            let index = multiview_keyword(form)?;
            Some((
                fields(vec![(
                    "m_KeywordNames",
                    form.field("m_KeywordNames")?.clone(),
                )]),
                index,
            ))
        }
        None => None,
    };
    let mut output = Output {
        blit: if birp { blit } else { None },
        defaults: birp.then_some(defaults),
        groups,
        need: arrays::Need::default(),
        source: &source,
        grabbed: &grabbed,
        programs: Vec::new(),
        known: HashMap::new(),
        notes: BTreeSet::new(),
        point_only: birp,
        camera_depth: false,
        limits,
        size: 0,
    };
    let multiple = shader
        .field("platforms")?
        .as_array()
        .is_some_and(|values| values.len() > 1);
    let form = shader.field_mut("m_ParsedForm")?;
    for sub_shader in array_mut(form.field_mut("m_SubShaders")?)? {
        output.camera_depth = false;
        for pass in array_mut(sub_shader.field_mut("m_Passes")?)? {
            if multiple {
                keep_d3d11(pass)?;
            }
            output.pass(pass, keyword_form.as_ref())?;
        }
        if birp && let Some(tags) = sub_shader.get_mut("m_Tags").and_then(|v| v.get_mut("tags")) {
            set_camera_depth_tag(tags, global_depth && output.camera_depth);
        }
    }
    let Output {
        programs,
        notes,
        point_only,
        need,
        ..
    } = output;
    let points = point_only && !programs.is_empty();
    let (fidelity, note) = shader_report(&programs, notes);
    let segmented = source.programs.segmented;
    let mut blob = source;
    blob.programs = ShaderPrograms {
        programs,
        segmented,
    };
    let paired = birp && instancing::eligible(form, &blob.programs);
    blob.write_only(shader, GLES3)?;
    Ok((
        fidelity,
        note,
        Draws {
            paired,
            points,
            need,
        },
    ))
}

// A named grab or a material property can supply the same name locally.
fn camera_depth_is_global(form: &Value, grabbed: &BTreeSet<String>) -> bool {
    !grabbed.contains(CAMERA_DEPTH)
        && form
            .get("m_PropInfo")
            .and_then(|info| info.get("m_Props"))
            .and_then(Value::as_array)
            .is_some_and(|props| {
                !props
                    .iter()
                    .any(|prop| prop.get("m_Name").and_then(Value::as_str) == Some(CAMERA_DEPTH))
            })
}

fn reads_camera_depth(program: &ShaderProgram) -> bool {
    !program.code.is_empty()
        && [TEXTURE_2D, TEXTURE_2D_ARRAY].into_iter().any(|dimension| {
            texture_names(&program.bindings, dimension).any(|name| name == CAMERA_DEPTH)
        })
}

/// Only converted subshaders may supply this tag. Material overrides would
/// otherwise take precedence over the selected subshader in Material.GetTag.
pub(crate) fn set_camera_depth_tag(tags: &mut Value, required: bool) -> bool {
    let Value::Map(tags) = tags else {
        return false;
    };
    let before = tags.len();
    tags.retain(|(key, _)| key.as_str() != Some(CAMERA_DEPTH_TAG));
    if required {
        tags.push((
            Value::String(CAMERA_DEPTH_TAG.into()),
            Value::String("1".into()),
        ));
    }
    required || tags.len() != before
}

/// The legacy parsed form interleaves records from all APIs, each indexing its
/// own segment. The GPU program type identifies Direct3D 11 records.
fn keep_d3d11(pass: &mut Value) -> Result<()> {
    for stage in STAGES {
        let Some(stage) = pass.get_mut(stage) else {
            continue;
        };
        let records = array_mut(stage.field_mut("m_SubPrograms")?)?;
        if records.is_empty() {
            continue;
        }
        records.retain(|record| {
            matches!(
                record.get("m_GpuProgramType").and_then(Value::as_i64),
                Some(15..=22)
            )
        });
        if records.is_empty() {
            return Err(Error::Unsupported(
                "a stage without Direct3D 11 variants".into(),
            ));
        }
    }
    Ok(())
}

/// One variant of a stage in the parsed form.
#[derive(Clone)]
pub struct Variant {
    /// Sorted, with local ones included.
    pub keywords: Vec<String>,
    pub program: ShaderProgram,
    pub parsed: Value,
    pub group: usize,
}

// On GLES the vertex record selects the entire linked program. When only the
// fragment stage has permutations, its keys must drive the linked records.
fn fragment_keys(vertices: &[Variant], fragments: &[Variant]) -> Result<bool> {
    let [vertex] = vertices else { return Ok(false) };
    if !vertex.keywords.is_empty() || fragments.iter().all(|f| f.keywords.is_empty()) {
        return Ok(false);
    }
    let mut seen = BTreeSet::new();
    for fragment in fragments {
        if fragment.group != vertex.group
            || fragment.parsed.get("m_ShaderHardwareTier")
                != vertex.parsed.get("m_ShaderHardwareTier")
            || !seen.insert(&fragment.keywords)
        {
            return Err(Error::Unsupported(
                "ambiguous fragment-only variants".into(),
            ));
        }
    }
    Ok(true)
}

fn keyed_vertex(vertex: &Variant, fragment: &Variant) -> Result<Variant> {
    let mut copy = vertex.clone();
    copy.keywords.clone_from(&fragment.keywords);
    copy.program.keywords.clone_from(&fragment.program.keywords);
    copy.program
        .local_keywords
        .clone_from(&fragment.program.local_keywords);
    for field in keyword_fields(&vertex.parsed) {
        copy.parsed
            .field_mut(field)?
            .clone_from(fragment.parsed.field(field)?);
    }
    Ok(copy)
}

struct Output<'a> {
    blit: Option<fullscreen::Mode>,
    defaults: Option<&'a samplers::Defaults>,
    groups: &'a BTreeMap<String, Vec<String>>,
    need: arrays::Need,
    source: &'a PlayerBlob,
    grabbed: &'a BTreeSet<String>,
    programs: Vec<ShaderEntry>,
    /// Programs already stored, by content.
    known: HashMap<Vec<u8>, usize>,
    notes: BTreeSet<&'static str>,
    /// Only a direct point-input GS on every pass can require a point mesh.
    point_only: bool,
    /// Union of the linked variants of the current subshader only.
    camera_depth: bool,
    limits: &'a Limits,
    size: u64,
}

impl Output<'_> {
    fn pass(&mut self, pass: &mut Value, player: Option<&(Value, u16)>) -> Result<()> {
        if let Some(platforms) = pass.get_mut("m_Platforms") {
            *platforms = Value::Bytes(vec![GLES3 as u8]);
        }
        if !stage_variants(pass, "progRayTracing")?.is_empty() {
            return Err(Error::Unsupported("ray tracing shaders on Quest".into()));
        }
        let tessellated = !stage_variants(pass, "progHull")?.is_empty()
            || !stage_variants(pass, "progDomain")?.is_empty();
        if !stage_variants(pass, "progGeometry")?.is_empty() {
            return self.geometry_pass(pass, player, tessellated);
        }
        self.point_only = false;
        let old_names = names_by_index(pass)?;
        let empty = Value::Array(Vec::new());
        let form = player.map_or(&empty, |(form, _)| form);
        let vertices = self.variants(form, pass, "progVertex", false)?;
        let fragments = self.variants(form, pass, "progFragment", false)?;
        let (hulls, domains) = if tessellated {
            let hulls = self.variants(form, pass, "progHull", false)?;
            let domains = self.variants(form, pass, "progDomain", false)?;
            if hulls.is_empty() || domains.is_empty() {
                return Err(Error::Unsupported("incomplete tessellation pass".into()));
            }
            self.notes.insert(TESSELLATION_NOTE);
            (hulls, domains)
        } else {
            (Vec::new(), Vec::new())
        };
        if vertices.is_empty()
            && fragments.is_empty()
            && stage_variants(pass, "progVertex")?.is_empty()
            && stage_variants(pass, "progFragment")?.is_empty()
        {
            return Ok(());
        }
        let from_instanced =
            player.is_some() && !tessellated && vertices.is_empty() && fragments.is_empty();
        let (vertices, fragments) = if from_instanced {
            self.notes
                .insert("from stereo-keyword variants with no stereo or instance inputs");
            (
                self.variants(form, pass, "progVertex", true)?,
                self.variants(form, pass, "progFragment", true)?,
            )
        } else {
            (vertices, fragments)
        };
        if vertices.is_empty() || fragments.is_empty() {
            return Err(Error::Unsupported(
                "a pass without single-eye variants of both stages".into(),
            ));
        }

        // Image effects can use ordinary material names like _MainTex for
        // the eye buffer. Use the author's stereo variant as evidence, never the
        // name alone. Retain only the dimensions, not the second set of code.
        let mut stereo = StereoTextures::default();
        if !from_instanced {
            for variant in self.variants(form, pass, "progFragment", true)? {
                stereo.record(variant.group, variant.keywords, &variant.program.bindings);
            }
        }
        let mut names = Names::empty();
        let (mut vertex_records, mut fragment_records) = (Records::default(), Records::default());
        let keyword = player.map(|(_, index)| *index);
        let by_fragment = !tessellated && fragment_keys(&vertices, &fragments)?;
        let keys = if by_fragment { &fragments } else { &vertices };
        for key in keys {
            let specialized;
            let vertex = if by_fragment && let [generic] = vertices.as_slice() {
                self.notes
                    .insert("linked a shared vertex program for each fragment keyword set");
                specialized = keyed_vertex(generic, key)?;
                &specialized
            } else {
                key
            };
            let screen = vertex.keywords.iter().any(|word| word == SCREEN_SHADOWS);
            // Only commit a receiver when both its mono and stereo programs
            // translate. Preserve the existing fallback for every other case.
            let mobile = if screen && self.defaults.is_some() && !from_instanced && !tessellated {
                shadows::pair(self, vertex, &fragments, &stereo)
            } else {
                None
            };
            let variants = if let Some(pair) = mobile {
                pair
            } else {
                let source = if screen {
                    self.notes
                        .insert("shadows from the main light are left out");
                    without_shadows(vertex, &vertices)?
                } else {
                    vertex
                };
                let fragment = matching(source, &fragments)?;
                let (source, fragment) = if !from_instanced
                    && !tessellated
                    && let Some(pair) = authored_mono_pair(source, fragment, &vertices, &fragments)
                {
                    self.notes.insert(
                        "rebuilt authored Unity stereo variants from their matching single-eye pair",
                    );
                    pair
                } else {
                    (source, fragment)
                };
                let screens = stereo.screens(
                    fragment.group,
                    &fragment.keywords,
                    &fragment.program.bindings,
                );
                let patch = if tessellated {
                    Some((matching(source, &hulls)?, matching(source, &domains)?))
                } else {
                    None
                };
                let mut translate = |multiview| {
                    self.translate(source, fragment, patch, from_instanced, multiview, &screens)
                };
                [translate(false)?, translate(true)?]
            };
            for (multiview, (mut program, notes)) in [false, true].into_iter().zip(variants) {
                program.keywords.clone_from(&vertex.program.keywords);
                if by_fragment {
                    program
                        .local_keywords
                        .clone_from(&vertex.program.local_keywords);
                }
                set_multiview(&mut program, multiview);
                self.notes.extend(notes);
                self.push_variant(
                    &mut vertex_records,
                    vertex,
                    program,
                    &mut names,
                    &old_names,
                    keyword,
                )?;
            }
        }
        for fragment in &fragments {
            for multiview in [false, true] {
                let mut empty = fragment
                    .program
                    .with_code(gles_kind(&fragment.program), Vec::new());
                set_multiview(&mut empty, multiview);
                self.push_variant(
                    &mut fragment_records,
                    fragment,
                    empty,
                    &mut names,
                    &old_names,
                    keyword,
                )?;
            }
        }
        for (stage, records) in [
            ("progVertex", vertex_records),
            ("progFragment", fragment_records),
        ] {
            records.write(pass.field_mut(stage)?, tessellated)?;
        }
        if tessellated {
            let mask = pass.field_mut("m_ProgramMask")?;
            set_integer(mask, mask.as_i64().unwrap_or_default() & !PATCH_PROGRAMS)?;
            for stage in ["progHull", "progDomain"] {
                let stage = pass.field_mut(stage)?;
                for field in [
                    "m_SubPrograms",
                    "m_PlayerSubPrograms",
                    "m_ParameterBlobIndices",
                ] {
                    if let Some(array) = stage.get_mut(field) {
                        array_mut(array)?.clear();
                    }
                }
            }
        }
        if let Some(index) = keyword {
            if let Some(mask) = pass.get_mut("m_SerializedKeywordStateMask") {
                let mask = array_mut(mask)?;
                if !mask.contains(&Value::U16(index)) {
                    mask.push(Value::U16(index));
                    mask.sort_by_key(Value::as_u64);
                }
            }
            self.notes.insert("the Unity 2021+ GLES layout is inferred from older Quest and newer Direct3D bundles");
        }
        names.write(pass)
    }

    fn variants(
        &self,
        form: &Value,
        pass: &Value,
        stage: &str,
        instanced: bool,
    ) -> Result<Vec<Variant>> {
        let mut found = Vec::new();
        for variant in stage_variants(pass, stage)? {
            let mut parsed = variant.record.clone();
            let mut words = variant_keywords(form, pass, &parsed)?;
            let has_instancing = words.iter().any(|word| word == INSTANCED);
            if has_instancing != instanced
                || words
                    .iter()
                    .any(|word| [SINGLE_PASS, MULTIVIEW].contains(&word.as_str()))
            {
                continue;
            }
            let mut program = self.source.resolve(pass, stage, &variant)?;
            if instanced {
                // 2019 splits global and local keywords. Instancing is global.
                let indices = array_mut(parsed.field_mut(keyword_field(&parsed))?)?;
                let mut words = words.iter();
                indices.retain(|_| words.next().is_some_and(|word| word != INSTANCED));
                program.keywords.retain(|word| word != INSTANCED);
            }
            words.retain(|word| word != INSTANCED);
            words.sort_unstable();
            found.push(Variant {
                keywords: words,
                program,
                parsed,
                group: variant.group,
            });
        }
        Ok(found)
    }

    fn store(&mut self, entry: ShaderEntry) -> Result<usize> {
        let bytes = match &entry {
            ShaderEntry::Program(program) => program.write()?,
            ShaderEntry::Parameters(parameters) => parameters.write()?,
        };
        if let Some(index) = self.known.get(&bytes) {
            return Ok(*index);
        }
        self.size = self.size.saturating_add(bytes.len() as u64);
        self.limits.check_unpacked(self.size)?;
        let index = self.programs.len();
        self.programs.push(entry);
        self.known.insert(bytes, index);
        Ok(index)
    }

    fn push_variant(
        &mut self,
        records: &mut Records,
        variant: &Variant,
        mut program: ShaderProgram,
        names: &mut Names,
        old_names: &BTreeMap<i64, String>,
        keyword: Option<u16>,
    ) -> Result<()> {
        // Player builds move the final texture bindings into a separate record.
        self.camera_depth |= reads_camera_depth(&program);
        if let Some(keyword) = keyword {
            let parsed = player_record(&variant.parsed, &program, keyword)?;
            let parameters = ShaderParameters {
                buffers: std::mem::take(&mut program.buffers),
                bindings: std::mem::take(&mut program.bindings),
            };
            let params = self.store(ShaderEntry::Parameters(parameters))?;
            let index = self.store(ShaderEntry::Program(program))?;
            records.player.push((variant.group, parsed, index, params));
        } else {
            let parsed = record(&variant.parsed, &program, names, old_names)?;
            let index = self.store(ShaderEntry::Program(program))?;
            push_tiers(&mut records.legacy, parsed, index)?;
        }
        Ok(())
    }

    fn translate(
        &mut self,
        vertex: &Variant,
        fragment: &Variant,
        patch: Option<(&Variant, &Variant)>,
        from_instanced: bool,
        multiview: bool,
        screens: &BTreeSet<&str>,
    ) -> Result<(ShaderProgram, BTreeSet<&'static str>)> {
        let mut notes = BTreeSet::new();
        let mut sources = vec![&vertex.program, &fragment.program];
        let vertex_module = match patch {
            Some((hull, domain)) => {
                sources.push(&domain.program);
                ir::lower_tessellation(
                    &stage_input(&vertex.program)?,
                    &stage_input(&hull.program)?,
                    &stage_input(&domain.program)?,
                )?
            }
            None => ir::lower(&stage_input(&vertex.program)?)?,
        };
        let mut fragment_module = ir::lower(&stage_input(&fragment.program)?)?;
        if vertex.keywords.iter().any(|word| word == SCREEN_SHADOWS) {
            shadows::lower(&mut fragment_module)
                .ok_or_else(|| Error::Unsupported("unsupported projected shadow lookup".into()))?;
            notes.insert(shadows::NOTE);
        }
        let blit = multiview
            && self.blit.is_some_and(|mode| mode.accepts(&fragment_module))
            && fullscreen::source(&vertex.program, &fragment.program);
        if blit {
            notes.insert("inferred stereo screen source for a standalone fullscreen material");
        }
        let is_screen = |name: &str| {
            is_screen_texture(name, self.grabbed, false)
                || screens.contains(name)
                || (blit && name == fullscreen::SOURCE)
        };
        let mut modules = [vertex_module, fragment_module];
        for module in &mut modules {
            if from_instanced {
                check_eye_independent(module)?;
            }
            ir::direct3d_clip_space(module, &PROJECTIONS, PROJECTION_PARAMETERS);
        }
        let is_grabbed = |name: &str| self.grabbed.contains(name);
        if modules
            .iter()
            .any(|module| module.textures.iter().any(|item| is_grabbed(&item.name)))
        {
            notes.insert("it distorts what is behind it, which has not been checked on Quest");
        }
        if multiview {
            if !screens.is_empty() {
                notes.insert("screen texture dimensions inferred from matching stereo variants");
            }
            for module in &mut modules {
                ir::multiview(module, &CAMERA, is_screen)?;
            }
        }
        if let (None, Some(defaults)) = (patch, self.defaults) {
            let [vertex, fragment] = &mut modules;
            samplers::lower(vertex, fragment, defaults, &mut notes);
            if notes.contains(samplers::EXCESS) {
                if layers::lower(vertex, fragment, self.groups) {
                    notes.remove(samplers::EXCESS);
                    notes.insert("packed static material textures into RGBA8 array layers to fit the fragment sampler budget");
                } else {
                    self.need.record(fragment);
                }
            }
        }
        let [vertex_module, fragment_module] = &modules;
        let kind = patch.is_some()
            || sources
                .iter()
                .any(|program| SM5_PROGRAMS.contains(&program.kind));
        let options = Options {
            es31: kind,
            multiview,
        };
        let linked = glsl::write(vertex_module, fragment_module, options)?;
        let mut output = vertex.program.with_code(
            if kind { GLES31_PROGRAM } else { GLES3_PROGRAM },
            linked.source.clone().into_bytes(),
        );
        // Unity's own value for Direct3D has extra bits, so work it out.
        output.source_map = channel_map(&vertex.program);
        describe(&mut output, &linked, &sources)?;
        Ok((output, notes))
    }
}

fn channel_map(program: &ShaderProgram) -> i32 {
    program
        .channels
        .iter()
        .filter_map(|[source, _]| 1i32.checked_shl(u32::try_from(*source).ok()?))
        .fold(0, |map, bit| map | bit)
}

/// Match by name because Unity can swap the resource slots between mono and
/// stereo. A repeated variant must agree across tiers before we use it.
#[derive(Default)]
struct StereoTextures(BTreeMap<usize, BTreeMap<Vec<String>, BTreeSet<String>>>);

impl StereoTextures {
    fn record(&mut self, group: usize, keywords: Vec<String>, bindings: &[ShaderBinding]) {
        let arrays: BTreeSet<_> = texture_names(bindings, TEXTURE_2D_ARRAY)
            .map(str::to_owned)
            .collect();
        self.0
            .entry(group)
            .or_default()
            .entry(keywords)
            .and_modify(|known| known.retain(|name| arrays.contains(name)))
            .or_insert(arrays);
    }

    fn screens<'a>(
        &self,
        group: usize,
        keywords: &[String],
        mono: &'a [ShaderBinding],
    ) -> BTreeSet<&'a str> {
        let Some(arrays) = self
            .0
            .get(&group)
            .and_then(|variants| variants.get(keywords))
        else {
            return BTreeSet::new();
        };
        texture_names(mono, TEXTURE_2D)
            .filter(|name| arrays.contains(*name))
            .collect()
    }
}

fn texture_names(bindings: &[ShaderBinding], wanted: i32) -> impl Iterator<Item = &str> {
    bindings
        .iter()
        .filter_map(move |binding| match binding.kind {
            ShaderBindingKind::Texture {
                dimension,
                multisampled: false,
                ..
            } if dimension == wanted => Some(binding.name.as_str()),
            _ => None,
        })
}

#[derive(Default)]
struct Records {
    legacy: Vec<Value>,
    player: Vec<(usize, Value, usize, usize)>,
}

impl Records {
    fn write(self, stage: &mut Value, tessellated: bool) -> Result<()> {
        let mut legacy = self.legacy;
        if tessellated {
            for record in &mut legacy {
                drop_patch_requirements(record)?;
            }
        }
        *stage.field_mut("m_SubPrograms")? = Value::Array(legacy);
        if self.player.is_empty() {
            return Ok(());
        }
        Self::write_player(self.player, stage, tessellated)
    }

    fn write_player(
        player: Vec<(usize, Value, usize, usize)>,
        stage: &mut Value,
        tessellated: bool,
    ) -> Result<()> {
        let count = array_mut(stage.field_mut("m_PlayerSubPrograms")?)?.len();
        let (mut records, mut indices) = (vec![Vec::new(); count], vec![Vec::new(); count]);
        for (group, mut record, index, params) in player {
            if tessellated {
                drop_patch_requirements(&mut record)?;
            }
            set_integer(record.field_mut("m_BlobIndex")?, index as i64)?;
            records
                .get_mut(group)
                .ok_or_else(|| Error::Malformed("shader player group".into()))?
                .push(record);
            let params = u32::try_from(params)
                .map_err(|_| Error::Unsupported("too many shader entries".into()))?;
            indices
                .get_mut(group)
                .ok_or_else(|| Error::Malformed("shader player group".into()))?
                .push(Value::U32(params));
        }
        *stage.field_mut("m_PlayerSubPrograms")? =
            Value::Array(records.into_iter().map(Value::Array).collect());
        *stage.field_mut("m_ParameterBlobIndices")? =
            Value::Array(indices.into_iter().map(Value::Array).collect());
        // All generated bindings are variant-specific, including loose uniforms.
        let common = stage.field_mut("m_CommonParameters")?;
        for field in [
            "m_VectorParams",
            "m_MatrixParams",
            "m_TextureParams",
            "m_BufferParams",
            "m_ConstantBuffers",
            "m_ConstantBufferBindings",
            "m_UAVParams",
            "m_Samplers",
        ] {
            array_mut(common.field_mut(field)?)?.clear();
        }
        Ok(())
    }
}

fn drop_patch_requirements(record: &mut Value) -> Result<()> {
    if let Some(value) = record.get_mut("m_ShaderRequirements") {
        set_integer(
            value,
            value.as_i64().unwrap_or_default() & !PATCH_REQUIREMENTS,
        )?;
    }
    Ok(())
}

fn multiview_keyword(form: &mut Value) -> Result<u16> {
    let words = array_mut(form.field_mut("m_KeywordNames")?)?;
    let (index, add) = words
        .iter()
        .position(|word| word.as_str() == Some(MULTIVIEW))
        .map_or((words.len(), true), |index| (index, false));
    if add {
        words.push(Value::String(MULTIVIEW.into()));
        let flags = form.field_mut("m_KeywordFlags")?;
        let Value::Bytes(flags) = flags else {
            return Err(Error::Malformed("shader keyword flags".into()));
        };
        if flags.len() != index {
            return Err(Error::Malformed("unpaired shader keyword flags".into()));
        }
        flags.push(0);
    }
    u16::try_from(index).map_err(|_| Error::Unsupported("too many shader keywords".into()))
}

fn gles_kind(program: &ShaderProgram) -> i32 {
    if SM5_PROGRAMS.contains(&program.kind) {
        GLES31_PROGRAM
    } else {
        GLES3_PROGRAM
    }
}

fn player_record(original: &Value, program: &ShaderProgram, keyword: u16) -> Result<Value> {
    let mut record = original.clone();
    set_integer(record.field_mut("m_GpuProgramType")?, program.kind.into())?;
    if program.has_keyword(MULTIVIEW) {
        let indices = array_mut(record.field_mut("m_KeywordIndices")?)?;
        if !indices.contains(&Value::U16(keyword)) {
            indices.push(Value::U16(keyword));
            indices.sort_by_key(Value::as_u64);
        }
        let requirements = record.field_mut("m_ShaderRequirements")?;
        set_integer(
            requirements,
            requirements.as_i64().unwrap_or(0) | MULTIVIEW_REQUIREMENTS,
        )?;
    }
    Ok(record)
}

fn check_eye_independent(module: &mut ir::Module) -> Result<()> {
    // A real SPI program encodes the eye in its instance ID or consumes
    // stereo state. Such programs require a separate, checked lowering.
    let uses_stereo_uniform = module
        .uniforms
        .iter()
        .any(|uniform| uniform.name.starts_with("unity_Stereo") || uniform.name == CAMERA.eye);
    let uses_layered_texture = module.textures.iter().any(|texture| {
        matches!(
            texture.shape,
            TextureShape::D2Array | TextureShape::CubeArray
        )
    });
    let mut uses_instance = false;
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            uses_instance |= matches!(expr.kind, ir::ExprKind::Read(ir::Place::InstanceId));
        });
    }
    if uses_stereo_uniform || uses_layered_texture || uses_instance {
        return Err(Error::Unsupported(
            "only stereo variants, with stereo state or instance inputs".into(),
        ));
    }
    Ok(())
}

fn set_multiview(program: &mut ShaderProgram, multiview: bool) {
    if multiview {
        program.keywords.push(MULTIVIEW.into());
        program.keywords.sort_unstable();
    }
}

/// Repeats a record for each hardware tier.
fn push_tiers(records: &mut Vec<Value>, record: Value, index: usize) -> Result<()> {
    for tier in 0..TIERS {
        let mut record = record.clone();
        set_integer(record.field_mut("m_BlobIndex")?, index as i64)?;
        set_integer(record.field_mut("m_ShaderHardwareTier")?, tier)?;
        records.push(record);
    }
    Ok(())
}

pub fn names_by_index(pass: &Value) -> Result<BTreeMap<i64, String>> {
    let names = pass.field("m_NameIndices")?.as_map().unwrap_or_default();
    names
        .iter()
        .map(|(name, index)| Some((index.as_i64()?, name.as_str()?.to_owned())))
        .collect::<Option<_>>()
        .ok_or_else(|| Error::Malformed("shader name table".into()))
}

/// The variant that differs only in not having shadows from the main light.
pub fn without_shadows<'a>(vertex: &Variant, vertices: &'a [Variant]) -> Result<&'a Variant> {
    let wanted = || {
        vertex
            .keywords
            .iter()
            .filter(|word| *word != SCREEN_SHADOWS)
    };
    let mut candidates = vertices.iter();
    candidates
        .find(|variant| variant.keywords.iter().eq(wanted()))
        .ok_or_else(|| Error::Unsupported("a shader that always has screen shadows".into()))
}

/// Some shaders compile Unity's internal stereo defines as global keywords.
/// Their Windows programs already index stereo matrices, sometimes through a
/// synthetic OVR_multiview.gl_ViewID constant. Rebuild the pair from its mono
/// siblings and keep the original keywords on the generated Unity records.
fn authored_mono_pair<'a>(
    vertex: &Variant,
    fragment: &Variant,
    vertices: &'a [Variant],
    fragments: &'a [Variant],
) -> Option<(&'a Variant, &'a Variant)> {
    const INSTANCING_DEFINE: &str = "UNITY_STEREO_INSTANCING_ENABLED";
    const MULTIVIEW_DEFINE: &str = "UNITY_STEREO_MULTIVIEW_ENABLED";
    let stereo = |word: &str| matches!(word, INSTANCING_DEFINE | MULTIVIEW_DEFINE);
    if !vertex.keywords.iter().any(|word| stereo(word))
        || vertex.keywords != fragment.keywords
        || vertex.group != fragment.group
    {
        return None;
    }
    let mut mono = Vec::new();
    for word in &vertex.keywords {
        if !stereo(word) {
            mono.push(word.clone());
        } else if !vertex.program.has_keyword(word) || !fragment.program.has_keyword(word) {
            return None;
        }
    }
    let has = |variant: &Variant, buffer: &str, member: &str| {
        variant
            .program
            .buffers
            .iter()
            .any(|b| b.name == buffer && b.parameters.iter().any(|p| p.name == member))
    };
    if !has(vertex, STEREO_GLOBALS, "unity_StereoMatrixVP")
        || (!vertex.program.has_keyword(INSTANCING_DEFINE)
            && !has(vertex, "OVR_multiview", "gl_ViewID"))
    {
        return None;
    }
    let sibling = |original: &Variant, choices: &'a [Variant]| {
        let mut found = choices.iter().filter(|v| {
            v.group == original.group
                && v.keywords == mono
                && v.parsed.get("m_ShaderHardwareTier")
                    == original.parsed.get("m_ShaderHardwareTier")
        });
        let other = found.next()?;
        if found.next().is_some()
            || other.program.channels != original.program.channels
            || !material_buffers(&other.program).eq(material_buffers(&original.program))
            || !material_inputs(&other.program).eq(material_inputs(&original.program))
        {
            return None;
        }
        Some(other)
    };
    let v = sibling(vertex, vertices)?;
    let f = sibling(fragment, fragments)?;
    has(v, "UnityPerFrame", "unity_MatrixVP").then_some((v, f))
}

fn material_inputs(program: &ShaderProgram) -> impl Iterator<Item = &ShaderBinding> {
    program
        .bindings
        .iter()
        .filter(|b| !matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)))
}

fn material_buffers(program: &ShaderProgram) -> impl Iterator<Item = &ConstantBufferInfo> {
    program.buffers.iter().filter(|b| {
        !matches!(
            b.name.as_str(),
            "UnityPerFrame"
                | "UnityPerCamera"
                | STEREO_GLOBALS
                | "UnityStereoEyeIndices"
                | "OVR_multiview"
        )
    })
}

/// The fragment variant that Direct3D would use with a vertex variant. Some
/// keywords, such as `VERTEXLIGHT_ON`, only exist for vertex programs.
fn matching<'a>(vertex: &Variant, fragments: &'a [Variant]) -> Result<&'a Variant> {
    fragments
        .iter()
        .filter(|fragment| {
            let mut keywords = fragment.keywords.iter();
            keywords.all(|keyword| vertex.keywords.binary_search(keyword).is_ok())
        })
        .max_by_key(|fragment| fragment.keywords.len())
        .ok_or_else(|| {
            let keywords = vertex.keywords.join(" ");
            Error::Unsupported(format!("no fragment variant for [{keywords}]"))
        })
}

/// Reads a program with the names from its metadata.
fn stage_input(program: &ShaderProgram) -> Result<StageInput<'_>> {
    let (_, container) = split(program)?;
    let (mut buffers, mut resources) = (Vec::new(), Vec::new());
    for binding in &program.bindings {
        let register = unsigned(binding.register)?;
        match binding.kind {
            ShaderBindingKind::Texture { .. } | ShaderBindingKind::Other { kind: 2, .. } => {
                resources.push((register, binding.name.clone()));
            }
            ShaderBindingKind::Other { .. } => {}
            ShaderBindingKind::ConstantBuffer(_) => {
                let mut known = program.buffers.iter();
                let buffer = known
                    .find(|buffer| buffer.name == binding.name)
                    .ok_or_else(|| Error::Malformed(format!("no buffer {}", binding.name)))?;
                buffers.push(layout(buffer, register)?);
            }
        }
    }
    Ok(StageInput {
        container,
        buffers,
        resources,
        projections: &PROJECTIONS,
    })
}

fn layout(buffer: &ConstantBufferInfo, slot: u32) -> Result<BufferLayout> {
    let element_rows = match buffer.structs.as_slice() {
        [] => None,
        [only] if only.offset == 0 && buffer.parameters.is_empty() && only.size % 16 == 0 => {
            Some(unsigned(only.size)? / 16)
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "structures in buffer {}",
                buffer.name
            )));
        }
    };
    let members = buffer.parameters.iter().map(|item| {
        let is_matrix = item.is_matrix != 0;
        if is_matrix && (item.rows, item.columns) != (4, 4) || !(1..=4).contains(&item.columns) {
            return Err(Error::Unsupported(format!("the shape of {}", item.name)));
        }
        Ok(MemberLayout {
            name: item.name.clone(),
            offset: unsigned(item.offset)?,
            scalar: match item.component {
                0 => Scalar::Float,
                // Booleans are stored as integers too.
                1 | 2 => Scalar::Int,
                other => {
                    let name = &item.name;
                    return Err(Error::Unsupported(format!("type {other} of {name}")));
                }
            },
            columns: item.columns as u8,
            is_matrix,
            array_size: unsigned(item.array_size)?,
        })
    });
    Ok(BufferLayout {
        slot,
        name: buffer.name.clone(),
        members: members.collect::<Result<_>>()?,
        element_rows,
    })
}

/// Fills in what a linked program needs bound to it.
fn describe(
    program: &mut ShaderProgram,
    linked: &Linked,
    sources: &[&ShaderProgram],
) -> Result<()> {
    for uniforms in [
        &linked.fragment_uniforms,
        &linked.vertex_uniforms,
        &linked.geometry_uniforms,
        &linked.hull_uniforms,
        &linked.domain_uniforms,
    ] {
        if !uniforms.is_empty() {
            program.buffers.push(uniform_layout(LOOSE, uniforms)?);
        }
    }
    for (index, texture) in linked.textures.iter().enumerate() {
        let index = signed(u32::try_from(index).unwrap_or(u32::MAX))?;
        let dimension = match texture.shape {
            TextureShape::D2 => TEXTURE_2D,
            TextureShape::D3 => 3,
            TextureShape::Cube => 4,
            TextureShape::D2Array => TEXTURE_2D_ARRAY,
            TextureShape::CubeArray => 6,
        };
        program.bindings.push(ShaderBinding {
            name: texture.name.clone(),
            register: index,
            kind: ShaderBindingKind::Texture {
                dimension,
                sampler: index,
                multisampled: false,
            },
        });
    }
    let blocks = linked.blocks.iter().map(|block| match block {
        None => Ok(stereo_globals()),
        Some(block) => {
            let mut buffers = sources.iter().flat_map(|source| &source.buffers);
            let source = buffers
                .find(|buffer| buffer.name == block.name)
                .ok_or_else(|| Error::Malformed(format!("no buffer {}", block.name)))?;
            instanced(source)
        }
    });
    let arrays = linked
        .array_blocks
        .iter()
        .map(|block| uniform_layout(&block.name, &block.members));
    for (index, info) in blocks.chain(arrays).enumerate() {
        let info = info?;
        program.bindings.push(ShaderBinding {
            name: info.name.clone(),
            register: signed(u32::try_from(index).unwrap_or(u32::MAX))?,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
        program.buffers.push(info);
    }
    for (slot, name) in &linked.buffers {
        program.bindings.push(ShaderBinding {
            name: name.clone(),
            register: signed(*slot)?,
            kind: ShaderBindingKind::Other { kind: 2, value: 0 },
        });
    }
    Ok(())
}

/// Unity describes loose uniforms like a constant buffer. Its 16-byte row
/// stride for arrays also gives exactly the std140 layout of our array blocks.
fn uniform_layout(name: &str, uniforms: &[Uniform]) -> Result<ConstantBufferInfo> {
    let too_large = || Error::Unsupported("too many uniforms".into());
    let (mut parameters, mut end) = (Vec::new(), 0u32);
    for uniform in uniforms {
        let columns = u32::from(uniform.columns);
        let is_list = uniform.is_matrix || uniform.array_size > 0;
        let (align, size) = if is_list {
            let rows = if uniform.is_matrix { 4 } else { 1 };
            let size = uniform.array_size.max(1).checked_mul(16 * rows);
            (16, size.ok_or_else(too_large)?)
        } else {
            let align = match columns {
                1 => 4,
                2 => 8,
                _ => 16,
            };
            (align, 4 * columns)
        };
        let offset = end.checked_next_multiple_of(align).ok_or_else(too_large)?;
        end = offset.checked_add(size).ok_or_else(too_large)?;
        parameters.push(ShaderParameter {
            name: uniform.name.clone(),
            component: match uniform.name.as_str() {
                // Unity's own type for its only integer on Android.
                "unity_BaseInstanceID" => 5,
                _ => i32::from(uniform.scalar != Scalar::Float),
            },
            rows: if uniform.is_matrix { 4 } else { 1 },
            columns: columns as i32,
            is_matrix: uniform.is_matrix.into(),
            array_size: signed(uniform.array_size)?,
            offset: signed(offset)?,
        });
    }
    // The parsed form keeps vectors and matrices apart, so the order must not
    // depend on how they are mixed.
    parameters.sort_by_key(|parameter| parameter.is_matrix);
    Ok(ConstantBufferInfo {
        name: name.into(),
        size: signed(end)?,
        parameters,
        structs: Vec::new(),
    })
}

fn stereo_globals() -> ConstantBufferInfo {
    let parameter = |name: &str, columns, is_matrix: bool, offset| ShaderParameter {
        name: name.into(),
        component: 0,
        rows: if is_matrix { 4 } else { 1 },
        columns,
        is_matrix: is_matrix.into(),
        array_size: 2,
        offset,
    };
    let mut parameters = vec![
        parameter("unity_StereoWorldSpaceCameraPos", 3, false, 1024),
        parameter("unity_StereoScaleOffset", 4, false, 1056),
    ];
    let matrices = STEREO_MATRICES.iter().zip((0..).step_by(128));
    parameters.extend(matrices.map(|(name, offset)| parameter(name, 4, true, offset)));
    ConstantBufferInfo {
        name: STEREO_GLOBALS.into(),
        size: STEREO_GLOBALS_SIZE,
        parameters,
        structs: Vec::new(),
    }
}

/// A buffer with one structure for each instance. Unity declares two and lets
/// the player raise that.
fn instanced(source: &ConstantBufferInfo) -> Result<ConstantBufferInfo> {
    const DECLARED: i32 = 2;
    let structs: Vec<StructParameter> = source
        .structs
        .iter()
        .map(|item| StructParameter {
            array_size: DECLARED,
            ..item.clone()
        })
        .collect();
    let size = structs.iter().try_fold(0i32, |size, item| {
        size.checked_add(item.size.checked_mul(DECLARED)?)
    });
    Ok(ConstantBufferInfo {
        name: source.name.clone(),
        size: size.ok_or_else(|| Error::Unsupported("large instance buffer".into()))?,
        parameters: Vec::new(),
        structs,
    })
}

// The parsed form

pub fn fields(fields: Vec<(&str, Value)>) -> Value {
    let fields = fields.into_iter();
    Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
}

fn small(value: i32) -> Result<Value> {
    let value = i8::try_from(value);
    Ok(Value::I8(value.map_err(|_| {
        Error::Unsupported("large value in shader metadata".into())
    })?))
}

fn parameter_record(item: &ShaderParameter, names: &mut Names) -> Result<Value> {
    let is_matrix = item.is_matrix != 0;
    let (count, value) = if is_matrix {
        ("m_RowCount", item.rows)
    } else {
        ("m_Dim", item.columns)
    };
    Ok(fields(vec![
        ("m_NameIndex", Value::I32(names.index(&item.name)?)),
        ("m_Index", Value::I32(item.offset)),
        ("m_ArraySize", Value::I32(item.array_size)),
        ("m_Type", small(item.component)?),
        (count, small(value)?),
    ]))
}

fn parameter_records(
    items: &[ShaderParameter],
    matrices: bool,
    names: &mut Names,
) -> Result<Value> {
    let items = items
        .iter()
        .filter(|item| (item.is_matrix != 0) == matrices);
    let records = items.map(|item| parameter_record(item, names));
    Ok(Value::Array(records.collect::<Result<_>>()?))
}

/// Describes `program` as a `SerializedSubProgram`. The original record gives
/// the fields that this Unity version has. The blob index and hardware tier are
/// left for the caller.
pub fn record(
    original: &Value,
    program: &ShaderProgram,
    names: &mut Names,
    old_names: &BTreeMap<i64, String>,
) -> Result<Value> {
    let mut record = original.clone();
    let multiview = program.has_keyword(MULTIVIEW);
    for field in keyword_fields(original) {
        let is_global = *field != LOCAL_KEYWORDS;
        let mut indices = Vec::new();
        for index in original.field(field)?.as_array().unwrap_or_default() {
            let name = index.as_i64().and_then(|index| old_names.get(&index));
            let name = name.ok_or_else(|| Error::Malformed("unknown shader keyword".into()))?;
            indices.push(names.index(name)?);
        }
        if multiview && is_global {
            indices.push(names.index(MULTIVIEW)?);
        }
        let indices = indices.into_iter().map(|index| {
            let index = u16::try_from(index);
            index.map(Value::U16)
        });
        let indices: std::result::Result<_, _> = indices.collect();
        *record.field_mut(field)? =
            Value::Array(indices.map_err(|_| Error::Unsupported("too many shader names".into()))?);
    }
    *record.field_mut("m_Channels")? = fields(vec![
        ("m_Channels", Value::Array(Vec::new())),
        ("m_SourceMap", Value::I32(program.source_map)),
    ]);
    set_integer(record.field_mut("m_GpuProgramType")?, program.kind.into())?;

    let (mut textures, mut structured, mut bindings) = (Vec::new(), Vec::new(), Vec::new());
    for binding in &program.bindings {
        let name = ("m_NameIndex", Value::I32(names.index(&binding.name)?));
        let index = ("m_Index", Value::I32(binding.register));
        match binding.kind {
            ShaderBindingKind::Texture {
                dimension,
                sampler,
                multisampled,
            } => textures.push(fields(vec![
                name,
                index,
                ("m_SamplerIndex", Value::I32(sampler)),
                ("m_MultiSampled", Value::Bool(multisampled)),
                ("m_Dim", small(dimension)?),
            ])),
            ShaderBindingKind::ConstantBuffer(_) => bindings.push(fields(vec![name, index])),
            ShaderBindingKind::Other { .. } => structured.push(fields(vec![name, index])),
        }
    }
    let mut buffers = Vec::new();
    // The first has no name and is only in the compiled copy.
    for buffer in program
        .buffers
        .iter()
        .filter(|buffer| !buffer.name.is_empty())
    {
        let mut structs = Vec::new();
        for item in &buffer.structs {
            structs.push(fields(vec![
                ("m_NameIndex", Value::I32(names.index(&item.name)?)),
                ("m_Index", Value::I32(item.offset)),
                ("m_ArraySize", Value::I32(item.array_size)),
                ("m_StructSize", Value::I32(item.size)),
                (
                    "m_VectorMembers",
                    parameter_records(&item.members, false, names)?,
                ),
                (
                    "m_MatrixMembers",
                    parameter_records(&item.members, true, names)?,
                ),
            ]));
        }
        buffers.push(fields(vec![
            ("m_NameIndex", Value::I32(names.index(&buffer.name)?)),
            (
                "m_MatrixParams",
                parameter_records(&buffer.parameters, true, names)?,
            ),
            (
                "m_VectorParams",
                parameter_records(&buffer.parameters, false, names)?,
            ),
            ("m_StructParams", Value::Array(structs)),
            ("m_Size", Value::I32(buffer.size)),
        ]));
    }
    for (field, values) in [
        ("m_VectorParams", Vec::new()),
        ("m_MatrixParams", Vec::new()),
        ("m_TextureParams", textures),
        ("m_BufferParams", structured),
        ("m_ConstantBuffers", buffers),
        ("m_ConstantBufferBindings", bindings),
        ("m_UAVParams", Vec::new()),
        ("m_Samplers", Vec::new()),
    ] {
        *record.field_mut(field)? = Value::Array(values);
    }
    if multiview && let Some(requirements) = record.get_mut("m_ShaderRequirements") {
        let old = requirements.as_i64().unwrap_or(0);
        set_integer(requirements, old | MULTIVIEW_REQUIREMENTS)?;
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_reports_require_a_nonempty_program() {
        let mut program = variant(&[], &[]).program;
        let mut entries = vec![];
        assert_eq!(
            shader_report(&entries, BTreeSet::new()).0,
            Fidelity::Fallback
        );
        entries.push(ShaderEntry::Program(program.clone()));
        let (status, note) = shader_report(&entries, BTreeSet::new());
        assert_eq!(status, Fidelity::Fallback);
        assert!(note.contains("no executable program"));
        program.code = b"void main() {}".to_vec();
        entries.push(ShaderEntry::Program(program));
        assert_eq!(
            shader_report(&entries, BTreeSet::new()).0,
            Fidelity::Translated
        );
        assert_eq!(
            shader_report(&entries, BTreeSet::from([TESSELLATION_NOTE])).0,
            Fidelity::Fallback
        );
    }

    fn variant(words: &[&str], uniforms: &[(&str, &str)]) -> Variant {
        // Minimal player program header with no code, bindings or channels.
        let mut header = [0; 40];
        header[..4].copy_from_slice(&bundle_fairy_unity::PLAYER_BLOB_VERSION.to_le_bytes());
        let mut program = ShaderProgram::parse(&header).unwrap();
        program.keywords = words.iter().map(|word| word.to_string()).collect();
        for &(buffer, name) in uniforms {
            program.buffers.push(ConstantBufferInfo {
                name: buffer.into(),
                size: 16,
                parameters: vec![ShaderParameter {
                    name: name.into(),
                    component: 0,
                    rows: 1,
                    columns: 4,
                    is_matrix: 0,
                    array_size: 0,
                    offset: 0,
                }],
                structs: vec![],
            });
        }
        Variant {
            keywords: program.keywords.clone(),
            program,
            parsed: fields(vec![("m_ShaderHardwareTier", Value::I32(3))]),
            group: 0,
        }
    }

    #[test]
    fn array_blocks_roundtrip_after_stereo_with_std140_offsets() {
        let mut program = variant(&[], &[]).program;
        let field = |name: &str, columns, is_matrix, array_size| Uniform {
            name: name.into(),
            scalar: Scalar::Float,
            columns,
            is_matrix,
            array_size,
        };
        let linked = Linked {
            source: String::new(),
            vertex_uniforms: vec![],
            fragment_uniforms: vec![field("Scale", 1, false, 0)],
            hull_uniforms: vec![],
            domain_uniforms: vec![],
            geometry_uniforms: vec![],
            textures: vec![],
            blocks: vec![None],
            array_blocks: vec![glsl::ArrayBlock {
                name: "Packed".into(),
                members: vec![
                    field("Positions", 3, false, 192),
                    field("Transforms", 4, true, 32),
                ],
            }],
            buffers: vec![],
        };
        describe(&mut program, &linked, &[]).unwrap();
        // Unity 2021 stores the parameter table separately from the code.
        let metadata = ShaderParameters {
            bindings: program.bindings,
            buffers: program.buffers,
        };
        let parsed = ShaderParameters::parse(&metadata.write().unwrap()).unwrap();
        assert_eq!(parsed.bindings.len(), 2);
        assert_eq!(parsed.bindings[0].name, STEREO_GLOBALS);
        assert_eq!(
            parsed.bindings[1],
            ShaderBinding {
                name: "Packed".into(),
                register: 1,
                kind: ShaderBindingKind::ConstantBuffer(0),
            }
        );
        assert_eq!(parsed.buffers.len(), 3);
        assert_eq!(parsed.buffers[0].name, LOOSE);
        assert_eq!(parsed.buffers[0].parameters.len(), 1);
        assert_eq!(parsed.buffers[0].parameters[0].name, "Scale");
        let packed = &parsed.buffers[2];
        assert_eq!(packed.name, "Packed");
        assert_eq!(packed.size, 192 * 16 + 32 * 64);
        let positions = &packed.parameters[0];
        assert_eq!(positions.name, "Positions");
        assert_eq!(
            (positions.columns, positions.array_size, positions.offset),
            (3, 192, 0)
        );
        let transforms = &packed.parameters[1];
        assert_eq!(transforms.name, "Transforms");
        assert_eq!(
            (transforms.columns, transforms.rows, transforms.is_matrix),
            (4, 4, 1)
        );
        assert_eq!((transforms.array_size, transforms.offset), (32, 192 * 16));
    }

    #[test]
    fn shared_vertex_retains_fragment_choices_and_rejects_ambiguity() {
        let mut vertex = variant(&[], &[]);
        vertex.parsed = fields(vec![("m_KeywordIndices", Value::Array(vec![]))]);
        let vertices = [vertex];
        let mut fragments = [variant(&["A"], &[]), variant(&["B"], &[])];
        for (index, fragment) in fragments.iter_mut().enumerate() {
            fragment.parsed = fields(vec![(
                "m_KeywordIndices",
                Value::Array(vec![Value::U16(index as u16)]),
            )]);
        }
        assert!(fragment_keys(&vertices, &fragments).unwrap());
        assert_eq!(geometry::pair(&fragments, &vertices).unwrap(), [0, 0]);
        for fragment in &fragments {
            let linked = keyed_vertex(&vertices[0], fragment).unwrap();
            assert_eq!(linked.parsed, fragment.parsed);
            assert_eq!(linked.program.keywords, fragment.program.keywords);
            assert_eq!(
                matching(&linked, &fragments).unwrap().keywords,
                fragment.keywords
            );
        }
        assert!(vertices[0].keywords.is_empty());
        assert!(!fragment_keys(&fragments, &vertices).unwrap());
        fragments[1].group = 1;
        assert!(fragment_keys(&vertices, &fragments).is_err());
        fragments[1] = fragments[0].clone();
        assert!(fragment_keys(&vertices, &fragments).is_err());
    }

    #[test]
    fn geometry_keywords_follow_stage_coverage_within_one_group() {
        let vertex = |words: &[&str]| variant(words, &[]);
        let vertices = [
            vertex(&[]),
            vertex(&["FOG"]),
            vertex(&["FOG", "VERTEXLIGHT_ON"]),
            vertex(&["VERTEXLIGHT_ON"]),
        ];
        let mut stages = [vertex(&["FOG"]), vertex(&[])];
        assert_eq!(geometry::pair(&vertices, &stages).unwrap(), [1, 0, 0, 1]);
        assert!(geometry::pair(&vertices[..1], &stages).is_err());
        stages[0].group = 1;
        assert!(geometry::pair(&vertices, &stages).is_err());
        assert!(geometry::pair(&vertices, &[vertex(&[]), vertex(&[])]).is_err());
        assert!(geometry::pair(&vertices, &[vertex(&["FOG"])]).is_err());
    }

    #[test]
    fn stereo_defines_reuse_only_a_complete_compatible_mono_pair() {
        let mono = [variant(&["FOG"], &[("UnityPerFrame", "unity_MatrixVP")])];
        let mut pixels = [variant(&["FOG"], &[])];
        let words = ["FOG", "UNITY_STEREO_MULTIVIEW_ENABLED"];
        let mut v = variant(
            &words,
            &[
                (STEREO_GLOBALS, "unity_StereoMatrixVP"),
                ("OVR_multiview", "gl_ViewID"),
            ],
        );
        let f = variant(&words, &[]);
        assert!(authored_mono_pair(&v, &f, &mono, &pixels).is_some());
        assert!(authored_mono_pair(&v, &f, &mono, &[]).is_none());
        assert!(authored_mono_pair(&v, &f, &mono, &[variant(&[], &[])]).is_none());
        pixels[0].group = 1;
        assert!(authored_mono_pair(&v, &f, &mono, &pixels).is_none());
        pixels[0].group = 0;
        pixels[0]
            .program
            .bindings
            .push(texture("_Mask", 0, 2, false));
        assert!(authored_mono_pair(&v, &f, &mono, &pixels).is_none());
        pixels[0].program.bindings.clear();
        v.program.buffers.pop();
        assert!(authored_mono_pair(&v, &f, &mono, &pixels).is_none());
    }

    #[test]
    fn stereo_instancing_requires_the_exact_global_define_and_eye_matrix() {
        let mono = [variant(&[], &[("UnityPerFrame", "unity_MatrixVP")])];
        let pixels = [variant(&[], &[])];
        for (word, expected) in [
            ("UNITY_STEREO_INSTANCING_ENABLED", true),
            ("MY_STEREO_INSTANCING_ENABLED", false),
        ] {
            let mut v = variant(&[word], &[(STEREO_GLOBALS, "unity_StereoMatrixVP")]);
            let f = variant(&[word], &[]);
            assert_eq!(
                authored_mono_pair(&v, &f, &mono, &pixels).is_some(),
                expected
            );
            v.program.keywords.clear();
            assert!(authored_mono_pair(&v, &f, &mono, &pixels).is_none());
        }
    }

    fn texture(name: &str, register: i32, dimension: i32, multisampled: bool) -> ShaderBinding {
        ShaderBinding {
            name: name.into(),
            register,
            kind: ShaderBindingKind::Texture {
                dimension,
                sampler: register,
                multisampled,
            },
        }
    }

    #[test]
    fn camera_depth_requires_linked_2d_or_array_binding() {
        let mut program = variant(&[], &[]).program;
        program.bindings = vec![texture(CAMERA_DEPTH, 0, TEXTURE_2D, false)];
        assert!(!reads_camera_depth(&program));
        program.code = b"void main() {}".to_vec();
        assert!(reads_camera_depth(&program));
        program.bindings = vec![texture(CAMERA_DEPTH, 4, TEXTURE_2D_ARRAY, false)];
        assert!(reads_camera_depth(&program));
        program.bindings = vec![
            texture("_CameraDepthTextureCopy", 0, TEXTURE_2D, false),
            texture("_CameraDepthNormalsTexture", 1, TEXTURE_2D_ARRAY, false),
            texture(CAMERA_DEPTH, 2, 4, false),
            texture(CAMERA_DEPTH, 3, TEXTURE_2D, true),
            ShaderBinding {
                name: CAMERA_DEPTH.into(),
                register: 4,
                kind: ShaderBindingKind::ConstantBuffer(0),
            },
        ];
        assert!(!reads_camera_depth(&program));
    }

    #[test]
    fn camera_depth_excludes_named_grabs_and_local_properties() {
        let form = |name: &str| {
            let prop = fields(vec![("m_Name", Value::String(name.into()))]);
            let info = fields(vec![("m_Props", Value::Array(vec![prop]))]);
            fields(vec![("m_PropInfo", info)])
        };
        let mut grabs = BTreeSet::from(["_GrabTexture".into()]);
        assert!(camera_depth_is_global(&form("_MainTex"), &grabs));
        assert!(!camera_depth_is_global(&form(CAMERA_DEPTH), &grabs));
        grabs.insert(CAMERA_DEPTH.into());
        assert!(!camera_depth_is_global(&form("_MainTex"), &grabs));
    }

    #[test]
    fn camera_depth_replaces_source_tags_and_clears_material_overrides() {
        let text = |s: &str| Value::String(s.into());
        let ordinary = (text("RenderType"), text("Opaque"));
        let mut tags = Value::Map(vec![
            ordinary.clone(),
            (text(CAMERA_DEPTH_TAG), text("0")),
            (text(CAMERA_DEPTH_TAG), text("1")),
        ]);
        let mut other = tags.clone();
        assert!(set_camera_depth_tag(&mut tags, true));
        assert_eq!(
            tags,
            Value::Map(vec![ordinary.clone(), (text(CAMERA_DEPTH_TAG), text("1"))])
        );
        assert!(set_camera_depth_tag(&mut other, false));
        assert_eq!(other, Value::Map(vec![ordinary]));
        assert!(!set_camera_depth_tag(&mut other, false));
    }

    #[test]
    fn screen_evidence_follows_names_across_swapped_slots_only_for_matching_variant() {
        let mono = [
            texture("_MainTex", 0, 2, false),
            texture("_SprTex", 1, 2, false),
        ];
        let pair = [
            texture("_SprTex", 0, 2, false),
            texture("_MainTex", 1, 5, false),
        ];
        let mut stereo = StereoTextures::default();
        stereo.record(0, vec!["FX".into()], &pair);
        assert_eq!(
            stereo.screens(0, &["FX".into()], &mono),
            BTreeSet::from(["_MainTex"])
        );
        assert!(stereo.screens(0, &[], &mono).is_empty());
        assert!(stereo.screens(1, &["FX".into()], &mono).is_empty());
        stereo.record(0, vec!["FX".into()], &mono);
        assert!(stereo.screens(0, &["FX".into()], &mono).is_empty());
    }

    #[test]
    fn screen_evidence_requires_non_multisampled_2d_to_array_transition() {
        let mut stereo = StereoTextures::default();
        stereo.record(
            0,
            vec![],
            &[
                texture("_A", 0, 5, true),
                texture("_B", 1, 5, false),
                texture("_C", 2, 5, false),
                texture("_D", 3, 5, false),
            ],
        );
        let mono = [
            texture("_A", 0, 2, false),
            texture("_B", 1, 2, true),
            texture("_C", 2, 4, false),
            texture("_D", 3, 5, false),
        ];
        assert!(stereo.screens(0, &[], &mono).is_empty());
    }
}
