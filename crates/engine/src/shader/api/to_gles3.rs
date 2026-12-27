//! Turns D3D11 shaders into GLSL ES ones with multiview variants, for Quest.
//!
//! The output has the shape Unity 2019.3 gives the same shaders on Android. Each
//! vertex entry holds the text of a whole program, and fragment entries are
//! empty. See `docs/shaders.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};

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

use crate::shader::object::*;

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
pub(crate) const PROJECTIONS: [&str; 4] = [
    "glstate_matrix_projection",
    "unity_MatrixVP",
    "unity_StereoMatrixP",
    "unity_StereoMatrixVP",
];
/// The camera position of each eye, and what moves screen positions into the
/// half of an eye. Programs for single-pass stereo use these.
const SINGLE_PASS_VALUES: (&str, &str) =
    ("unity_StereoWorldSpaceCameraPos", "unity_StereoScaleOffset");

/// Converts every D3D11 shader in `file`.
pub fn convert_shaders(
    file: &mut SerializedFile,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
) -> Result<()> {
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
        let notes = convert_shader(&mut shader, limits).map_err(|error| in_shader(&name, error))?;
        file.replace_object(object.path_id, &shader)?;
        let mut note = String::from("from its Direct3D 11 variants");
        let fidelity = fidelity(&notes);
        for extra in notes {
            note.push_str("; ");
            note.push_str(extra);
        }
        entries.push(ReportEntry {
            kind: "shader".into(),
            name,
            fidelity,
            note: Some(note),
        });
    }
    Ok(())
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

/// Returns notes for the report.
fn convert_shader(shader: &mut Value, limits: &Limits) -> Result<BTreeSet<&'static str>> {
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
    let source = Blob::read_player(shader, D3D11, limits)?;
    let keyword_form = match form.get("m_KeywordNames") {
        Some(_) => {
            let form = shader.field_mut("m_ParsedForm")?;
            let index = register_keyword(form, MULTIVIEW)?;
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
        source: &source,
        grabbed: &grabbed,
        programs: Vec::new(),
        known: HashMap::new(),
        notes: BTreeSet::new(),
        limits,
        size: 0,
    };
    let multiple = shader
        .field("platforms")?
        .as_array()
        .is_some_and(|values| values.len() > 1);
    let form = shader.field_mut("m_ParsedForm")?;
    for sub_shader in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub_shader.field_mut("m_Passes")?)? {
            if multiple {
                keep_programs(pass, D3D11_PROGRAMS)?;
            }
            output.pass(pass, keyword_form.as_ref())?;
        }
    }
    let Output {
        programs, notes, ..
    } = output;
    let segmented = source.programs.segmented;
    let mut blob = source;
    blob.programs = ShaderPrograms {
        programs,
        segmented,
    };
    blob.write_only(shader, GLES3)?;
    Ok(notes)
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

struct Output<'a> {
    source: &'a PlayerBlob,
    grabbed: &'a BTreeSet<String>,
    programs: Vec<ShaderEntry>,
    /// Programs already stored, by content.
    known: HashMap<Vec<u8>, usize>,
    notes: BTreeSet<&'static str>,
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
        // OpenGL ES has these, but not together with multiview.
        let has_geometry = !stage_variants(pass, "progGeometry")?.is_empty();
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
        let links = links(&vertices, &fragments, Variant::words)?;
        let linked_geometries = if has_geometry {
            let geometries =
                geometry_variants(&links, [&vertices, &fragments, &geometries], Variant::words)?;
            geometries.into_iter().map(Some).collect()
        } else {
            vec![None; links.len()]
        };
        // Many variants differ in nothing but their keywords.
        let mut translated = HashMap::new();
        for (link, geometry) in links.into_iter().zip(linked_geometries) {
            let extra = link.extra(Variant::words);
            let Link {
                vertex,
                fragment,
                donor,
            } = link;
            let mut parsed = vertex.parsed.clone();
            if !extra.is_empty() {
                add_keywords(&mut parsed, &donor.parsed, &extra, (form, pass))?;
            }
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
            let stages = Stages {
                vertex: source,
                patch,
                geometry,
                fragment,
            };
            for multiview in [false, true] {
                let (program, notes) = match translated.entry((stages.contents(), multiview)) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => new.insert(self.translate(stages, origin, multiview)?),
                };
                let mut program = program.clone();
                program.keywords.clone_from(&vertex.program.keywords);
                program
                    .local_keywords
                    .clone_from(&source.program.local_keywords);
                if !extra.is_empty() {
                    add_words(&mut program.keywords, &donor.program.keywords, &extra);
                    if let (Some(local), Some(donor)) =
                        (&mut program.local_keywords, &donor.program.local_keywords)
                    {
                        add_words(local, donor, &extra);
                    }
                }
                set_multiview(&mut program, multiview);
                self.notes.extend(notes.iter());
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
            allow_keyword(pass, index)?;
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
                let indices = array_mut(parsed.field_mut("m_KeywordIndices")?)?;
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
        &self,
        stages: Stages,
        origin: Origin,
        multiview: bool,
    ) -> Result<(ShaderProgram, BTreeSet<&'static str>)> {
        let Stages {
            vertex,
            patch,
            geometry,
            fragment,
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
        let is_screen = |name: &str| is_screen_texture(name, self.grabbed, false);
        let mut fragment_module = ir::lower(&stage_input(&fragment.program)?)?;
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
        }
        let is_grabbed = |name: &str| self.grabbed.contains(name);
        if modules
            .iter()
            .any(|module| module.textures.iter().any(|item| is_grabbed(&item.name)))
        {
            notes.insert("it distorts what is behind it, which has not been checked on Quest");
        }
        if multiview {
            for module in &mut modules {
                ir::multiview(module, &CAMERA, is_screen)?;
            }
        }
        let (kind, linked) = match &translated {
            Translated::Vertex(module) => {
                let mut sources = sources.iter();
                let es31 =
                    patch.is_some() || sources.any(|program| SM5_PROGRAMS.contains(&program.kind));
                let options = Options { es31, multiview };
                let kind = if es31 { GLES31_PROGRAM } else { GLES3_PROGRAM };
                (kind, glsl::write(module, &fragment_module, options)?)
            }
            Translated::Pipeline(pipeline) => (
                GLES31_EXTENDED_PROGRAM,
                glsl::write_pipeline(pipeline, &fragment_module, multiview)?,
            ),
        };
        let code = linked.source.clone().into_bytes();
        let mut output = vertex.program.with_code(kind, code);
        // Unity's own value for Direct3D has extra bits, so work it out.
        output.source_map = vertex
            .program
            .channels
            .iter()
            .filter_map(|[source, _]| 1i32.checked_shl(u32::try_from(*source).ok()?))
            .fold(0, |map, bit| map | bit);
        describe(&mut output, &linked, &sources)?;
        Ok((output, notes))
    }
}

/// The variants that go into one program.
#[derive(Clone, Copy)]
struct Stages<'a> {
    vertex: &'a Variant,
    /// The hull and domain ones.
    patch: Option<(&'a Variant, &'a Variant)>,
    geometry: Option<&'a Variant>,
    fragment: &'a Variant,
}

/// Everything in a program that its translation depends on, so not its
/// keywords.
type Contents<'a> = (
    [i32; 2],
    &'a [u8],
    &'a [[i32; 2]],
    &'a [ConstantBufferInfo],
    &'a [ShaderBinding],
);

impl<'a> Stages<'a> {
    fn contents(self) -> [Option<Contents<'a>>; 5] {
        let (hull, domain) = self.patch.unzip();
        [
            Some(self.vertex),
            hull,
            domain,
            self.geometry,
            Some(self.fragment),
        ]
        .map(|variant| {
            let program = &variant?.program;
            Some((
                [program.version, program.kind],
                program.code.as_slice(),
                program.channels.as_slice(),
                program.buffers.as_slice(),
                program.bindings.as_slice(),
            ))
        })
    }
}

/// What runs before the fragment stage.
enum Translated {
    Vertex(Box<ir::Module>),
    Pipeline(Box<ir::Pipeline>),
}

/// The variants of a stage, for either generation of the format.
#[derive(Default)]
pub struct Records {
    pub legacy: Vec<Value>,
    /// The group, the record, and the entries of its program and parameters.
    pub player: Vec<(usize, Value, usize, usize)>,
}

impl Records {
    pub fn write(self, stage: &mut Value, tessellated: bool) -> Result<()> {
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
        // Unity leaves out the groups of a stage that has no variants.
        let known = array_mut(stage.field_mut("m_PlayerSubPrograms")?)?.len();
        let used = self
            .player
            .iter()
            .map(|(group, ..)| group.saturating_add(1));
        let count = used.fold(known, usize::max);
        let (mut records, mut indices) = (vec![Vec::new(); count], vec![Vec::new(); count]);
        for (group, mut record, index, params) in self.player {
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
pub fn clear_stage(stage: &mut Value) -> Result<()> {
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
        insert_keyword(array_mut(record.field_mut("m_KeywordIndices")?)?, keyword);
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
pub(crate) fn stage_input(program: &ShaderProgram) -> Result<StageInput<'_>> {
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
            program.buffers.push(loose_uniforms(uniforms)?);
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
    for (index, block) in linked.blocks.iter().enumerate() {
        let info = match block {
            None => stereo_globals(),
            Some(block) => {
                let mut buffers = sources.iter().flat_map(|source| &source.buffers);
                let source = buffers
                    .find(|buffer| buffer.name == block.name)
                    .ok_or_else(|| Error::Malformed(format!("no buffer {}", block.name)))?;
                instanced(source)?
            }
        };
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

/// Lays out the uniforms of one stage as Unity does: like a constant buffer,
/// although OpenGL binds each by name.
fn loose_uniforms(uniforms: &[Uniform]) -> Result<ConstantBufferInfo> {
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
        name: LOOSE.into(),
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
}
