//! Turns D3D11 shaders into GLSL ES ones with multiview variants, for Quest.
//!
//! The output has the shape Unity 2019.3 gives the same shaders on Android. Each
//! vertex entry holds the text of a whole program, and fragment entries are
//! empty. See `docs/shaders.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_shader::{
    glsl::{self, Options},
    ir::{self, CameraNames, TextureShape},
};
use bundle_fairy_unity::{
    SerializedFile, ShaderEntry, ShaderParameters, ShaderProgram, ShaderPrograms, Value,
};

use super::*;

mod links;
mod metadata;
mod screens;

use links::*;
use metadata::describe;
use screens::InstancedArrays;

/// Program types.
/// GLES 3.1 with the Android extension pack, which has geometry shaders.
const GLES31_EXTENDED_PROGRAM: i32 = 2;
const GLES31_PROGRAM: i32 = 3;
const GLES3_PROGRAM: i32 = 4;
const SM5_PROGRAMS: [i32; 2] = [16, 18];

/// Unity stores every Android variant once for each of its hardware tiers.
const TIERS: i64 = 3;

const TESSELLATION_NOTE: &str = "tessellation is evaluated at triangle corners, so displacement between vertices and patch culling are lost";
const NO_PROGRAMS: &str = "has no programs";
const SCREENS_NOTE: &str = "its instanced variants say which textures hold an image for each eye";
const GEOMETRY_NOTE: &str = "it has a geometry shader, which has not been checked on Quest";
/// Stereo modes of Unity's post-processing package. Its script turns them on, and
/// has none for multiview.
const POST_PROCESSING_STEREO: [&str; 2] = ["STEREO_INSTANCING_ENABLED", "STEREO_DOUBLEWIDE_TARGET"];
const POST_PROCESSING_NOTE: &str = "variants for the post-processing package's own stereo modes, which Quest does not have, are left out";
const UNCLEAR_NOTE: &str = "for some keywords several pixel variants fit equally well, and Unity may draw with another one than this uses";
/// The bits of the hull and domain stages in a pass's `m_ProgramMask`.
const PATCH_PROGRAMS: i64 = 0x30;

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
        let mut notes =
            convert_shader(&mut shader, limits).map_err(|error| in_shader(&name, error))?;
        file.replace_object(object.path_id, &shader)?;
        let fidelity = fidelity(&notes);
        let start = notes.take(NO_PROGRAMS);
        let mut note = String::from(start.unwrap_or("from its Direct3D 11 variants"));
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
    } else if notes.contains(NO_PROGRAMS) {
        // It draws nothing on a PC either.
        Fidelity::Exact
    } else {
        Fidelity::Translated
    }
}

/// Checks that every shader in a finished file is for GLES3 and can be read.
pub fn check_shaders(file: &SerializedFile, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id == SHADER_CLASS {
            let shader = file.read_object(object, limits)?;
            Blob::read_player(&shader, GLES3, limits)?;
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
        programs,
        mut notes,
        ..
    } = output;
    let has_code =
        |entry: &ShaderEntry| matches!(entry, ShaderEntry::Program(p) if !p.code.is_empty());
    if !programs.iter().any(has_code) {
        notes.insert(NO_PROGRAMS);
    }
    let segmented = source.programs.segmented;
    let mut blob = source;
    blob.programs = ShaderPrograms {
        programs,
        segmented,
    };
    blob.write_only(shader, GLES3 as u32)?;
    Ok(notes)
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
        let links = links(&vertices, &fragments, Variant::words, contents)?;
        let linked_geometries = if has_geometry {
            let geometries =
                geometry_variants(&links, [&vertices, &fragments, &geometries], Variant::words)?;
            geometries.into_iter().map(Some).collect()
        } else {
            vec![None; links.len()]
        };
        let arrays = match origin {
            Origin::SingleEye => self.instanced_arrays(form, pass)?,
            Origin::SinglePass | Origin::Instanced => InstancedArrays::default(),
        };
        // Many variants differ in nothing but their keywords.
        let mut translated = HashMap::new();
        for (link, geometry) in links.into_iter().zip(linked_geometries) {
            let extra = link.extra(Variant::words);
            let Link {
                vertex,
                fragment,
                donor,
                is_unclear,
            } = link;
            if is_unclear {
                self.notes.insert(UNCLEAR_NOTE);
            }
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
            let bindings = &fragment.program.bindings;
            let mut screens = arrays.screens(fragment.group, &fragment.keywords, bindings);
            screens.retain(|name| !is_screen_texture(name, self.grabbed, false));
            for multiview in [false, true] {
                let key = (stages.contents(), screens.clone(), multiview);
                let (program, notes) = match translated.entry(key) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        new.insert(self.translate(stages, origin, &screens, multiview)?)
                    }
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
        &mut self,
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
            let of_package = |word: &String| POST_PROCESSING_STEREO.contains(&word.as_str());
            if words.iter().any(of_package) {
                self.notes.insert(POST_PROCESSING_NOTE);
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

    /// Which textures are arrays in the instanced versions of the pixel programs.
    fn instanced_arrays(&self, form: &Value, pass: &Value) -> Result<InstancedArrays> {
        let mut arrays = InstancedArrays::default();
        for variant in stage_variants(pass, "progFragment")? {
            let mut words = variant_keywords(form, pass, variant.record)?;
            if !words.iter().any(|word| word == INSTANCED) {
                continue;
            }
            words.retain(|word| word != INSTANCED);
            words.sort_unstable();
            let program = self.source.resolve(pass, "progFragment", &variant)?;
            arrays.add(variant.group, words, &program.bindings);
        }
        Ok(arrays)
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
        screens: &BTreeSet<&str>,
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
        let is_screen =
            |name: &str| is_screen_texture(name, self.grabbed, false) || screens.contains(name);
        if !screens.is_empty() {
            notes.insert(SCREENS_NOTE);
        }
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
        .map(|variant| variant.map(contents))
    }
}

/// What runs before the fragment stage.
enum Translated {
    Vertex(Box<ir::Module>),
    Pipeline(Box<ir::Pipeline>),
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

// The parsed form

#[cfg(test)]
mod tests {
    use super::*;

    mod passes;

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
}
