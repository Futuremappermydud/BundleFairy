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
mod depth;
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
/// GLES 3.1 with the Android extension pack, which has geometry shaders.
const GLES31_EXTENDED_PROGRAM: i32 = 2;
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

/// The most programs for one pass. The largest in the corpus has 64.
const MAX_LINKS: usize = 1 << 12;
/// The most comparisons to find them. That pass needs 200,000.
const MAX_COMPARISONS: usize = 1 << 24;

const TESSELLATION_NOTE: &str = "tessellation is evaluated at triangle corners, so displacement between vertices and patch culling are lost";
const GEOMETRY_NOTE: &str = "it has a geometry shader, which has not been checked on Quest";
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
const PROJECTIONS: [&str; 4] = [
    "glstate_matrix_projection",
    "unity_MatrixVP",
    "unity_StereoMatrixP",
    "unity_StereoMatrixVP",
];
/// The camera position of each eye, and what moves screen positions into the
/// half of an eye. Programs for single-pass stereo use these.
const SINGLE_PASS_VALUES: (&str, &str) =
    ("unity_StereoWorldSpaceCameraPos", "unity_StereoScaleOffset");

/// Converts each D3D11 shader. Returns local paths with ordinary draw
/// alternatives and those requiring direct point draws on BiRP.
pub fn convert_shaders(
    file: &mut SerializedFile,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
    mut defaults: Option<&mut crate::bump::BumpDefaults>,
    closed: Option<&bundle_fairy_unity::Bundle>,
    external_depth: &BTreeSet<String>,
) -> Result<(BTreeSet<i64>, BTreeSet<i64>)> {
    let depth_targets = if defaults.is_some() {
        depth::inspect(file, limits)
    } else {
        BTreeMap::new()
    };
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
        let depth = DepthInputs {
            targets: depth_targets.get(&object.path_id),
            globals: external_depth,
        };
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
            depth,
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
                depth,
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

/// How a shader with these notes is expected to look.
fn fidelity(notes: &BTreeSet<&str>) -> Fidelity {
    if notes.contains(TESSELLATION_NOTE) || notes.contains(GEOMETRY_NOTE) {
        Fidelity::Fallback
    } else {
        Fidelity::Translated
    }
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
        || fidelity(&notes) == Fidelity::Fallback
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

#[derive(Clone, Copy)]
struct DepthInputs<'a> {
    targets: Option<&'a BTreeSet<String>>,
    globals: &'a BTreeSet<String>,
}

fn convert_shader(
    shader: &mut Value,
    limits: &Limits,
    birp: bool,
    blit: Option<fullscreen::Mode>,
    defaults: &samplers::Defaults,
    groups: &BTreeMap<String, Vec<String>>,
    depth: DepthInputs<'_>,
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
    let mut depth_names = BTreeSet::new();
    if birp {
        depth_names.extend(depth.targets.into_iter().flatten().map(String::as_str));
        depth_names.extend(
            depth
                .globals
                .iter()
                .map(String::as_str)
                .chain([CAMERA_DEPTH])
                .filter(|name| is_global(form, &grabbed, name)),
        );
    }
    let global_depth = birp && is_global(form, &grabbed, CAMERA_DEPTH);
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
        depth_names,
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
                keep_programs(pass, D3D11_PROGRAMS)?;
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
fn is_global(form: &Value, grabbed: &BTreeSet<String>, name: &str) -> bool {
    !grabbed.contains(name)
        && form
            .get("m_PropInfo")
            .and_then(|info| info.get("m_Props"))
            .and_then(Value::as_array)
            .is_some_and(|props| {
                !props
                    .iter()
                    .any(|prop| prop.get("m_Name").and_then(Value::as_str) == Some(name))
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

/// One variant of a stage in the parsed form.
#[derive(Clone)]
pub struct Variant {
    /// Sorted, with local ones included.
    pub keywords: Vec<String>,
    pub program: ShaderProgram,
    pub parsed: Value,
    pub group: usize,
}

impl Variant {
    pub fn words(&self) -> &[String] {
        &self.keywords
    }
}

/// Which variants of a pass become the Quest ones.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    SingleEye,
    /// For shaders that were built without single-eye variants.
    SinglePass,
    /// The same, for programs that do not depend on the eye.
    Instanced,
}

impl Origin {
    fn keyword(self) -> Option<&'static str> {
        match self {
            Self::SingleEye => None,
            Self::SinglePass => Some(SINGLE_PASS),
            Self::Instanced => Some(INSTANCED),
        }
    }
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

struct Output<'a> {
    depth_names: BTreeSet<&'a str>,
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
        let has_geometry = !stage_variants(pass, "progGeometry")?.is_empty();
        let birp = self.defaults.is_some();
        if !has_geometry {
            self.point_only = false;
        } else if birp && integer(pass, "m_ProgramMask")? & geometry::GS_MASK == 0 {
            return Err(Error::Malformed(
                "geometry pass missing program mask bit".into(),
            ));
        }
        if has_geometry && birp {
            self.point_only &= integer(pass, "m_ProgramMask")? == 0x0e;
        }
        let old_names = names_by_index(pass)?;
        let empty = Value::Array(Vec::new());
        let form = player.map_or(&empty, |(form, _)| form);
        let vertices = self.variants(form, pass, "progVertex", Origin::SingleEye)?;
        let fragments = self.variants(form, pass, "progFragment", Origin::SingleEye)?;
        let (hulls, domains) = if tessellated {
            let hulls = self.variants(form, pass, "progHull", Origin::SingleEye)?;
            let domains = self.variants(form, pass, "progDomain", Origin::SingleEye)?;
            if hulls.is_empty() || domains.is_empty() {
                return Err(Error::Unsupported("incomplete tessellation pass".into()));
            }
            (hulls, domains)
        } else {
            (Vec::new(), Vec::new())
        };
        let geometries = self.variants(form, pass, "progGeometry", Origin::SingleEye)?;
        if has_geometry {
            self.notes.insert(GEOMETRY_NOTE);
        } else if tessellated {
            self.notes.insert(TESSELLATION_NOTE);
        }
        if vertices.is_empty()
            && fragments.is_empty()
            && stage_variants(pass, "progVertex")?.is_empty()
            && stage_variants(pass, "progFragment")?.is_empty()
        {
            return Ok(());
        }
        let (mut vertices, mut fragments) = (vertices, fragments);
        let mut origin = Origin::SingleEye;
        if player.is_some() && !tessellated && !has_geometry {
            for (other, note) in [
                (
                    Origin::SinglePass,
                    "from its single-pass stereo variants, as it has no single-eye ones",
                ),
                (
                    Origin::Instanced,
                    "from stereo-keyword variants with no stereo or instance inputs",
                ),
            ] {
                if vertices.is_empty() && fragments.is_empty() {
                    vertices = self.variants(form, pass, "progVertex", other)?;
                    fragments = self.variants(form, pass, "progFragment", other)?;
                    if !vertices.is_empty() || !fragments.is_empty() {
                        origin = other;
                        self.notes.insert(note);
                    }
                }
            }
        }
        if vertices.is_empty() || fragments.is_empty() {
            return Err(Error::Unsupported(
                "a pass without single-eye variants of both stages".into(),
            ));
        }

        // Image effects can use ordinary material names like _MainTex for
        // the eye buffer. Use the author's stereo variant as evidence, never the
        // name alone. Retain only the dimensions, not the second set of code.
        let mut stereo = StereoTextures::default();
        let mut stereo_vertex = StereoTextures::default();
        let mut stereo_geometry = StereoTextures::default();
        if origin == Origin::SingleEye {
            for (stage, hints) in [
                ("progFragment", &mut stereo),
                ("progVertex", &mut stereo_vertex),
                ("progGeometry", &mut stereo_geometry),
            ] {
                if !has_geometry && stage != "progFragment" {
                    continue;
                }
                for variant in self.variants(form, pass, stage, Origin::Instanced)? {
                    hints.record(variant.group, variant.keywords, &variant.program.bindings);
                }
            }
        }
        let stereo_hulls = if has_geometry && tessellated {
            self.variants(form, pass, "progHull", Origin::Instanced)?
        } else {
            Vec::new()
        };
        if fragment_keys(&vertices, &fragments)? {
            self.notes
                .insert("linked a shared vertex program for each fragment keyword set");
        }
        let mut names = Names::empty();
        let mut vertex_records = Records::default();
        let keyword = player.map(|(_, index)| *index);
        for variants in [&hulls, &domains] {
            if !only_in(variants, &vertices, Variant::words).is_empty() {
                return Err(Error::Unsupported(
                    "keywords that tessellation programs have and vertex programs lack".into(),
                ));
            }
        }
        if birp && has_geometry {
            geometry::validate_groups(&vertices, [&geometries, &fragments, &hulls, &domains])?;
        }
        let links = links(&vertices, &fragments, Variant::words)?;
        let linked_geometries = if has_geometry {
            let geometries =
                geometry_variants(&links, [&vertices, &fragments, &geometries], Variant::words)?;
            geometries.into_iter().map(Some).collect()
        } else {
            vec![None; links.len()]
        };
        for (link, geometry) in links.into_iter().zip(linked_geometries) {
            let extra = link.extra(Variant::words);
            let Link {
                vertex,
                fragment,
                donor,
            } = link;
            if has_geometry && birp && vertex.group != donor.group {
                return Err(Error::Unsupported("mixed geometry player groups".into()));
            }
            let mut parsed = vertex.parsed.clone();
            if !extra.is_empty() {
                add_keywords(&mut parsed, &donor.parsed, &extra, (form, pass))?;
            }
            let simple = origin == Origin::SingleEye && !tessellated && !has_geometry;
            let mobile = if simple && birp && vertex.keywords.iter().any(|k| k == SCREEN_SHADOWS) {
                shadows::pair(self, vertex, donor, &stereo)
            } else {
                None
            };
            let variants = if let Some(pair) = mobile {
                pair
            } else {
                let source = shadowless(vertex, &vertices)?;
                let geometry = match geometry {
                    Some(geometry) => Some(shadowless(geometry, &geometries)?),
                    None => None,
                };
                let keywords = vertex.keywords.iter().map(String::as_str);
                let mut wanted: BTreeSet<_> = keywords.chain(extra.iter().copied()).collect();
                if wanted.remove(SCREEN_SHADOWS) {
                    self.notes
                        .insert("shadows from the main light are left out");
                }
                let patch = if tessellated {
                    Some((
                        matching(&wanted, &hulls, Variant::words)?,
                        matching(&wanted, &domains, Variant::words)?,
                    ))
                } else {
                    None
                };
                let (source, fragment) = if simple
                    && let Some(pair) = authored_mono_pair(source, fragment, &vertices, &fragments)
                {
                    self.notes.insert("rebuilt authored Unity stereo variants from their matching single-eye pair");
                    pair
                } else {
                    (source, fragment)
                };
                let mut screens = stereo.screens(
                    fragment.group,
                    &fragment.keywords,
                    &fragment.program.bindings,
                );
                if let Some(gs) = geometry {
                    screens.extend(stereo_vertex.screens(
                        source.group,
                        &source.keywords,
                        &source.program.bindings,
                    ));
                    screens.extend(stereo_geometry.screens(
                        gs.group,
                        &gs.keywords,
                        &gs.program.bindings,
                    ));
                    if birp {
                        geometry::require(&mut parsed, vertex, gs, fragment, patch)?;
                    }
                }
                let authored_hull = patch.and_then(|(h, _)| {
                    let mut matching = stereo_hulls
                        .iter()
                        .filter(|other| other.group == h.group && other.keywords == h.keywords);
                    matching.next().filter(|_| matching.next().is_none())
                });
                let stages = Stages {
                    vertex: source,
                    patch,
                    geometry,
                    fragment,
                    authored_hull,
                };
                let mut translate = |mv| self.translate(stages, origin, mv, &screens);
                [translate(false)?, translate(true)?]
            };
            for (multiview, (mut program, notes)) in [false, true].into_iter().zip(variants) {
                program.keywords.clone_from(&vertex.program.keywords);
                if !extra.is_empty() {
                    add_words(&mut program.keywords, &donor.program.keywords, &extra);
                    if let (Some(local), Some(donor)) =
                        (&mut program.local_keywords, &donor.program.local_keywords)
                    {
                        add_words(local, donor, &extra);
                    }
                }
                set_multiview(&mut program, multiview);
                self.notes.extend(notes);
                self.push_variant(
                    &mut vertex_records,
                    (&parsed, vertex.group),
                    program,
                    &mut names,
                    &old_names,
                    keyword,
                )?;
            }
        }
        if has_geometry && birp && keyword.is_some() {
            geometry::expand_tiers(&mut vertex_records)?;
        }
        let mut written = vec![("progVertex", vertex_records)];
        // Their code is in the vertex programs. Unity 2021 has no entries for
        // hull, domain and geometry programs, and 2019 is taken to have empty
        // ones, as it has for pixel programs.
        let mut others = vec![("progFragment", &fragments)];
        if has_geometry && keyword.is_none() {
            others.extend([
                ("progHull", &hulls),
                ("progDomain", &domains),
                ("progGeometry", &geometries),
            ]);
            others.retain(|(_, variants)| !variants.is_empty());
        }
        for (stage, variants) in others {
            let mut records = Records::default();
            for variant in variants {
                let kind = match has_geometry {
                    true => GLES31_EXTENDED_PROGRAM,
                    false => gles_kind(&variant.program),
                };
                for multiview in [false, true] {
                    let mut empty = variant.program.with_code(kind, Vec::new());
                    set_multiview(&mut empty, multiview);
                    self.push_variant(
                        &mut records,
                        (&variant.parsed, variant.group),
                        empty,
                        &mut names,
                        &old_names,
                        keyword,
                    )?;
                }
            }
            written.push((stage, records));
        }
        let loses_tessellation = tessellated && !has_geometry;
        for (stage, records) in written {
            records.write(pass.field_mut(stage)?, loses_tessellation)?;
        }
        if loses_tessellation {
            let mask = pass.field_mut("m_ProgramMask")?;
            set_integer(mask, mask.as_i64().unwrap_or_default() & !PATCH_PROGRAMS)?;
        }
        if loses_tessellation || has_geometry && keyword.is_some() {
            for stage in ["progHull", "progDomain", "progGeometry"] {
                if let Some(stage) = pass.get_mut(stage) {
                    clear_stage(stage)?;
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
        origin: Origin,
    ) -> Result<Vec<Variant>> {
        let mut found = Vec::new();
        for variant in stage_variants(pass, stage)? {
            let mut parsed = variant.record.clone();
            let mut words = variant_keywords(form, pass, &parsed)?;
            let is_stereo = |word: &str| [SINGLE_PASS, INSTANCED, MULTIVIEW].contains(&word);
            let stereo = words.iter().map(String::as_str);
            if !stereo.filter(|word| is_stereo(word)).eq(origin.keyword()) {
                continue;
            }
            let mut program = self.source.resolve(pass, stage, &variant)?;
            if origin != Origin::SingleEye {
                // 2019 splits global and local keywords. Instancing is global.
                let indices = array_mut(parsed.field_mut(keyword_field(&parsed))?)?;
                let mut words = words.iter();
                indices.retain(|_| words.next().is_some_and(|word| !is_stereo(word)));
                program.keywords.retain(|word| !is_stereo(word));
            }
            words.retain(|word| !is_stereo(word));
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
        (original, group): (&Value, usize),
        mut program: ShaderProgram,
        names: &mut Names,
        old_names: &BTreeMap<i64, String>,
        keyword: Option<u16>,
    ) -> Result<()> {
        charge(&mut self.size, original, self.limits)?;
        // Player builds move the final texture bindings into a separate record.
        self.camera_depth |= reads_camera_depth(&program);
        if let Some(keyword) = keyword {
            let parsed = player_record(original, &program, keyword)?;
            let parameters = ShaderParameters {
                buffers: std::mem::take(&mut program.buffers),
                bindings: std::mem::take(&mut program.bindings),
            };
            let params = self.store(ShaderEntry::Parameters(parameters))?;
            let index = self.store(ShaderEntry::Program(program))?;
            records.player.push((group, parsed, index, params));
        } else {
            let parsed = record(original, &program, names, old_names)?;
            let index = self.store(ShaderEntry::Program(program))?;
            push_tiers(&mut records.legacy, parsed, index)?;
        }
        Ok(())
    }

    fn translate(
        &mut self,
        stages: Stages,
        origin: Origin,
        multiview: bool,
        screens: &BTreeSet<&str>,
    ) -> Result<(ShaderProgram, BTreeSet<&'static str>)> {
        let Stages {
            vertex,
            patch,
            geometry,
            fragment,
            authored_hull,
        } = stages;
        let mut notes = BTreeSet::new();
        let mut sources = vec![&vertex.program, &fragment.program];
        let mut translated = match (geometry, patch) {
            (Some(geometry), _) => {
                sources.extend(
                    patch
                        .iter()
                        .flat_map(|(hull, domain)| [&hull.program, &domain.program]),
                );
                sources.push(&geometry.program);
                let patch = match patch {
                    Some((hull, domain)) => {
                        Some((stage_input(&hull.program)?, stage_input(&domain.program)?))
                    }
                    None => None,
                };
                if self.defaults.is_some() {
                    let v = stage_input(&vertex.program)?;
                    ir::check_geometry_link(
                        patch.as_ref().map_or(&v, |(_, d)| d),
                        &stage_input(&geometry.program)?,
                        &stage_input(&fragment.program)?,
                    )?;
                }
                Translated::Pipeline(Box::new(ir::lower_pipeline(
                    &stage_input(&vertex.program)?,
                    patch.as_ref().map(|(hull, domain)| (hull, domain)),
                    &stage_input(&geometry.program)?,
                )?))
            }
            (None, Some((hull, domain))) => {
                sources.push(&domain.program);
                Translated::Vertex(Box::new(ir::lower_tessellation(
                    &stage_input(&vertex.program)?,
                    &stage_input(&hull.program)?,
                    &stage_input(&domain.program)?,
                )?))
            }
            (None, None) => {
                Translated::Vertex(Box::new(ir::lower(&stage_input(&vertex.program)?)?))
            }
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
        if let Translated::Pipeline(pipeline) = &translated
            && let ir::Layout::Geometry { input, .. } = pipeline.geometry.layout
        {
            self.point_only &= point_mesh::direct_input(patch.is_some(), input);
        }
        if multiview && let Translated::Pipeline(pipeline) = &mut translated {
            let authored = authored_hull.map(|h| stage_input(&h.program)).transpose()?;
            if ir::multiview_hull(pipeline, authored.as_ref(), &CAMERA)? {
                notes.insert("shared tessellation factors use the fixed camera index from the authored stereo hull");
            }
        }
        let mut modules = match &mut translated {
            Translated::Vertex(module) => vec![module.as_mut()],
            Translated::Pipeline(pipeline) => pipeline.modules().collect(),
        };
        modules.push(&mut fragment_module);
        for module in &mut modules {
            match origin {
                Origin::SingleEye => {}
                Origin::SinglePass => {
                    ir::from_single_pass(module, &CAMERA, SINGLE_PASS_VALUES, multiview)?;
                }
                Origin::Instanced => check_eye_independent(module)?,
            }
            ir::direct3d_clip_space(module, &PROJECTIONS, PROJECTION_PARAMETERS);
            // Stereo and mono keyword variants must generate the same noise.
            module.preserve_sine_hashes = self.defaults.is_some();
            if !self.depth_names.is_empty()
                && ir::adapt_camera_depth(module, |name| self.depth_names.contains(name))
            {
                notes.insert("adapted raw device depth consumers to reversed D3D depth");
            }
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
        if let (None, None, Some(defaults), [vertex, fragment]) =
            (geometry, patch, self.defaults, modules.as_mut_slice())
        {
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
        let (kind, linked) = match &translated {
            Translated::Vertex(module) => {
                let mut sources = sources.iter();
                let es31 =
                    patch.is_some() || sources.any(|program| SM5_PROGRAMS.contains(&program.kind));
                let options = Options { es31, multiview };
                let write = if notes.contains(samplers::EXCESS) {
                    glsl::write_for_packing
                } else {
                    glsl::write
                };
                let linked = write(module, &fragment_module, options)?;
                let kind = if linked.es31 {
                    GLES31_PROGRAM
                } else {
                    GLES3_PROGRAM
                };
                (kind, linked)
            }
            Translated::Pipeline(pipeline) => (
                GLES31_EXTENDED_PROGRAM,
                glsl::write_pipeline(pipeline, &fragment_module, multiview)?,
            ),
        };
        let code = program_code(&linked.source, self.defaults.is_some());
        let mut output = vertex.program.with_code(kind, code);
        // Unity's own value for Direct3D has extra bits, so work it out.
        output.source_map = channel_map(&vertex.program);
        describe(&mut output, &linked, &sources)?;
        Ok((output, notes))
    }
}

/// Each stage is a separate source at Unity's compile hook. Emit the
/// capability only for linked D3D11 -> GLES BiRP programs, after #version.
fn program_code(source: &str, birp: bool) -> Vec<u8> {
    const READY: &str = "#define BUNDLE_FAIRY_BIRP_READY 1\n";
    if !birp {
        return source.as_bytes().to_owned();
    }
    let mut code = Vec::with_capacity(source.len() + 2 * READY.len());
    for line in source.split_inclusive('\n') {
        code.extend_from_slice(line.as_bytes());
        if line.starts_with("#version ") {
            code.extend_from_slice(READY.as_bytes());
        }
    }
    code
}

/// The variants that go into one program.
#[derive(Clone, Copy)]
struct Stages<'a> {
    vertex: &'a Variant,
    authored_hull: Option<&'a Variant>,
    /// The hull and domain ones.
    patch: Option<(&'a Variant, &'a Variant)>,
    geometry: Option<&'a Variant>,
    fragment: &'a Variant,
}

/// What runs before the fragment stage.
enum Translated {
    Vertex(Box<ir::Module>),
    Pipeline(Box<ir::Pipeline>),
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
        clear_common(stage)
    }
}

/// Empties a stage whose code is in the vertex programs.
fn clear_stage(stage: &mut Value) -> Result<()> {
    for field in [
        "m_SubPrograms",
        "m_PlayerSubPrograms",
        "m_ParameterBlobIndices",
    ] {
        if let Some(array) = stage.get_mut(field) {
            array_mut(array)?.clear();
        }
    }
    match stage.get("m_CommonParameters") {
        Some(_) => clear_common(stage),
        None => Ok(()),
    }
}

/// Removes what all variants of a stage share. It uses the pass's old names.
fn clear_common(stage: &mut Value) -> Result<()> {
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
/// Accounts for the copies of a record before they are made. A small file can
/// make many programs repeat a long one.
fn charge(size: &mut u64, record: &Value, limits: &Limits) -> Result<()> {
    // Type trees have a maximum depth, so this does too.
    fn memory(value: &Value) -> u64 {
        let inside = match value {
            Value::String(bytes) | Value::Bytes(bytes) => bytes.len() as u64,
            Value::Array(items) => items.iter().map(memory).sum(),
            Value::Struct(fields) => fields.iter().map(|(_, value)| 16 + memory(value)).sum(),
            Value::Map(items) => items.iter().map(|(k, v)| memory(k) + memory(v)).sum(),
            Value::Pair(pair) => memory(&pair.0) + memory(&pair.1),
            _ => 0,
        };
        size_of::<Value>() as u64 + inside
    }
    *size = size.saturating_add(memory(record).saturating_mul(TIERS as u64));
    limits.check_unpacked(*size)
}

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

/// The variant itself, or the one like it without shadows from the main light.
fn shadowless<'a>(variant: &'a Variant, variants: &'a [Variant]) -> Result<&'a Variant> {
    match variant.keywords.iter().any(|word| word == SCREEN_SHADOWS) {
        true => without_shadows(variant, variants),
        false => Ok(variant),
    }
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

/// One program for Quest, which holds both stages.
struct Link<'a, T> {
    vertex: &'a T,
    fragment: &'a T,
    /// The variant that Direct3D would use, which may have screen shadows.
    donor: &'a T,
}

impl<'a, T> Link<'a, T> {
    /// The keywords of `donor` that the vertex variant lacks.
    fn extra(&self, words: fn(&T) -> &[String]) -> Vec<&'a str> {
        let known: BTreeSet<_> = words(self.vertex).iter().collect();
        let extra = words(self.donor).iter().filter(|w| !known.contains(w));
        extra.map(String::as_str).collect()
    }
}

/// Pairs the variants of both stages.
///
/// Direct3D picks a variant for each stage by itself, so Unity leaves out the
/// keywords that a stage does not use. A Quest program holds both stages. So, as
/// Unity does there, this links each two variants that Direct3D would use
/// together for some keywords.
fn links<'a, T>(
    vertices: &'a [T],
    fragments: &'a [T],
    words: fn(&T) -> &[String],
) -> Result<Vec<Link<'a, T>>> {
    let too_many = || Error::Unsupported("too many shader variants".into());
    let refuse = |stage, variant| {
        let keywords = words(variant).join(" ");
        Error::Unsupported(format!("no {stage} variant for [{keywords}]"))
    };
    let pairs = vertices.len().saturating_mul(fragments.len());
    if pairs.saturating_mul(vertices.len() + fragments.len()) > MAX_COMPARISONS {
        return Err(too_many());
    }
    // If two have the same keywords, the last one counts.
    let donors: BTreeMap<_, _> = fragments.iter().map(|item| (words(item), item)).collect();
    let mut lost: BTreeSet<_> = donors.keys().copied().collect();
    let mut links = Vec::new();
    for vertex in vertices {
        // In the order of the keywords that each adds.
        let mut found = BTreeMap::new();
        for (&keywords, &donor) in &donors {
            let both = words(vertex).iter().chain(keywords);
            let mut both: BTreeSet<_> = both.map(String::as_str).collect();
            if !is_used(vertex, &both, vertices, words) || !is_used(donor, &both, fragments, words)
            {
                continue;
            }
            lost.remove(keywords);
            let fragment = if both.remove(SCREEN_SHADOWS) {
                matching(&both, fragments, words)?
            } else {
                donor
            };
            let link = Link {
                vertex,
                fragment,
                donor,
            };
            found.insert(link.extra(words), link);
        }
        if found.is_empty() {
            return Err(refuse("fragment", vertex));
        }
        links.extend(found.into_values());
        if links.len() > MAX_LINKS {
            return Err(too_many());
        }
    }
    match lost.first().and_then(|keywords| donors.get(keywords)) {
        Some(fragment) => Err(refuse("vertex", fragment)),
        None => Ok(links),
    }
}

/// The geometry variant of each link, out of the vertex, fragment and geometry
/// variants.
///
/// Links are only made for what the vertex and fragment stages tell apart. If a
/// geometry stage tells more apart, something would be lost.
fn geometry_variants<'a, T>(
    links: &[Link<T>],
    [vertices, fragments, geometries]: [&'a [T]; 3],
    words: fn(&T) -> &[String],
) -> Result<Vec<&'a T>> {
    let all = vertices.len() + fragments.len() + geometries.len();
    let pairs = links.len().saturating_mul(geometries.len());
    if pairs.saturating_mul(all) > MAX_COMPARISONS {
        return Err(Error::Unsupported("too many shader variants".into()));
    }
    let find = |link: &Link<T>| {
        let both = words(link.vertex).iter().chain(words(link.donor));
        let both: BTreeSet<_> = both.map(String::as_str).collect();
        let mut found = None;
        for geometry in geometries {
            let mut wanted = both.clone();
            wanted.extend(words(geometry).iter().map(String::as_str));
            if !is_used(geometry, &wanted, geometries, words)
                || !is_used(link.vertex, &wanted, vertices, words)
                || !is_used(link.donor, &wanted, fragments, words)
            {
                continue;
            }
            if wanted.len() > both.len() {
                return Err(Error::Unsupported(
                    "keywords that only geometry programs tell apart".into(),
                ));
            }
            found = Some(geometry);
        }
        found.ok_or_else(|| {
            let keywords: Vec<_> = both.iter().copied().collect();
            let keywords = keywords.join(" ");
            Error::Unsupported(format!("no geometry variant for [{keywords}]"))
        })
    };
    links.iter().map(find).collect()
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

/// Whether Direct3D would use this variant for `wanted`, which has all of its
/// keywords. That is not clear if another one fits just as well.
fn is_used<T>(
    variant: &T,
    wanted: &BTreeSet<&str>,
    variants: &[T],
    words: fn(&T) -> &[String],
) -> bool {
    let own = words(variant);
    variants.iter().map(words).all(|other| {
        other.len() < own.len()
            || other == own
            || !other.iter().all(|word| wanted.contains(word.as_str()))
    })
}

/// The keywords that `variants` have and none of `others` do.
pub fn only_in<'a, T>(
    variants: &'a [T],
    others: &[T],
    words: fn(&T) -> &[String],
) -> BTreeSet<&'a str> {
    let known: BTreeSet<_> = others.iter().flat_map(words).collect();
    let all = variants.iter().flat_map(words);
    all.filter(|word| !known.contains(word))
        .map(String::as_str)
        .collect()
}

/// Adds the ones of `donor` that are in `extra`.
fn add_words(words: &mut Vec<String>, donor: &[String], extra: &[&str]) {
    let added = donor.iter().filter(|word| extra.contains(&word.as_str()));
    words.extend(added.cloned());
    words.sort_unstable();
}

/// Lists the keywords `extra` in a vertex record, as the fragment record `donor`
/// does.
fn add_keywords(
    record: &mut Value,
    donor: &Value,
    extra: &[&str],
    (form, pass): (&Value, &Value),
) -> Result<()> {
    let mut words = variant_keywords(form, pass, donor)?.into_iter();
    for field in keyword_fields(donor) {
        let donor = donor.field(field)?.as_array().unwrap_or_default();
        let added = donor.iter().zip(words.by_ref());
        let added = added.filter(|(_, word)| extra.contains(&word.as_str()));
        let indices = array_mut(record.field_mut(field)?)?;
        indices.extend(added.map(|(index, _)| index.clone()));
        indices.sort_by_key(Value::as_u64);
    }
    Ok(())
}

/// The variant of another stage that Direct3D would use with these keywords.
/// Some, such as `VERTEXLIGHT_ON`, only exist for vertex programs.
fn matching<'a, T>(
    wanted: &BTreeSet<&str>,
    variants: &'a [T],
    words: fn(&T) -> &[String],
) -> Result<&'a T> {
    variants
        .iter()
        .filter(|variant| {
            let mut keywords = words(variant).iter();
            keywords.all(|keyword| wanted.contains(keyword.as_str()))
        })
        .max_by_key(|variant| words(variant).len())
        .ok_or_else(|| {
            let keywords: Vec<_> = wanted.iter().copied().collect();
            let keywords = keywords.join(" ");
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
    // Unity's order.
    let first = [&linked.fragment_uniforms, &linked.vertex_uniforms];
    for uniforms in first.into_iter().chain(&linked.other_uniforms) {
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

    mod passes;

    /// Links variants given as keywords, and shows each program as
    /// `vertex+extra>fragment`.
    fn linked(vertices: &[&str], fragments: &[&str]) -> Result<Vec<String>> {
        let variants = |list: &[&str]| -> Vec<Vec<String>> {
            let words = |text: &&str| text.split_whitespace().map(str::to_owned).collect();
            list.iter().map(words).collect()
        };
        let (vertices, fragments) = (variants(vertices), variants(fragments));
        let links = links(&vertices, &fragments, Vec::as_slice)?;
        let show = |link: &Link<Vec<String>>| {
            let (vertex, fragment) = (link.vertex.join(" "), link.fragment.join(" "));
            format!(
                "{vertex}+{}>{fragment}",
                link.extra(Vec::as_slice).join(" ")
            )
        };
        Ok(links.iter().map(show).collect())
    }

    #[test]
    fn links_each_vertex_variant_with_its_fragment_variant() {
        let links = linked(&["", "A", "A V", "V"], &["", "A"]).unwrap();
        assert_eq!(links, ["+>", "A+>A", "A V+>A", "V+>"]);
        let error = linked(&["A", "B"], &["A"]).unwrap_err().to_string();
        assert!(error.contains("no fragment variant for [B]"), "{error}");
    }

    /// Unity gives Quest a program for each of these too. On PC it leaves the
    /// keyword out of the vertex stage, as in `Particles/Standard Unlit`.
    #[test]
    fn links_keywords_that_only_the_fragment_stage_has() {
        let links = linked(&["", "A"], &["", "F", "A", "A F"]).unwrap();
        assert_eq!(links, ["+>", "+F>F", "A+>A", "A+F>A F"]);
        // One of the two is always on.
        assert_eq!(linked(&[""], &["F", "G"]).unwrap(), ["+F>F", "+G>G"]);
        // `F` does nothing without `A`, so it needs no program there.
        let links = linked(&["", "A"], &["", "A F"]).unwrap();
        assert_eq!(links, ["+>", "A+>", "A+F>A F"]);
    }

    #[test]
    fn no_fragment_variant_is_lost() {
        // The vertex stage only tells `A` and `B` apart from the rest together.
        let links = linked(&["", "A B"], &["", "A", "B", "A B"]).unwrap();
        assert_eq!(links, ["+>", "+A>A", "+B>B", "A B+>A B"]);
        // Two vertex variants fit `A B` equally well, so it is not clear which
        // one Direct3D would use.
        let error = linked(&["", "A", "B"], &["", "A", "B", "A B"]);
        let error = error.unwrap_err().to_string();
        assert!(error.contains("no vertex variant for [A B]"), "{error}");
    }

    #[test]
    fn refuses_too_many_combinations_before_making_them() {
        // Unity's largest pass in the corpus has 64 by 32.
        let words = |count: usize| (0..count).map(|n| format!("K{n}")).collect::<Vec<_>>();
        let (vertices, fragments) = (words(300), words(300));
        let list = |words: &'static [String]| words.iter().map(String::as_str).collect::<Vec<_>>();
        let error = linked(&list(vertices.leak()), &list(fragments.leak()));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("too many shader variants"), "{error}");
    }

    #[test]
    fn counts_records_before_copying_them() {
        let keywords = Value::Array(vec![Value::U16(1); 1000]);
        let record = fields(vec![("m_KeywordIndices", keywords)]);
        let limits = Limits {
            max_unpacked_bytes: 100_000,
            ..Limits::default()
        };
        let mut size = 0;
        charge(&mut size, &record, &limits).unwrap();
        let result = charge(&mut size, &record, &limits);
        assert!(matches!(result, Err(Error::LimitExceeded(_))), "{size}");
    }

    #[test]
    fn records_extra_keywords_as_the_fragment_variant_has_them() {
        let indices = |list: &[u16]| Value::Array(list.iter().copied().map(Value::U16).collect());
        let names = [("A", 1), ("F", 5), ("G", 6)];
        let names = names.map(|(name, index)| (Value::String(name.into()), Value::I32(index)));
        let pass = fields(vec![("m_NameIndices", Value::Map(names.into()))]);
        let record = |global: &[u16], local: &[u16]| {
            fields(vec![
                ("m_GlobalKeywordIndices", indices(global)),
                (LOCAL_KEYWORDS, indices(local)),
            ])
        };
        let mut found = record(&[1], &[]);
        let form = Value::Array(Vec::new());
        add_keywords(&mut found, &record(&[1], &[5, 6]), &["F"], (&form, &pass)).unwrap();
        assert_eq!(found, record(&[1], &[5]));

        // Unity 2021 numbers them for the whole shader and has one list.
        let words = ["F", "A", "G"].map(|word| Value::String(word.into()));
        let form = fields(vec![("m_KeywordNames", Value::Array(words.into()))]);
        let record = |list: &[u16]| fields(vec![("m_KeywordIndices", indices(list))]);
        let mut found = record(&[1]);
        add_keywords(&mut found, &record(&[0, 1, 2]), &["F"], (&form, &pass)).unwrap();
        assert_eq!(found, record(&[0, 1]));
    }

    #[test]
    fn finds_keywords_that_only_one_stage_has() {
        let variants = |words: &[&str]| vec![words.iter().map(|word| (*word).into()).collect()];
        let (vertex, domain): (Vec<Vec<String>>, _) = (variants(&["A"]), variants(&["A", "D"]));
        let only = only_in(&domain, &vertex, Vec::as_slice);
        assert_eq!(only, BTreeSet::from(["D"]));
    }

    #[test]
    fn leaves_out_screen_shadows() {
        let shadows = format!("A {SCREEN_SHADOWS}");
        let links = linked(&["A", &shadows], &["A", &shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("{shadows}+>A")]);
        let links = linked(&["A"], &["A", &shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("A+{SCREEN_SHADOWS}>A")]);
    }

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
            es31: false,
            source: String::new(),
            vertex_uniforms: vec![],
            fragment_uniforms: vec![field("Scale", 1, false, 0)],
            other_uniforms: vec![],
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
        let vertices = [variant(&[], &[])];
        let mut fragments = [variant(&["A"], &[]), variant(&["B"], &[])];
        assert!(fragment_keys(&vertices, &fragments).unwrap());
        let pairs = links(&vertices, &fragments, Variant::words).unwrap();
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].extra(Variant::words), ["A"]);
        assert_eq!(pairs[1].extra(Variant::words), ["B"]);
        assert!(vertices[0].keywords.is_empty());
        assert!(!fragment_keys(&fragments, &vertices).unwrap());
        fragments[1].group = 1;
        assert!(fragment_keys(&vertices, &fragments).is_err());
        fragments[1] = fragments[0].clone();
        assert!(fragment_keys(&vertices, &fragments).is_err());
    }

    #[test]
    fn geometry_links_use_only_unambiguous_variants_in_the_same_group() {
        let v = [variant(&[], &[])];
        let mut g = [variant(&[], &[]), variant(&["FOG"], &[])];
        assert!(geometry::validate_groups(&v, [&g, &v, &[], &[]]).is_ok());
        g[1].group = 1;
        assert!(geometry::validate_groups(&v, [&g, &v, &[], &[]]).is_err());
        g[1] = g[0].clone();
        assert!(geometry::validate_groups(&v, [&g, &v, &[], &[]]).is_err());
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
    fn ready_contract_is_scoped_to_each_birp_stage() {
        let input =
            "#ifdef VERTEX\n#version 310 es\n#endif\n#ifdef FRAGMENT\n#version 310 es\n#endif\n";
        assert_eq!(program_code(input, false), input.as_bytes());
        let code = String::from_utf8(program_code(input, true)).unwrap();
        assert_eq!(
            code.matches("#version 310 es\n#define BUNDLE_FAIRY_BIRP_READY 1\n")
                .count(),
            2
        );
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
        assert!(is_global(&form("_MainTex"), &grabs, "_SecondaryZ"));
        assert!(!is_global(&form("_SecondaryZ"), &grabs, "_SecondaryZ"));
        assert!(is_global(&form("_MainTex"), &grabs, CAMERA_DEPTH));
        assert!(!is_global(&form(CAMERA_DEPTH), &grabs, CAMERA_DEPTH));
        grabs.insert(CAMERA_DEPTH.into());
        assert!(!is_global(&form("_MainTex"), &grabs, CAMERA_DEPTH));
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
