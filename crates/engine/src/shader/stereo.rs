//! Gives D3D11 shaders variants for the requested stereo mode.

use std::collections::{BTreeSet, HashMap};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result, StereoMode};
use bundle_fairy_shader::stereo::{self, CameraValue, StereoInput, StereoSource};
use bundle_fairy_unity::{
    ConstantBufferInfo, SerializedFile, ShaderBinding, ShaderBindingKind, ShaderParameter,
    ShaderProgram, Value,
};

use crate::shader::object::*;

mod player;
mod single_pass;

const EYE_BUFFER: &str = "UnityStereoEyeIndex";
/// Camera values that Unity keeps for each eye, with their stereo name and
/// first row in `UnityStereoGlobals`.
const CAMERA_VALUES: [(&str, &str, StereoSource); 10] = [
    (
        "glstate_matrix_projection",
        "unity_StereoMatrixP",
        StereoSource::Matrix(0),
    ),
    (
        "unity_MatrixV",
        "unity_StereoMatrixV",
        StereoSource::Matrix(8),
    ),
    (
        "unity_MatrixInvV",
        "unity_StereoMatrixInvV",
        StereoSource::Matrix(16),
    ),
    (
        "unity_MatrixVP",
        "unity_StereoMatrixVP",
        StereoSource::Matrix(24),
    ),
    (
        "unity_CameraProjection",
        "unity_StereoCameraProjection",
        StereoSource::Matrix(32),
    ),
    (
        "unity_CameraInvProjection",
        "unity_StereoCameraInvProjection",
        StereoSource::Matrix(40),
    ),
    (
        "unity_WorldToCamera",
        "unity_StereoWorldToCamera",
        StereoSource::Matrix(48),
    ),
    (
        "unity_CameraToWorld",
        "unity_StereoCameraToWorld",
        StereoSource::Matrix(56),
    ),
    (
        "_WorldSpaceCameraPos",
        "unity_StereoWorldSpaceCameraPos",
        StereoSource::Vector(64),
    ),
    ("unity_StereoEyeIndex", "", StereoSource::EyeIndex),
];

/// Reads D3D11 variants in pass order, with vertex, hull, domain, geometry and
/// fragment programs in that order. Resolves the player metadata for each variant.
pub fn d3d11_variants(shader: &Value, limits: &Limits) -> Result<Vec<[Vec<ShaderProgram>; 5]>> {
    let form = shader.field("m_ParsedForm")?;
    let passes = passes(form)?;
    let mut result = Vec::with_capacity(passes.len());
    if !passes.iter().try_fold(false, |any, pass| -> Result<bool> {
        Ok(any
            || STAGES
                .iter()
                .try_fold(false, |any, stage| -> Result<bool> {
                    Ok(any || !stage_variants(pass, stage)?.is_empty())
                })?)
    })? {
        result.resize_with(passes.len(), Default::default);
        return Ok(result);
    }
    let player = form.get("m_KeywordNames").is_some();
    let legacy = (!player)
        .then(|| Blob::read(shader, D3D11, limits))
        .transpose()?;
    let player = player
        .then(|| Blob::read_player(shader, D3D11, limits))
        .transpose()?;
    for pass in passes {
        let mut programs: [Vec<ShaderProgram>; 5] = Default::default();
        for (stage, programs) in STAGES.into_iter().zip(&mut programs) {
            for variant in stage_variants(pass, stage)? {
                let program = if let Some(blob) = &player {
                    let mut program = blob.resolve(pass, stage, &variant)?;
                    program.keywords = variant_keywords(form, pass, variant.record)?;
                    program
                } else if let Some(blob) = &legacy {
                    program_at(&blob.programs.programs, blob_index(variant.record)?)?.clone()
                } else {
                    return Err(Error::Malformed("missing shader blob".into()));
                };
                programs.push(program);
            }
        }
        result.push(programs);
    }
    Ok(result)
}

/// Converts every D3D11 shader in `file`. Returns false if none needed it.
pub fn convert_shaders(
    file: &mut SerializedFile,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
    target: StereoMode,
) -> Result<bool> {
    let mut changed = false;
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
        let modern = shader
            .field("m_ParsedForm")?
            .get("m_KeywordNames")
            .is_some();
        let has_own = target == StereoMode::SinglePassInstanced
            && has_own_instancing(&shader, limits).map_err(|error| in_shader(&name, error))?;
        let outcome = match (target, modern) {
            (StereoMode::SinglePass, true) => player::convert_shader(&mut shader, limits, false),
            (StereoMode::SinglePassInstanced, true) => {
                player::convert_shader(&mut shader, limits, true)
            }
            (StereoMode::SinglePass, false) => single_pass::convert_shader(&mut shader, limits),
            (StereoMode::SinglePassInstanced, false) => convert_shader(&mut shader, limits),
            (StereoMode::Multiview, _) => Err(Error::Unsupported("D3D11 multiview".into())),
        }
        .map_err(|error| in_shader(&name, error))?;
        let (fidelity, note) = match outcome {
            Outcome::AlreadyInstanced => (Fidelity::Exact, "already single-pass instanced"),
            Outcome::AlreadySinglePass => (Fidelity::Exact, "already single-pass"),
            Outcome::FromInstanced => (
                Fidelity::Translated,
                "from its single-pass instanced variants; screen positions use a shared target",
            ),
            Outcome::ToSinglePassFromMono => (
                Fidelity::Translated,
                "single-pass from its single-eye variants",
            ),
            Outcome::ToSinglePassFromMixed => (
                Fidelity::Translated,
                "single-pass from instanced variants where available, single-eye variants elsewhere",
            ),
            Outcome::NothingToDraw => (Fidelity::Exact, "has no programs"),
            Outcome::FromSinglePass { stretches: false } => {
                (Fidelity::Translated, "from its single-pass variants")
            }
            Outcome::FromSinglePass { stretches: true } => (
                Fidelity::Translated,
                "from its single-pass variants; screen-space patterns and distortion may be \
                 up to twice as wide as before",
            ),
            Outcome::FromMono => (Fidelity::Translated, "from its single-eye variants"),
        };
        let note = if has_own {
            own_instancing_note(outcome, note)
        } else {
            note.into()
        };
        if fidelity == Fidelity::Translated {
            file.replace_object(object.path_id, &shader)?;
            changed = true;
        }
        entries.push(ReportEntry {
            kind: "shader".into(),
            name,
            fidelity,
            note: Some(note),
        });
    }
    Ok(changed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    AlreadyInstanced,
    AlreadySinglePass,
    FromInstanced,
    ToSinglePassFromMono,
    ToSinglePassFromMixed,
    NothingToDraw,
    FromSinglePass {
        /// The shader works with screen positions, which single-pass stereo
        /// squeezes into half of the shared target.
        stretches: bool,
    },
    /// At least one pass had no stereo variant to start from.
    FromMono,
}

fn convert_shader(shader: &mut Value, limits: &Limits) -> Result<Outcome> {
    let form = shader.field("m_ParsedForm")?;
    let global_names = form.get("m_KeywordNames");
    let mut has_programs = false;
    let mut grabbed = BTreeSet::from(["_GrabTexture".to_owned()]);
    let mut instanced = 0;
    let mut drawable = 0;
    for pass in passes(form)? {
        let programs = subprograms(pass)?;
        has_programs |= !programs.is_empty();
        if integer(pass, "m_Type")? == GRAB_PASS
            && let Some(name) = pass.field("m_TextureName")?.as_str()
            && !name.is_empty()
        {
            grabbed.insert(name.to_owned());
        }
        if global_names.is_none() && !programs.is_empty() {
            drawable += 1;
            let index = name_index(pass, INSTANCED)?;
            let uses = |program: &&Value| Ok(keywords(program)?.any(|key| Some(key) == index));
            let count = programs.iter().map(uses).collect::<Result<Vec<_>>>()?;
            instanced +=
                usize::from(count.contains(&true) || pass_has_keyword(pass, OWN_INSTANCED)?);
        }
    }
    if let Some(names) = global_names {
        // Unity 2021 and later. These keep keywords and metadata elsewhere.
        let names = names.as_array().unwrap_or_default();
        if names.iter().any(|name| name.as_str() == Some(INSTANCED)) {
            return Ok(Outcome::AlreadyInstanced);
        }
        return Err(Error::Unsupported(
            "adding stereo variants to a shader from Unity 2021 or later".into(),
        ));
    }
    if !has_programs {
        return Ok(Outcome::NothingToDraw);
    }
    if instanced == drawable {
        return Ok(Outcome::AlreadyInstanced);
    }

    let mut blob = Blob::read(shader, D3D11, limits)?;
    let source = blob.programs.programs.clone();
    let (mut from_mono, mut stretches) = (false, false);
    let form = shader.field_mut("m_ParsedForm")?;
    for sub_shader in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub_shader.field_mut("m_Passes")?)? {
            if subprograms(pass)?.is_empty()
                || pass_has_keyword(pass, INSTANCED)?
                || pass_has_keyword(pass, OWN_INSTANCED)?
            {
                continue;
            }
            match convert_pass(pass, &source, &mut blob, &grabbed)? {
                Outcome::FromSinglePass { stretches: true } => stretches = true,
                Outcome::FromMono => from_mono = true,
                _ => {}
            }
        }
    }
    blob.write(shader)?;
    Ok(if from_mono {
        Outcome::FromMono
    } else {
        Outcome::FromSinglePass { stretches }
    })
}

/// What to report on a shader with passes that [`has_own_instancing`] found.
fn own_instancing_note(outcome: Outcome, note: &str) -> String {
    if outcome == Outcome::AlreadyInstanced {
        format!("already single-pass instanced, by its own {OWN_INSTANCED} variants")
    } else {
        format!("{note}; passes with their own {OWN_INSTANCED} variants stay as they are")
    }
}

/// Whether passes have variants for [`OWN_INSTANCED`] and none for [`INSTANCED`].
/// Those stay as they are: with both, Unity could pick either. Their other
/// variants must not pick a slice, as nothing says that they do so for an eye.
fn has_own_instancing(shader: &Value, limits: &Limits) -> Result<bool> {
    let form = shader.field("m_ParsedForm")?;
    let mut own = Vec::new();
    for pass in passes(form)? {
        own.push(if let Some(names) = form.get("m_KeywordNames") {
            let names = names.as_array().unwrap_or_default();
            let mut words = Vec::new();
            // Most shaders do not know the word, and need no closer look.
            if names
                .iter()
                .any(|name| name.as_str() == Some(OWN_INSTANCED))
            {
                for stage in STAGES {
                    for variant in stage_variants(pass, stage)? {
                        words.extend(variant_keywords(form, pass, variant.record)?);
                    }
                }
            }
            let has = |keyword: &str| words.iter().any(|word| word == keyword);
            has(OWN_INSTANCED) && !has(INSTANCED)
        } else {
            !subprograms(pass)?.is_empty()
                && pass_has_keyword(pass, OWN_INSTANCED)?
                && !pass_has_keyword(pass, INSTANCED)?
        });
    }
    if !own.contains(&true) {
        return Ok(false);
    }
    for (own, stages) in own.into_iter().zip(d3d11_variants(shader, limits)?) {
        for program in stages.iter().flatten() {
            if own
                && !program.has_keyword(OWN_INSTANCED)
                && stereo::writes_slice(split(program)?.1)?
            {
                return Err(Error::Unsupported(
                    "shader already uses render target slices".into(),
                ));
            }
        }
    }
    Ok(true)
}

fn pass_has_keyword(pass: &Value, word: &str) -> Result<bool> {
    let Some(index) = name_index(pass, word)? else {
        return Ok(false);
    };
    for program in subprograms(pass)? {
        if keywords(program)?.any(|keyword| keyword == index) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn convert_pass(
    pass: &mut Value,
    source: &[ShaderProgram],
    blob: &mut Blob,
    grabbed: &BTreeSet<String>,
) -> Result<Outcome> {
    // Start from the single-pass variants, which are what authors saw in VR.
    let single_pass = name_index(pass, SINGLE_PASS)?;
    let mut chosen = Vec::new();
    for program in subprograms(pass)? {
        let is_stereo = keywords(program)?.any(|key| Some(key) == single_pass);
        chosen.push((blob_index(program)?, is_stereo));
    }
    let from_mono = !chosen.iter().any(|(_, is_stereo)| *is_stereo);
    chosen.retain(|(_, is_stereo)| from_mono || *is_stereo);

    let mut highest = None;
    for (index, _) in &chosen {
        let container = split(program_at(source, *index)?)?.1;
        highest = highest.max(stereo::highest_varying(container)?);
    }
    let eye_register = highest.map_or(0, |register: u32| register.saturating_add(1));
    let has_stage = |stage: &str| -> Result<bool> { Ok(!stage_programs(pass, stage)?.is_empty()) };
    let stages = Interstage {
        eye_register,
        tessellated: has_stage("progDomain")? || has_stage("progHull")?,
        geometry: has_stage("progGeometry")?,
    };

    let mut names = Names::new(pass)?;
    let keyword = names.index(INSTANCED)?;
    let mut done: HashMap<usize, (usize, MetadataEdit)> = HashMap::new();
    for stage in STAGES {
        let Some(stage) = pass.get_mut(stage) else {
            continue;
        };
        let programs = array_mut(stage.field_mut("m_SubPrograms")?)?;
        let mut added = Vec::new();
        for parsed in programs.iter_mut() {
            if !from_mono && !keywords(parsed)?.any(|key| Some(key) == single_pass) {
                continue;
            }
            let old = blob_index(parsed)?;
            let program = program_at(source, old)?;
            let (new, edit) = match done.get(&old) {
                Some(known) => known,
                None => {
                    let (program, edit) = convert_program(program, stages, from_mono, grabbed)?;
                    let new = blob.store(program, None)?;
                    done.entry(old).or_insert((new, edit))
                }
            };
            let mut copy = parsed.clone();
            set_integer(copy.field_mut("m_BlobIndex")?, *new as i64)?;
            edit.apply(&mut copy, &mut names)?;
            set_stereo_keyword(&mut copy, single_pass, keyword)?;
            added.push(copy);
        }
        programs.append(&mut added);
    }
    names.write(pass)?;
    if from_mono {
        return Ok(Outcome::FromMono);
    }
    let stretches = done.values().any(|(_, edit)| edit.scales_screen);
    Ok(Outcome::FromSinglePass { stretches })
}

fn set_stereo_keyword(record: &mut Value, old: Option<i32>, new: i32) -> Result<()> {
    let field = keyword_field(record);
    let indices = array_mut(record.field_mut(field)?)?;
    if let Some(old) = old {
        indices.retain(|value| value.as_i64() != Some(i64::from(old)));
    }
    if !indices
        .iter()
        .any(|value| value.as_i64() == Some(i64::from(new)))
    {
        indices.push(Value::U16(
            u16::try_from(new).map_err(|_| Error::Unsupported("too many shader names".into()))?,
        ));
    }
    indices.sort_by_key(Value::as_i64);
    Ok(())
}

/// What changed in a program's metadata, to repeat in the parsed form.
#[derive(Debug, Default)]
struct MetadataEdit {
    removed_buffer: Option<i32>,
    /// The slot and contents of a new `UnityStereoGlobals`.
    added: Option<(i32, Vec<ShaderParameter>)>,
    /// Texture registers that became arrays.
    arrays: Vec<i32>,
    /// The program maps screen positions into a double-wide target.
    scales_screen: bool,
}

/// How the stages of a pass hand on the eye.
#[derive(Clone, Copy)]
struct Interstage {
    /// Free in every stage.
    eye_register: u32,
    tessellated: bool,
    geometry: bool,
}

fn convert_program(
    program: &ShaderProgram,
    stages: Interstage,
    from_mono: bool,
    grabbed: &BTreeSet<String>,
) -> Result<(ShaderProgram, MetadataEdit)> {
    let mut program = program.clone();
    let slot_of = |name: &str| {
        program.bindings.iter().find_map(|binding| {
            let is_buffer = matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_));
            (is_buffer && binding.name == name).then_some(binding.register)
        })
    };
    let eye_buffer = slot_of(EYE_BUFFER);
    let globals = slot_of(STEREO_GLOBALS);
    let (mut camera, mut parameters) = (Vec::new(), Vec::new());
    if from_mono {
        if eye_buffer.is_some() || globals.is_some() {
            return Err(Error::Unsupported(
                "stereo buffers without a stereo keyword".into(),
            ));
        }
        for buffer in &program.buffers {
            let Some(slot) = slot_of(&buffer.name) else {
                continue;
            };
            for parameter in &buffer.parameters {
                let Some((_, stereo_name, source)) = CAMERA_VALUES
                    .iter()
                    .find(|(name, ..)| *name == parameter.name)
                else {
                    continue;
                };
                // Built-in shaders put camera values in `UnityPerFrame` or
                // `UnityPerCamera`, while URP shaders place them in `$Globals`.
                let expected_shape = match source {
                    StereoSource::Matrix(_) => parameter.is_matrix != 0 && parameter.rows == 4,
                    StereoSource::Vector(_) => parameter.is_matrix == 0 && parameter.columns >= 3,
                    StereoSource::EyeIndex => parameter.is_matrix == 0,
                };
                let valid_buffer = buffer.name.starts_with("UnityPer")
                    || (buffer.name == "$Globals" && expected_shape);
                if !valid_buffer || parameter.offset % 16 != 0 {
                    return Err(Error::Unsupported(format!(
                        "{} in buffer {}",
                        parameter.name, buffer.name
                    )));
                }
                camera.push(CameraValue {
                    slot: unsigned(slot)?,
                    row: unsigned(parameter.offset)? / 16,
                    source: *source,
                });
                if let StereoSource::Matrix(row) | StereoSource::Vector(row) = source {
                    parameters.push(ShaderParameter {
                        name: (*stereo_name).into(),
                        array_size: 2,
                        offset: (*row * 16) as i32,
                        ..parameter.clone()
                    });
                }
            }
        }
    }
    let screen_shadows = program.has_keyword("SHADOWS_SCREEN");
    let mut arrays = Vec::new();
    for binding in &mut program.bindings {
        if let ShaderBindingKind::Texture { dimension, .. } = &mut binding.kind
            && *dimension == TEXTURE_2D
            && is_screen_texture(&binding.name, grabbed, screen_shadows)
        {
            *dimension = TEXTURE_2D_ARRAY;
            arrays.push(binding.register);
        }
    }

    let (prefix, container) = split(&program)?;
    let output = stereo::instance(
        container,
        &StereoInput {
            eye_register: stages.eye_register,
            tessellated: stages.tessellated,
            geometry: stages.geometry,
            eye_buffer: eye_buffer.map(unsigned).transpose()?,
            globals: globals.map(unsigned).transpose()?,
            camera,
            screen_textures: arrays
                .iter()
                .map(|slot| unsigned(*slot))
                .collect::<Result<_>>()?,
        },
    )?;
    let mut prefix = prefix.to_vec();
    let buffers = prefix
        .get_mut(2)
        .ok_or_else(|| Error::Malformed("short shader prefix".into()))?;
    *buffers = buffers
        .checked_sub(u8::from(eye_buffer.is_some()))
        .and_then(|count| count.checked_add(u8::from(output.added_globals.is_some())))
        .ok_or_else(|| Error::Malformed("constant buffer count".into()))?;
    prefix.extend(output.container);
    program.code = prefix;

    if let Some(removed) = eye_buffer {
        program.buffers.retain(|buffer| buffer.name != EYE_BUFFER);
        program
            .bindings
            .retain(|binding| binding.name != EYE_BUFFER);
        for binding in &mut program.bindings {
            if matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
                && binding.register > removed
            {
                binding.register -= 1;
            }
        }
    }
    let added = match output.added_globals {
        Some(slot) => {
            let slot = signed(slot)?;
            if program.bindings.iter().any(|binding| {
                matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
                    && binding.register == slot
            }) {
                return Err(Error::Unsupported("undeclared constant buffer".into()));
            }
            program.buffers.push(ConstantBufferInfo {
                name: STEREO_GLOBALS.into(),
                size: signed(stereo::GLOBALS_ROWS * 16)?,
                parameters: parameters.clone(),
                structs: Vec::new(),
            });
            program.bindings.push(ShaderBinding {
                name: STEREO_GLOBALS.into(),
                register: slot,
                kind: ShaderBindingKind::ConstantBuffer(0),
            });
            Some((slot, parameters))
        }
        None => None,
    };
    program.keywords.retain(|keyword| keyword != SINGLE_PASS);
    program.keywords.push(INSTANCED.into());
    program.keywords.sort_unstable();
    let mut parameters = program.buffers.iter().flat_map(|buffer| &buffer.parameters);
    let scales_screen = parameters.any(|item| item.name == "unity_StereoScaleOffset");
    let edit = MetadataEdit {
        scales_screen,
        removed_buffer: eye_buffer,
        added,
        arrays,
    };
    Ok((program, edit))
}

impl MetadataEdit {
    /// Repeats the change in a `SerializedSubProgram`.
    fn apply(&self, parsed: &mut Value, names: &mut Names) -> Result<()> {
        for texture in array_mut(parsed.field_mut("m_TextureParams")?)? {
            let register = integer(texture, "m_Index")?;
            if self.arrays.iter().any(|slot| i64::from(*slot) == register) {
                set_integer(texture.field_mut("m_Dim")?, TEXTURE_2D_ARRAY.into())?;
            }
        }
        if let Some(removed) = self.removed_buffer {
            let removed = i64::from(removed);
            let name = i64::from(names.index(EYE_BUFFER)?);
            array_mut(parsed.field_mut("m_ConstantBuffers")?)?
                .retain(|buffer| integer(buffer, "m_NameIndex").ok() != Some(name));
            let bindings = array_mut(parsed.field_mut("m_ConstantBufferBindings")?)?;
            bindings.retain(|binding| integer(binding, "m_NameIndex").ok() != Some(name));
            for binding in bindings {
                let register = integer(binding, "m_Index")?;
                if register > removed {
                    set_integer(binding.field_mut("m_Index")?, register - 1)?;
                }
            }
        }
        if let Some((slot, parameters)) = &self.added {
            self.add_globals(parsed, names, *slot, parameters)?;
        }
        Ok(())
    }

    /// Builds the new records from existing ones, whose fields vary by version.
    fn add_globals(
        &self,
        parsed: &mut Value,
        names: &mut Names,
        slot: i32,
        parameters: &[ShaderParameter],
    ) -> Result<()> {
        let missing = || Error::Malformed("shader metadata disagrees with its program".into());
        let buffers = array_mut(parsed.field_mut("m_ConstantBuffers")?)?;
        let find = |buffers: &[Value], field: &str, name: i64| -> Option<Value> {
            buffers
                .iter()
                .filter_map(|buffer| buffer.get(field)?.as_array())
                .flatten()
                .find(|item| integer(item, "m_NameIndex").ok() == Some(name))
                .cloned()
        };
        let (mut matrices, mut vectors) = (Vec::new(), Vec::new());
        for parameter in parameters {
            let (mono, ..) = CAMERA_VALUES
                .iter()
                .find(|(_, stereo_name, _)| *stereo_name == parameter.name)
                .ok_or_else(missing)?;
            let (field, list) = if parameter.is_matrix != 0 {
                ("m_MatrixParams", &mut matrices)
            } else {
                ("m_VectorParams", &mut vectors)
            };
            let mono = i64::from(names.index(mono)?);
            let mut item = find(buffers, field, mono).ok_or_else(missing)?;
            set_integer(
                item.field_mut("m_NameIndex")?,
                names.index(&parameter.name)?.into(),
            )?;
            set_integer(item.field_mut("m_Index")?, parameter.offset.into())?;
            set_integer(item.field_mut("m_ArraySize")?, parameter.array_size.into())?;
            list.push(item);
        }
        let name = i64::from(names.index(STEREO_GLOBALS)?);
        let mut buffer = buffers.first().cloned().ok_or_else(missing)?;
        set_integer(buffer.field_mut("m_NameIndex")?, name)?;
        set_integer(
            buffer.field_mut("m_Size")?,
            i64::from(stereo::GLOBALS_ROWS) * 16,
        )?;
        *buffer.field_mut("m_MatrixParams")? = Value::Array(matrices);
        *buffer.field_mut("m_VectorParams")? = Value::Array(vectors);
        if let Some(structs) = buffer.get_mut("m_StructParams") {
            *structs = Value::Array(Vec::new());
        }
        buffers.push(buffer);

        let bindings = array_mut(parsed.field_mut("m_ConstantBufferBindings")?)?;
        let mut binding = bindings.first().cloned().ok_or_else(missing)?;
        set_integer(binding.field_mut("m_NameIndex")?, name)?;
        set_integer(binding.field_mut("m_Index")?, slot.into())?;
        bindings.push(binding);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bundle_fairy_shader::{
        dxbc::{
            self, Chunk, ComponentType, Signature, SignatureElement, SignatureLayout,
            SignatureSemantic,
        },
        sm5::{
            ComponentMask, Components, Declaration, Index, Instruction, MinPrecision, Opcode,
            Operand, OperandKind, Operation, Program, RegisterFile, Stage, System, SystemName,
            SystemValue,
        },
    };
    use bundle_fairy_unity::{ShaderEntry, ShaderParameters, ShaderPrograms};

    use super::*;

    fn fields(fields: Vec<(&str, Value)>) -> Value {
        let fields = fields.into_iter();
        Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
    }

    fn text(text: &str) -> Value {
        Value::String(text.into())
    }

    fn pass(names: &[(&str, i32)]) -> Value {
        let names = names.iter();
        fields(vec![
            (
                "m_NameIndices",
                Value::Map(
                    names
                        .map(|(name, index)| (text(name), Value::I32(*index)))
                        .collect(),
                ),
            ),
            ("m_Type", Value::I32(0)),
        ])
    }

    fn shader(keywords: Option<&[&str]>) -> Value {
        let mut form = vec![(
            "m_SubShaders",
            Value::Array(vec![fields(vec![(
                "m_Passes",
                Value::Array(vec![pass(&[])]),
            )])]),
        )];
        if let Some(keywords) = keywords {
            let keywords = keywords.iter().map(|keyword| text(keyword));
            form.push(("m_KeywordNames", Value::Array(keywords.collect())));
        }
        fields(vec![("m_ParsedForm", fields(form))])
    }

    #[test]
    fn leaves_instanced_and_empty_shaders_alone() {
        let limits = Limits::default();
        for (keywords, expected) in [
            (None, Outcome::NothingToDraw),
            (Some([INSTANCED].as_slice()), Outcome::AlreadyInstanced),
        ] {
            let mut value = shader(keywords);
            assert_eq!(convert_shader(&mut value, &limits).unwrap(), expected);
            assert_eq!(value, shader(keywords));
        }
        let result = convert_shader(&mut shader(Some(&["_A"])), &limits);
        assert!(matches!(result, Err(Error::Unsupported(_))));
    }

    /// A vertex program for a position, which may pick a slice as well.
    fn vertex(picks_slice: bool) -> ShaderProgram {
        let mut elements = Vec::new();
        let mut instructions = Vec::new();
        for (name, semantic, system) in [
            (
                "SV_Position",
                SignatureSemantic::Position,
                SystemName::Position,
            ),
            (
                "SV_RenderTargetArrayIndex",
                SignatureSemantic::RenderTargetArrayIndex,
                SystemName::RenderTargetArrayIndex,
            ),
        ]
        .into_iter()
        .take(1 + usize::from(picks_slice))
        {
            let register = elements.len() as u32;
            elements.push(SignatureElement {
                name: name.into(),
                index: 0,
                system: semantic,
                component: ComponentType::Float,
                register: Some(register),
                mask: ComponentMask::ALL,
                usage: ComponentMask::ALL,
                stream: 0,
                precision: MinPrecision::Default,
            });
            instructions.push(Instruction::Declaration(Declaration::Output {
                register: Operand {
                    kind: OperandKind::Register {
                        file: RegisterFile::Output,
                        indices: vec![Index::Immediate(register)],
                    },
                    components: Components::Mask(ComponentMask::ALL),
                    negate: false,
                    absolute: false,
                    precision: MinPrecision::Default,
                },
                system: Some(SystemValue {
                    system: System::Interpreted,
                    name: system,
                }),
            }));
        }
        instructions.push(Instruction::Operation(Operation::new(Opcode::Ret, vec![])));
        let signature = |elements| {
            let layout = SignatureLayout::Basic;
            Signature { layout, elements }.encode().unwrap()
        };
        let program = Program {
            stage: Stage::Vertex,
            major: 4,
            minor: 0,
            instructions,
        };
        let chunk = |tag: &[u8; 4], data| Chunk { tag: *tag, data };
        let container = dxbc::build(&[
            chunk(b"ISGN", &signature(Vec::new())),
            chunk(b"OSGN", &signature(elements)),
            chunk(b"SHDR", &program.encode().unwrap()),
        ]);
        // Version, type, statistics, keywords, code, source map and channels.
        let empty: Vec<u8> = [202_012_090, 15, 0, 0, 0, 0, 0, 0, 0, 0]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect();
        let mut code = vec![1, 0, 0, 0, 0, 0];
        code.extend(container.unwrap());
        let mut program = ShaderProgram::parse(&empty).unwrap();
        program.code = code;
        program
    }

    const WORDS: [&str; 3] = [OWN_INSTANCED, SINGLE_PASS, INSTANCED];

    /// A shader with a pass for each list of variants. Those have keywords, by
    /// their places in [`WORDS`], and may pick a slice. `player` is the form that
    /// Unity 2021 writes.
    fn drawable(player: bool, passes: &[&[(&[u16], bool)]]) -> Value {
        let empty = |names: &[&'static str]| -> Vec<(&str, Value)> {
            let names = names.iter();
            names.map(|name| (*name, Value::Array(vec![]))).collect()
        };
        let (mut entries, mut made) = (Vec::new(), Vec::new());
        for variants in passes {
            let (mut records, mut parameters) = (Vec::new(), Vec::new());
            for (words, picks_slice) in *variants {
                let indices = words.iter().copied().map(Value::U16).collect();
                let mut record = empty(&[
                    "m_TextureParams",
                    "m_ConstantBuffers",
                    "m_ConstantBufferBindings",
                ]);
                record.push(("m_KeywordIndices", Value::Array(indices)));
                record.push(("m_BlobIndex", Value::U32(entries.len() as u32)));
                record.push(("m_GpuProgramType", Value::I8(15)));
                records.push(fields(record));
                let mut program = vertex(*picks_slice);
                program.keywords = words
                    .iter()
                    .map(|word| WORDS[usize::from(*word)].into())
                    .collect();
                if !player {
                    program.version = 201_802_150;
                }
                entries.push(ShaderEntry::Program(program));
                if player {
                    parameters.push(Value::U32(entries.len() as u32));
                    entries.push(ShaderEntry::Parameters(ShaderParameters {
                        buffers: Vec::new(),
                        bindings: Vec::new(),
                    }));
                }
            }
            let stage = if player {
                let common = empty(&[
                    "m_ConstantBuffers",
                    "m_ConstantBufferBindings",
                    "m_TextureParams",
                    "m_BufferParams",
                ]);
                fields(vec![
                    ("m_SubPrograms", Value::Array(vec![])),
                    (
                        "m_PlayerSubPrograms",
                        Value::Array(vec![Value::Array(records)]),
                    ),
                    (
                        "m_ParameterBlobIndices",
                        Value::Array(vec![Value::Array(parameters)]),
                    ),
                    ("m_CommonParameters", fields(common)),
                ])
            } else {
                fields(vec![("m_SubPrograms", Value::Array(records))])
            };
            let names = WORDS.into_iter().zip(0..).collect::<Vec<_>>();
            let Value::Struct(mut pass) = pass(&names) else {
                panic!("a pass is a struct");
            };
            pass.push(("progVertex".into(), stage));
            made.push(Value::Struct(pass));
        }
        let mut form = vec![(
            "m_SubShaders",
            Value::Array(vec![fields(vec![("m_Passes", Value::Array(made))])]),
        )];
        if player {
            form.push(("m_KeywordNames", Value::Array(WORDS.map(text).into())));
            form.push(("m_KeywordFlags", Value::Bytes(vec![0; WORDS.len()])));
        }
        let programs = ShaderPrograms::<ShaderEntry> {
            programs: entries,
            segmented: false,
        };
        let data = programs.write().unwrap();
        let blob = lz4_flex::block::compress(&data);
        let only = |value: usize| Value::Array(vec![Value::U32(value as u32)]);
        fields(vec![
            ("m_ParsedForm", fields(form)),
            ("platforms", only(D3D11 as usize)),
            ("offsets", only(0)),
            ("compressedLengths", only(blob.len())),
            ("decompressedLengths", only(data.len())),
            ("compressedBlob", Value::Bytes(blob)),
        ])
    }

    /// What `convert_shaders` does with one shader for instanced stereo.
    fn to_instanced(shader: &mut Value, player: bool) -> Result<(bool, Outcome)> {
        let limits = Limits::default();
        let has_own = has_own_instancing(shader, &limits)?;
        let outcome = if player {
            player::convert_shader(shader, &limits, true)?
        } else {
            convert_shader(shader, &limits)?
        };
        Ok((has_own, outcome))
    }

    /// The variants that Unity's post-processing package has.
    const OWN: &[(&[u16], bool)] = &[(&[], false), (&[1], false), (&[0], true), (&[0, 1], true)];

    #[test]
    fn passes_with_instancing_of_their_own_stay_as_they_are() {
        for player in [false, true] {
            let before = drawable(player, &[OWN, OWN]);
            let mut shader = before.clone();
            let (has_own, outcome) = to_instanced(&mut shader, player).unwrap();
            assert_eq!((has_own, outcome), (true, Outcome::AlreadyInstanced));
            assert_eq!(shader, before);
            assert_eq!(
                own_instancing_note(outcome, ""),
                "already single-pass instanced, by its own STEREO_INSTANCING_ENABLED variants"
            );

            // Another pass still gains what it needs, and is then done.
            let mut shader = drawable(player, &[OWN, &[(&[], false)]]);
            let own_pass = |shader: &Value| {
                let form = shader.field("m_ParsedForm").unwrap();
                passes(form).unwrap()[0].clone()
            };
            let before = own_pass(&shader);
            let (has_own, outcome) = to_instanced(&mut shader, player).unwrap();
            assert_eq!((has_own, outcome), (true, Outcome::FromMono));
            assert_eq!(own_pass(&shader), before);
            assert_eq!(
                own_instancing_note(outcome, "from its single-eye variants"),
                "from its single-eye variants; passes with their own \
                 STEREO_INSTANCING_ENABLED variants stay as they are"
            );
            let once = shader.clone();
            let again = to_instanced(&mut shader, player).unwrap();
            assert_eq!(again, (true, Outcome::AlreadyInstanced));
            assert_eq!(shader, once);
        }
    }

    #[test]
    fn other_programs_that_pick_a_slice_are_refused() {
        let slice: &[(&[u16], bool)] = &[(&[], true)];
        let beside_own: &[(&[u16], bool)] = &[(&[], true), (&[0], true)];
        for player in [false, true] {
            for passes in [&[slice] as &[_], &[OWN, slice], &[beside_own]] {
                let refused = to_instanced(&mut drawable(player, passes), player);
                let Err(Error::Unsupported(why)) = refused else {
                    panic!("{refused:?}");
                };
                assert_eq!(why, "shader already uses render target slices");
            }
        }
    }

    #[test]
    fn finds_screen_textures() {
        let grabbed = BTreeSet::from(["_Behind".to_owned()]);
        for (name, shadows, expected) in [
            ("_CameraDepthTexture", false, true),
            ("_Behind", false, true),
            ("_ShadowMapTexture", true, true),
            // A spot light's shadow map is not at screen size.
            ("_ShadowMapTexture", false, false),
            ("_MainTex", true, false),
        ] {
            assert_eq!(is_screen_texture(name, &grabbed, shadows), expected);
        }
    }
}
