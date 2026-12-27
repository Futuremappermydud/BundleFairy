//! Turns GLSL ES shaders from Quest bundles into D3D11 ones.
//!
//! The output has the shape Unity 2019.3 gives the same shaders on Windows. See
//! `docs/shaders.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result, StereoMode};
use bundle_fairy_shader::{
    dxbc::{self, Signature},
    emit::{self, EmittedStage, Options, SharedBuffer, Stereo},
    glsl::parse::parse,
    ir::{
        BufferLayout, MemberLayout, Scalar, TextureShape, Varying, inline_eye_numbers,
        opengl_clip_space,
    },
};
use bundle_fairy_unity::{
    ConstantBufferInfo, SerializedFile, ShaderBinding, ShaderBindingKind, ShaderEntry,
    ShaderParameter, ShaderParameters, ShaderProgram, ShaderPrograms, Value,
};

use super::to_gles3::*;
use crate::shader::object::*;

/// Program types for Shader Model 4. Those for 5 are one higher.
const VERTEX_PROGRAM: i32 = 15;
const PIXEL_PROGRAM: i32 = 17;
/// What Unity stores on Windows, which has no hardware tiers of its own.
const TIER: i64 = 3;
/// The bits of the vertex and pixel stages in a pass's `m_ProgramMask`.
const BOTH_STAGES: i64 = 2 | 4;
const PREFIX_VERSION: u8 = 1;

/// Matrices whose depth and height Unity adapts to the graphics API.
const PROJECTIONS: [&str; 4] = [
    "glstate_matrix_projection",
    "unity_MatrixVP",
    "unity_StereoMatrixP",
    "unity_StereoMatrixVP",
];

/// Converts every GLES3 shader in `file`.
pub fn convert_shaders(
    file: &mut SerializedFile,
    stereo: StereoMode,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
) -> Result<()> {
    let target = match stereo {
        StereoMode::SinglePass => (Stereo::SinglePass, SINGLE_PASS),
        StereoMode::SinglePassInstanced => (Stereo::Instanced, INSTANCED),
        StereoMode::Multiview => {
            return Err(Error::Unsupported("multiview on Direct3D 11".into()));
        }
    };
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
        let (fidelity, note) =
            convert_shader(&mut shader, target, limits).map_err(|error| in_shader(&name, error))?;
        file.replace_object(object.path_id, &shader)?;
        entries.push(ReportEntry {
            kind: "shader".into(),
            name,
            fidelity,
            note: Some(note),
        });
    }
    Ok(())
}

/// Checks that every shader in a finished file is for D3D11 and can be read.
pub fn check_shaders(file: &SerializedFile, limits: &Limits) -> Result<()> {
    for object in &file.objects {
        if file.object_type(object)?.class_id == SHADER_CLASS {
            let shader = file.read_object(object, limits)?;
            Blob::read_player(&shader, D3D11, limits)?;
        }
    }
    Ok(())
}

/// Returns the rating and note for the report.
fn convert_shader(
    shader: &mut Value,
    (stereo, keyword): (Stereo, &'static str),
    limits: &Limits,
) -> Result<(Fidelity, String)> {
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
    // Unity often adds Vulkan programs, which are left out.
    let source = Blob::read_among(shader, GLES3.into(), limits)?;
    let form = shader.field_mut("m_ParsedForm")?;
    let player = match form.get("m_KeywordNames") {
        Some(_) => {
            let keyword = register_keyword(form, keyword)?;
            let names = form.field("m_KeywordNames")?.clone();
            Some(Player {
                form: fields(vec![("m_KeywordNames", names)]),
                keyword,
                multiview: keyword_index(form, MULTIVIEW)?,
            })
        }
        None => None,
    };
    let mut output = Output {
        source: &source,
        player: player.as_ref(),
        grabbed: &grabbed,
        stereo,
        keyword,
        programs: Vec::new(),
        known: HashMap::new(),
        notes: BTreeSet::new(),
        limits,
        size: 0,
    };
    let mut has_programs = false;
    for sub_shader in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub_shader.field_mut("m_Passes")?)? {
            if has_variants(pass)? {
                has_programs = true;
                output.pass(pass)?;
            }
            set_platform(pass, D3D11 as u8);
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
    blob.write_only(shader, D3D11 as u32)?;
    if let Some(counts) = shader.get_mut("stageCounts") {
        *counts = Value::Array(vec![Value::U32(2)]);
    }
    if !has_programs {
        // As when it does not compile for Quest.
        return Ok((Fidelity::Exact, "has no programs".into()));
    }
    let mut note = String::from("from its GLES3 variants, which may have less detail");
    for extra in notes {
        note.push_str("; ");
        note.push_str(extra);
    }
    Ok((Fidelity::Translated, note))
}

/// What Unity keeps for the whole shader from 2021 on.
struct Player {
    /// Only has the table of keywords.
    form: Value,
    /// The number of the keyword that replaces `STEREO_MULTIVIEW_ON`.
    keyword: u16,
    multiview: Option<u16>,
}

struct Output<'a> {
    source: &'a PlayerBlob,
    /// For shaders from Unity 2021 or later.
    player: Option<&'a Player>,
    grabbed: &'a BTreeSet<String>,
    stereo: Stereo,
    /// What `STEREO_MULTIVIEW_ON` becomes.
    keyword: &'static str,
    programs: Vec<ShaderEntry>,
    /// Programs already stored, by content.
    known: HashMap<Vec<u8>, usize>,
    notes: BTreeSet<&'static str>,
    limits: &'a Limits,
    size: u64,
}

/// Both halves of one variant.
struct Pair {
    vertex: ShaderProgram,
    pixel: ShaderProgram,
}

impl Output<'_> {
    fn pass(&mut self, pass: &mut Value) -> Result<()> {
        // Unity 2021 has no entries for these stages, so only the mask tells.
        let mask = pass.get("m_ProgramMask").and_then(Value::as_i64);
        let mut others = self.player.is_some() && mask.unwrap_or_default() & !BOTH_STAGES != 0;
        for stage in ["progHull", "progDomain", "progGeometry"] {
            others |= !stage_variants(pass, stage)?.is_empty();
        }
        if others {
            return Err(Error::Unsupported(
                "tessellation and geometry shaders from Quest".into(),
            ));
        }
        let old_names = names_by_index(pass)?;
        let vertices = self.variants(pass, "progVertex")?;
        let mut fragments = self.variants(pass, "progFragment")?;
        if self.player.is_some() && stage_variants(pass, "progFragment")?.is_empty() {
            // Unity has no entries for this stage either, so it varies as the
            // other one does.
            fragments.clone_from(&vertices);
        }
        if vertices.is_empty() {
            check_has_no_programs(pass)?;
            // Nothing can draw with it. For such a pass Unity's Windows
            // version has neither stage.
            for stage in ["progVertex", "progFragment"] {
                clear_stage(pass.field_mut(stage)?)?;
            }
            self.notes.insert("a pass without vertex programs is empty");
            return Names::empty().write(pass);
        }
        if drop_ignored(&mut fragments, &vertices, Variant::words) {
            self.notes
                .insert("settings that do nothing on Quest do nothing here either");
        }
        if fragments.is_empty() {
            return Err(Error::Unsupported("a pass without pixel programs".into()));
        }

        let mut pairs = Vec::new();
        for vertex in &vertices {
            let mut source = vertex;
            if vertex.keywords.iter().any(|word| word == SCREEN_SHADOWS) {
                // On Quest these read the light's own shadow map, but Windows
                // binds a screen-sized image under the same name.
                source = without_shadows(vertex, &vertices)?;
                self.notes
                    .insert("shadows from the main light are left out");
            }
            pairs.push(self.translate(source)?);
        }

        let mut names = Names::empty();
        let mut vertex_records = Records::default();
        for (variant, pair) in vertices.iter().zip(&pairs) {
            let requirements = requirements(variant, &vertices);
            let program = pair.vertex.clone();
            let naming = (&mut names, &old_names);
            self.record(&mut vertex_records, variant, program, requirements, naming)?;
        }
        let mut fragment_records = Records::default();
        for fragment in &fragments {
            let pixel = pixel_for(fragment, &vertices, &pairs)?;
            // Direct3D also runs it with every other vertex variant that has
            // these keywords and no closer match.
            for (vertex, pair) in vertices.iter().zip(&pairs) {
                let chosen = closest(vertex, &fragments);
                if chosen.is_some_and(|chosen| std::ptr::eq(chosen, fragment)) {
                    check_link(&pair.vertex, pixel)?;
                }
            }
            let requirements = requirements(fragment, &fragments);
            let program = pixel.clone();
            let naming = (&mut names, &old_names);
            self.record(
                &mut fragment_records,
                fragment,
                program,
                requirements,
                naming,
            )?;
        }
        for (stage, records) in [
            ("progVertex", vertex_records),
            ("progFragment", fragment_records),
        ] {
            let stage = pass.field_mut(stage)?;
            clear_stage(stage)?;
            records.write(stage, false)?;
        }
        if let Some(player) = self.player {
            allow_keyword(pass, player.keyword)?;
        }
        if old_names.values().any(|name| name == MULTIVIEW) {
            names.index(MULTIVIEW)?;
            names.rename(MULTIVIEW, self.keyword)?;
        }
        names.write(pass)
    }

    /// The variants of a stage, from the best hardware tier that has each.
    fn variants(&self, pass: &Value, stage: &str) -> Result<Vec<Variant>> {
        let mut found: BTreeMap<Vec<String>, (i64, Variant)> = BTreeMap::new();
        let mut order = Vec::new();
        let empty = Value::Array(Vec::new());
        let form = self.player.map_or(&empty, |player| &player.form);
        for variant in stage_variants(pass, stage)? {
            let Some(keywords) = quest_keywords(form, pass, variant.record)? else {
                continue;
            };
            let tier = match self.player {
                // There is a group for each tier.
                Some(_) => variant.group as i64,
                None => integer(variant.record, "m_ShaderHardwareTier")?,
            };
            match found.get(&keywords) {
                Some((known, _)) if *known >= tier => continue,
                Some(_) => {}
                None => order.push(keywords.clone()),
            }
            let item = Variant {
                keywords: keywords.clone(),
                program: self.source.resolve(pass, stage, &variant)?,
                parsed: variant.record.clone(),
                group: variant.group,
            };
            found.insert(keywords, (tier, item));
        }
        let found = order.iter().filter_map(|keywords| found.remove(keywords));
        Ok(found.map(|(_, variant)| variant).collect())
    }

    fn translate(&mut self, variant: &Variant) -> Result<Pair> {
        let source = std::str::from_utf8(&variant.program.code)
            .map_err(|_| Error::Malformed("shader text is not UTF-8".into()))?;
        let mut parsed = parse(source, self.limits)?;
        let has_keyword = variant.keywords.iter().any(|word| word == MULTIVIEW);
        if parsed.multiview != has_keyword {
            return Err(Error::Unsupported(
                "a shader whose keywords do not say if it uses multiview".into(),
            ));
        }
        let (vertex, fragment) = (&mut parsed.vertex, &mut parsed.fragment);
        if !inline_eye_numbers(vertex, fragment, "UnityStereoEyeIndices") {
            return Err(Error::Unsupported("other data beside eye numbers".into()));
        }
        for module in [vertex, fragment] {
            opengl_clip_space(module, &PROJECTIONS, PROJECTION_PARAMETERS);
        }
        let mut screens = Vec::new();
        for texture in parsed
            .vertex
            .textures
            .iter()
            .chain(&parsed.fragment.textures)
        {
            let is_screen = is_screen_texture(&texture.name, self.grabbed, false);
            if is_screen && self.grabbed.contains(&texture.name) {
                self.notes.insert("it distorts what is behind it");
            }
            if is_screen && texture.shape == TextureShape::D2Array {
                screens.push(texture.name.clone());
            }
        }
        let options = Options {
            stereo: if has_keyword {
                self.stereo
            } else {
                Stereo::Mono
            },
            shader_model_5: parsed.es31,
            screen_textures: screens,
            layouts: layouts(has_keyword),
        };
        let emitted = emit::emit(&parsed.vertex, &parsed.fragment, &options)?;
        let step = i32::from(parsed.es31);
        let mut vertex = program(&variant.program, &emitted.vertex, VERTEX_PROGRAM + step)?;
        (vertex.channels, vertex.source_map) = channels(&emitted.vertex.inputs)?;
        Ok(Pair {
            vertex,
            pixel: program(&variant.program, &emitted.pixel, PIXEL_PROGRAM + step)?,
        })
    }

    /// Stores a program and describes it in the parsed form.
    fn record(
        &mut self,
        records: &mut Records,
        variant: &Variant,
        mut program: ShaderProgram,
        requirements: i64,
        (names, old_names): (&mut Names, &BTreeMap<i64, String>),
    ) -> Result<()> {
        program.keywords.clone_from(&variant.program.keywords);
        program
            .local_keywords
            .clone_from(&variant.program.local_keywords);
        // `record` would add the multiview keyword again if it saw it here.
        for word in &mut program.keywords {
            if word == MULTIVIEW {
                *word = self.keyword.to_owned();
            }
        }
        program.keywords.sort_unstable();
        if let Some(player) = self.player {
            let mut record = variant.parsed.clone();
            set_integer(record.field_mut("m_GpuProgramType")?, program.kind.into())?;
            set_integer(record.field_mut("m_ShaderRequirements")?, requirements)?;
            if let Some(multiview) = player.multiview {
                let indices = array_mut(record.field_mut("m_KeywordIndices")?)?;
                let count = indices.len();
                indices.retain(|index| *index != Value::U16(multiview));
                if indices.len() != count {
                    insert_keyword(indices, player.keyword);
                }
            }
            let parameters = ShaderParameters {
                buffers: std::mem::take(&mut program.buffers),
                bindings: std::mem::take(&mut program.bindings),
            };
            let parameters = self.store(ShaderEntry::Parameters(parameters))?;
            let index = self.store(ShaderEntry::Program(program))?;
            let group = TIER as usize;
            records.player.push((group, record, index, parameters));
            return Ok(());
        }
        let mut record = record(&variant.parsed, &program, names, old_names)?;
        let channels = program.channels.iter().map(|[source, target]| {
            Ok(fields(vec![
                ("source", small(*source)?),
                ("target", small(*target)?),
            ]))
        });
        *record.field_mut("m_Channels")?.field_mut("m_Channels")? =
            Value::Array(channels.collect::<Result<_>>()?);
        if let Some(slot) = record.get_mut("m_ShaderRequirements") {
            set_integer(slot, requirements)?;
        }
        set_integer(record.field_mut("m_ShaderHardwareTier")?, TIER)?;
        let index = self.store(ShaderEntry::Program(program))?;
        set_integer(record.field_mut("m_BlobIndex")?, index as i64)?;
        records.legacy.push(record);
        Ok(())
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
        self.programs.push(entry);
        self.known.insert(bytes, self.programs.len() - 1);
        Ok(self.programs.len() - 1)
    }
}

fn small(value: i32) -> Result<Value> {
    let value = i8::try_from(value);
    Ok(Value::I8(value.map_err(|_| {
        Error::Unsupported("large value in shader metadata".into())
    })?))
}

/// What a variant needs from the GPU, without what multiview adds. The variant
/// for one eye with the same keywords says that exactly.
fn requirements(variant: &Variant, all: &[Variant]) -> i64 {
    let of = |variant: &Variant| {
        let value = variant.parsed.get("m_ShaderRequirements");
        value.and_then(Value::as_i64).unwrap_or(1)
    };
    if !variant.keywords.iter().any(|word| word == MULTIVIEW) {
        return of(variant);
    }
    let wanted = || variant.keywords.iter().filter(|word| *word != MULTIVIEW);
    let twin = all.iter().find(|other| other.keywords.iter().eq(wanted()));
    twin.map_or_else(|| of(variant) & !(MULTIVIEW_REQUIREMENTS & !0xff), of)
}

/// The fragment variant with the most of a vertex variant's keywords and no
/// others, which is the one Direct3D runs with it.
fn closest<'a>(vertex: &Variant, fragments: &'a [Variant]) -> Option<&'a Variant> {
    let usable = |fragment: &&Variant| {
        let mut keywords = fragment.keywords.iter();
        keywords.all(|keyword| vertex.keywords.contains(keyword))
    };
    let fragments = fragments.iter().filter(usable);
    fragments.max_by_key(|fragment| fragment.keywords.len())
}

/// Quest keeps both stages in the vertex entry, so the pixel program comes from
/// the vertex variant with the fewest keywords that the fragment one lacks.
fn pixel_for<'a>(
    fragment: &Variant,
    vertices: &[Variant],
    pairs: &'a [Pair],
) -> Result<&'a ShaderProgram> {
    let candidates = vertices.iter().zip(pairs).filter(|(vertex, _)| {
        let mut keywords = fragment.keywords.iter();
        keywords.all(|keyword| vertex.keywords.contains(keyword))
    });
    candidates
        .min_by_key(|(vertex, _)| vertex.keywords.len())
        .map(|(_, pair)| &pair.pixel)
        .ok_or_else(|| {
            let keywords = fragment.keywords.join(" ");
            Error::Unsupported(format!("no vertex variant for [{keywords}]"))
        })
}

/// Direct3D links stages by register, so a pixel program made with one vertex
/// program has to suit the others it is used with.
fn check_link(vertex: &ShaderProgram, pixel: &ShaderProgram) -> Result<()> {
    let signature = |program: &ShaderProgram, tag: [u8; 4]| -> Result<Signature> {
        let chunks = dxbc::chunks(split(program)?.1)?;
        let chunk = chunks.iter().find(|chunk| chunk.tag == tag);
        let chunk = chunk.ok_or_else(|| Error::Malformed("no shader signature".into()))?;
        Signature::decode(chunk.tag, chunk.data)
    };
    let outputs = signature(vertex, *b"OSGN")?;
    for input in &signature(pixel, *b"ISGN")?.elements {
        let mut elements = outputs.elements.iter();
        let provided = elements.find(|output| {
            output.name.eq_ignore_ascii_case(&input.name) && output.index == input.index
        });
        // The rasteriser makes these itself.
        let generated = ["SV_IsFrontFace", "SV_PrimitiveID"];
        if generated
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&input.name))
        {
            continue;
        }
        if provided.is_none_or(|output| {
            output.register != input.register || input.mask.bits() & !output.mask.bits() != 0
        }) {
            return Err(Error::Unsupported(format!(
                "variants that pass {}{} differently",
                input.name, input.index
            )));
        }
    }
    Ok(())
}

/// Wraps an emitted stage and lists what Unity has to bind to it.
fn program(template: &ShaderProgram, stage: &EmittedStage, kind: i32) -> Result<ShaderProgram> {
    let count = |count: usize| {
        u8::try_from(count).map_err(|_| Error::Unsupported("too many shader bindings".into()))
    };
    let samplers = stage.textures.iter().filter(|item| item.sampler.is_some());
    let mut code = vec![
        PREFIX_VERSION,
        count(stage.textures.len() + stage.structured.len())?,
        count(stage.buffers.len())?,
        count(samplers.count())?,
        0,
        0,
    ];
    code.extend(&stage.container);
    let mut program = template.with_code(kind, code);
    for item in &stage.textures {
        program.bindings.push(ShaderBinding {
            name: item.texture.name.clone(),
            register: signed(item.register)?,
            kind: ShaderBindingKind::Texture {
                dimension: match item.texture.shape {
                    TextureShape::D2 => TEXTURE_2D,
                    TextureShape::D3 => 3,
                    TextureShape::Cube => 4,
                    TextureShape::D2Array => TEXTURE_2D_ARRAY,
                    TextureShape::CubeArray => 6,
                },
                sampler: item.sampler.map_or(Ok(-1), signed)?,
                multisampled: false,
            },
        });
    }
    for (register, name) in &stage.structured {
        program.bindings.push(ShaderBinding {
            name: name.clone(),
            register: signed(*register)?,
            kind: ShaderBindingKind::Other { kind: 2, value: 0 },
        });
    }
    for buffer in &stage.buffers {
        if let Some(rows) = buffer.element_rows {
            // Unity lays these out the same way for both APIs.
            let source = template
                .buffers
                .iter()
                .find(|item| item.name == buffer.name);
            let source = source.filter(|item| {
                let [only] = item.structs.as_slice() else {
                    return false;
                };
                only.offset == 0 && u32::try_from(only.size).is_ok_and(|size| size == rows * 16)
            });
            let source = source
                .ok_or_else(|| Error::Unsupported(format!("instancing buffer {}", buffer.name)))?;
            program.buffers.push(source.clone());
            program.bindings.push(ShaderBinding {
                name: buffer.name.clone(),
                register: signed(buffer.slot)?,
                kind: ShaderBindingKind::ConstantBuffer(0),
            });
            continue;
        }
        let mut parameters = Vec::new();
        for member in &buffer.members {
            parameters.push(ShaderParameter {
                name: member.name.clone(),
                component: i32::from(member.scalar != Scalar::Float),
                rows: if member.is_matrix { 4 } else { 1 },
                columns: member.columns.into(),
                is_matrix: member.is_matrix.into(),
                array_size: signed(member.array_size)?,
                offset: signed(member.offset)?,
            });
        }
        parameters.sort_by_key(|item| (item.is_matrix, item.offset));
        program.buffers.push(ConstantBufferInfo {
            name: buffer.name.clone(),
            size: signed(buffer.size)?,
            parameters,
            structs: Vec::new(),
        });
        program.bindings.push(ShaderBinding {
            name: buffer.name.clone(),
            register: signed(buffer.slot)?,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
    }
    Ok(program)
}

/// Unity's numbers for vertex data and the attributes it feeds, and a bit for
/// each kind used.
fn channels(inputs: &[Varying]) -> Result<(Vec<[i32; 2]>, i32)> {
    let (mut channels, mut map) = (Vec::new(), 0);
    for input in inputs {
        let [source, target] = match (input.name.as_str(), input.index) {
            ("POSITION", 0) => [0, 0],
            ("NORMAL", 0) => [1, 1],
            ("TANGENT", 0) => [2, 2],
            ("COLOR", 0) => [3, 3],
            ("TEXCOORD", index @ 0..=7) => [4 + index as i32, 5 + index as i32],
            (name, index) => {
                return Err(Error::Unsupported(format!("vertex data {name}{index}")));
            }
        };
        channels.push([source, target]);
        map |= 1 << source;
    }
    Ok((channels, map))
}

/// A constant buffer that Unity shares between shaders: its name, size and
/// members, as name, byte offset, components and array size. A matrix has 16
/// components.
type Shared = (&'static str, u32, &'static [(&'static str, u32, u8, u32)]);

/// Unity's own buffers, as measured in PC bundles from Unity 2017.3 to 2019.3.
/// The two that depend on stereo come after these.
const SHARED: [Shared; 7] = [
    (
        "UnityDrawCallInfo",
        16,
        &[("unity_BaseInstanceID", 0, 1, 0)],
    ),
    (
        "UnityLighting",
        768,
        &[
            ("_WorldSpaceLightPos0", 0, 4, 0),
            ("_LightPositionRange", 16, 4, 0),
            ("_LightProjectionParams", 32, 4, 0),
            ("unity_4LightPosX0", 48, 4, 0),
            ("unity_4LightPosY0", 64, 4, 0),
            ("unity_4LightPosZ0", 80, 4, 0),
            ("unity_4LightAtten0", 96, 4, 0),
            ("unity_LightColor", 112, 4, 8),
            ("unity_LightPosition", 240, 4, 8),
            ("unity_LightAtten", 368, 4, 8),
            ("unity_SpotDirection", 496, 4, 8),
            ("unity_SHAr", 624, 4, 0),
            ("unity_SHAg", 640, 4, 0),
            ("unity_SHAb", 656, 4, 0),
            ("unity_SHBr", 672, 4, 0),
            ("unity_SHBg", 688, 4, 0),
            ("unity_SHBb", 704, 4, 0),
            ("unity_SHC", 720, 4, 0),
            ("unity_OcclusionMaskSelector", 736, 4, 0),
        ],
    ),
    (
        "UnityShadows",
        416,
        &[
            ("unity_LightShadowBias", 80, 4, 0),
            ("unity_WorldToShadow", 128, 16, 4),
            ("_LightShadowData", 384, 4, 0),
            ("unity_ShadowFadeCenterAndType", 400, 4, 0),
        ],
    ),
    (
        "UnityPerDraw",
        176,
        &[
            ("unity_ObjectToWorld", 0, 16, 0),
            ("unity_WorldToObject", 64, 16, 0),
            ("unity_WorldTransformParams", 144, 4, 0),
        ],
    ),
    (
        "UnityLightmaps",
        32,
        &[
            ("unity_LightmapST", 0, 4, 0),
            ("unity_DynamicLightmapST", 16, 4, 0),
        ],
    ),
    (
        "UnityReflectionProbes",
        128,
        &[
            ("unity_SpecCube0_BoxMax", 0, 4, 0),
            ("unity_SpecCube0_BoxMin", 16, 4, 0),
            ("unity_SpecCube0_ProbePosition", 32, 4, 0),
            ("unity_SpecCube0_HDR", 48, 4, 0),
            ("unity_SpecCube1_BoxMax", 64, 4, 0),
            ("unity_SpecCube1_BoxMin", 80, 4, 0),
            ("unity_SpecCube1_ProbePosition", 96, 4, 0),
            ("unity_SpecCube1_HDR", 112, 4, 0),
        ],
    ),
    (
        "UnityProbeVolume",
        112,
        &[
            ("unity_ProbeVolumeParams", 0, 4, 0),
            ("unity_ProbeVolumeWorldToObject", 16, 16, 0),
            ("unity_ProbeVolumeSizeInv", 80, 3, 0),
            ("unity_ProbeVolumeMin", 96, 3, 0),
        ],
    ),
];

/// In stereo the camera's position and matrices are in `UnityStereoGlobals`.
const STEREO_ONLY: [Shared; 2] = [
    (
        "UnityPerCamera",
        128,
        &[
            ("_Time", 0, 4, 0),
            ("_SinTime", 16, 4, 0),
            ("_CosTime", 32, 4, 0),
            ("_ProjectionParams", 64, 4, 0),
            ("_ScreenParams", 80, 4, 0),
            ("_ZBufferParams", 96, 4, 0),
        ],
    ),
    (
        "UnityPerFrame",
        96,
        &[
            ("glstate_lightmodel_ambient", 0, 4, 0),
            ("unity_IndirectSpecColor", 64, 4, 0),
        ],
    ),
];

const MONO_ONLY: [Shared; 2] = [
    (
        "UnityPerCamera",
        144,
        &[
            ("_Time", 0, 4, 0),
            ("_SinTime", 16, 4, 0),
            ("_CosTime", 32, 4, 0),
            ("_WorldSpaceCameraPos", 64, 3, 0),
            ("_ProjectionParams", 80, 4, 0),
            ("_ScreenParams", 96, 4, 0),
            ("_ZBufferParams", 112, 4, 0),
        ],
    ),
    (
        "UnityPerFrame",
        368,
        &[
            ("glstate_lightmodel_ambient", 0, 4, 0),
            ("unity_IndirectSpecColor", 64, 4, 0),
            ("unity_MatrixV", 144, 16, 0),
            ("unity_MatrixInvV", 208, 16, 0),
            ("unity_MatrixVP", 272, 16, 0),
        ],
    ),
];

fn layouts(stereo: bool) -> Vec<SharedBuffer> {
    let camera = if stereo { &STEREO_ONLY } else { &MONO_ONLY };
    let member = |&(name, offset, components, array_size): &(&str, u32, u8, u32)| MemberLayout {
        name: name.to_owned(),
        offset,
        scalar: if name == "unity_BaseInstanceID" {
            Scalar::Int
        } else {
            Scalar::Float
        },
        columns: components.min(4),
        is_matrix: components == 16,
        array_size,
    };
    let buffers = SHARED.iter().chain(camera);
    buffers
        .map(|(name, size, members)| SharedBuffer {
            layout: BufferLayout {
                slot: 0,
                name: (*name).to_owned(),
                members: members.iter().map(member).collect(),
                element_rows: None,
            },
            size: *size,
        })
        .collect()
}

/// The sorted keywords of a variant, or none if a Quest never uses it.
fn quest_keywords(form: &Value, pass: &Value, record: &Value) -> Result<Option<Vec<String>>> {
    // Those for other APIs, such as OpenGL ES 2, count in a blob of their own.
    if !GLES3_PROGRAMS.contains(&integer(record, "m_GpuProgramType")?) {
        return Ok(None);
    }
    let mut keywords = variant_keywords(form, pass, record)?;
    // Quest draws with multiview. Some projects also compile this other way to
    // draw both eyes, which nothing there ever uses.
    if keywords.iter().any(|word| word == INSTANCED) {
        return Ok(None);
    }
    keywords.sort_unstable();
    Ok(Some(keywords))
}

/// Fails if a pass has vertex programs. Used when none of them are for Quest's
/// graphics API, as leaving them all out would hide what the pass draws.
fn check_has_no_programs(pass: &Value) -> Result<()> {
    if stage_variants(pass, "progVertex")?.is_empty() {
        return Ok(());
    }
    Err(Error::Unsupported(
        "a pass without GLES3 variants for one eye or multiview".into(),
    ))
}

/// Quest links both stages under the keywords of the vertex variant, so one that
/// only fragment variants have does nothing there. This drops those variants,
/// and returns whether there were any.
fn drop_ignored<T>(fragments: &mut Vec<T>, vertices: &[T], words: fn(&T) -> &[String]) -> bool {
    let ignored = only_in(fragments, vertices, words);
    let ignored: BTreeSet<String> = ignored.into_iter().map(str::to_owned).collect();
    fragments.retain(|variant| !words(variant).iter().any(|word| ignored.contains(word)));
    !ignored.is_empty()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use bundle_fairy_shader::ir::Type;

    pub mod player;

    #[test]
    fn shared_buffers_do_not_overlap() {
        for layout in layouts(true).iter().chain(&layouts(false)) {
            let mut end = 0;
            for member in &layout.layout.members {
                assert!(member.offset >= end, "{}", member.name);
                let rows = if member.is_matrix { 4 } else { 1 };
                end = member.offset + 16 * rows * member.array_size.max(1);
            }
            assert!(end <= layout.size, "{}", layout.layout.name);
        }
    }

    #[test]
    fn uses_only_the_variants_that_quest_does() {
        let fields = |fields: Vec<(&str, Value)>| {
            let fields = fields.into_iter();
            Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
        };
        let names = ["ZZ", INSTANCED, MULTIVIEW].into_iter().zip(0..);
        let names = names.map(|(name, index)| (Value::String(name.into()), Value::I32(index)));
        let pass = fields(vec![("m_NameIndices", Value::Map(names.collect()))]);
        let form = Value::Array(Vec::new());
        let keywords = |kind, indices: &[u16]| {
            let indices = indices.iter().copied().map(Value::U16).collect();
            let record = fields(vec![
                ("m_GpuProgramType", Value::I8(kind)),
                ("m_KeywordIndices", Value::Array(indices)),
            ]);
            quest_keywords(&form, &pass, &record).unwrap()
        };
        assert_eq!(keywords(4, &[0, 2]).unwrap(), [MULTIVIEW, "ZZ"]);
        assert_eq!(keywords(4, &[0, 1]), None);
        // OpenGL ES 2 and Direct3D 11.
        assert_eq!(keywords(5, &[0]), None);
        assert_eq!(keywords(15, &[0]), None);
    }

    #[test]
    fn refuses_a_pass_with_only_other_programs() {
        let pass = |records| {
            let fields = |name: &str, value| Value::Struct(vec![(name.into(), value)]);
            fields("progVertex", fields("m_SubPrograms", Value::Array(records)))
        };
        // Unity's own Quest bundles have some without any.
        assert!(check_has_no_programs(&pass(Vec::new())).is_ok());
        let gles2 = Value::Struct(vec![("m_GpuProgramType".into(), Value::I8(5))]);
        assert!(check_has_no_programs(&pass(vec![gles2])).is_err());
    }

    #[test]
    fn drops_what_only_fragment_variants_have() {
        let variants = |list: &[&str]| -> Vec<Vec<String>> {
            let words = |text: &&str| text.split_whitespace().map(str::to_owned).collect();
            list.iter().map(words).collect()
        };
        let mut fragments = variants(&["", "A", "F", "A F"]);
        assert!(drop_ignored(
            &mut fragments,
            &variants(&["", "A"]),
            Vec::as_slice
        ));
        assert_eq!(fragments, variants(&["", "A"]));
        assert!(!drop_ignored(
            &mut fragments,
            &variants(&["", "A"]),
            Vec::as_slice
        ));
    }

    #[test]
    fn channels_follow_attribute_order() {
        let input = |name: &str, index| Varying {
            name: name.into(),
            index,
            ty: Type::new(Scalar::Float, 4),
            flat: false,
            centroid: false,
        };
        let inputs = [
            input("POSITION", 0),
            input("TEXCOORD", 0),
            input("NORMAL", 0),
        ];
        let (channels, map) = channels(&inputs).unwrap();
        assert_eq!(channels, [[0, 0], [4, 5], [1, 1]]);
        assert_eq!(map, 0b10011);
        assert!(super::channels(&[input("BLENDWEIGHTS", 0)]).is_err());
    }
}
