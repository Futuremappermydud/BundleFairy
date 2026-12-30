//! Reads and edits Unity's `Shader` objects: the parsed form, which has
//! keywords, state and bindings, and the compiled programs it refers to.

use std::{collections::BTreeSet, ops::RangeInclusive};

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::{ShaderProgram, Value};

mod blob;
mod names;
mod records;

pub use blob::*;
pub use names::*;
pub use records::*;

pub const SHADER_CLASS: i32 = 48;
/// Unity's numbers for graphics APIs.
pub const D3D11: u64 = 4;
pub const GLES3: u64 = 9;
pub const SINGLE_PASS: &str = "UNITY_SINGLE_PASS_STEREO";
pub const INSTANCED: &str = "STEREO_INSTANCING_ON";
/// The same in Unity's post-processing package, whose script turns it on and says
/// which slice to draw into.
pub const OWN_INSTANCED: &str = "STEREO_INSTANCING_ENABLED";
pub const MULTIVIEW: &str = "STEREO_MULTIVIEW_ON";
/// Shadows from a screen-sized image, which Unity does not make on Android. The
/// same keyword there means reading the light's own shadow map.
pub const SCREEN_SHADOWS: &str = "SHADOWS_SCREEN";
pub const STEREO_GLOBALS: &str = "UnityStereoGlobals";
pub const STEREO_GLOBALS_SIZE: i32 = 68 * 16;
pub const TEXTURE_2D: i32 = 2;
pub const TEXTURE_2D_ARRAY: i32 = 5;
pub const STAGES: [&str; 5] = [
    "progVertex",
    "progHull",
    "progDomain",
    "progGeometry",
    "progFragment",
];
/// `m_Type` of a pass that grabs the screen into a texture.
pub const GRAB_PASS: i64 = 2;

pub fn in_shader(name: &str, error: Error) -> Error {
    match error {
        Error::Unsupported(what) => Error::Unsupported(format!("shader {name}: {what}")),
        Error::Malformed(what) => Error::Malformed(format!("shader {name}: {what}")),
        other => other,
    }
}

/// `m_GpuProgramType` for Direct3D 11.
pub const D3D11_PROGRAMS: RangeInclusive<i64> = 15..=22;
/// The same for OpenGL ES 3.1 with extensions, 3.1 and 3.0.
pub const GLES3_PROGRAMS: RangeInclusive<i64> = 2..=4;

/// Leaves only the records of one graphics API. The legacy parsed form mixes
/// those of all, each with places in its own segment. The program type tells
/// them apart.
pub fn keep_programs(pass: &mut Value, types: RangeInclusive<i64>) -> Result<()> {
    let is_kept = |record: &Value| {
        let kind = record.get("m_GpuProgramType").and_then(Value::as_i64);
        kind.is_some_and(|kind| types.contains(&kind))
    };
    for stage in STAGES {
        let Some(stage) = pass.get_mut(stage) else {
            continue;
        };
        let records = array_mut(stage.field_mut("m_SubPrograms")?)?;
        let mut before = records.len();
        records.retain(is_kept);
        let mut after = records.len();

        // Unity 2021 has groups of them, next to equal ones of parameters.
        let mut kept = Vec::new();
        if let Some(groups) = stage.get_mut("m_PlayerSubPrograms") {
            for group in array_mut(groups)? {
                let records = array_mut(group)?;
                let keep: Vec<_> = records.iter().map(is_kept).collect();
                before += records.len();
                records.retain(is_kept);
                after += records.len();
                kept.push(keep);
            }
        }
        if let Some(groups) = stage.get_mut("m_ParameterBlobIndices") {
            for (group, keep) in array_mut(groups)?.iter_mut().zip(kept) {
                let indices = array_mut(group)?;
                if indices.len() != keep.len() {
                    return Err(Error::Malformed("shader parameter indices".into()));
                }
                let mut keep = keep.into_iter();
                indices.retain(|_| keep.next().unwrap_or(true));
            }
        }
        if before > 0 && after == 0 {
            return Err(Error::Unsupported(
                "a stage without variants for this graphics API".into(),
            ));
        }
    }
    Ok(())
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .ok_or_else(|| Error::Malformed("expected a shader array".into()))
}

/// Textures that Unity makes at screen size, which gain a slice for each eye.
pub fn is_screen_texture(name: &str, grabbed: &BTreeSet<String>, screen_shadows: bool) -> bool {
    match name {
        "_CameraDepthTexture" | "_CameraDepthNormalsTexture" | "_CameraMotionVectorsTexture" => {
            true
        }
        "_ShadowMapTexture" => screen_shadows,
        name => grabbed.contains(name),
    }
}

/// Splits a program's code into Unity's prefix and the DXBC container.
pub fn split(program: &ShaderProgram) -> Result<(&[u8], &[u8])> {
    let length = match program.code.first() {
        Some(1) => 6,
        Some(2) => 38,
        _ => return Err(Error::Unsupported("unknown Direct3D shader prefix".into())),
    };
    match program.code.split_at_checked(length) {
        Some((prefix, container)) if container.starts_with(b"DXBC") => Ok((prefix, container)),
        _ => Err(Error::Unsupported("shader program is not DXBC".into())),
    }
}

pub fn program_at(programs: &[ShaderProgram], index: usize) -> Result<&ShaderProgram> {
    programs
        .get(index)
        .ok_or_else(|| Error::Malformed(format!("no shader program {index}")))
}

pub fn passes(form: &Value) -> Result<Vec<&Value>> {
    let mut found = Vec::new();
    for sub_shader in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
        found.extend(sub_shader.field("m_Passes")?.as_array().unwrap_or_default());
    }
    Ok(found)
}

pub fn stage_programs<'a>(pass: &'a Value, stage: &str) -> Result<&'a [Value]> {
    match pass.get(stage) {
        Some(stage) => Ok(stage.field("m_SubPrograms")?.as_array().unwrap_or_default()),
        None => Ok(&[]),
    }
}

/// Makes a pass say that it is for one graphics API, if it says anything. Unity
/// leaves the list empty for passes that never have programs, such as `GrabPass`.
pub fn set_platform(pass: &mut Value, api: u8) {
    if let Some(Value::Bytes(platforms)) = pass.get_mut("m_Platforms")
        && !platforms.is_empty()
    {
        *platforms = vec![api];
    }
}

/// Whether any stage of a pass has variants.
pub fn has_variants(pass: &Value) -> Result<bool> {
    for stage in STAGES {
        if !stage_variants(pass, stage)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub struct StageVariant<'a> {
    pub record: &'a Value,
    pub parameter_index: Option<usize>,
    /// Slot in the parallel player variant arrays.
    pub group: usize,
}

pub fn stage_variants<'a>(pass: &'a Value, stage: &str) -> Result<Vec<StageVariant<'a>>> {
    let mut found = stage_programs(pass, stage)?
        .iter()
        .map(|record| StageVariant {
            record,
            parameter_index: None,
            group: 0,
        })
        .collect::<Vec<_>>();
    if let Some(stage) = pass.get(stage)
        && let Some(player) = stage.get("m_PlayerSubPrograms")
    {
        let player = array(player)?;
        let params = array(stage.field("m_ParameterBlobIndices")?)?;
        if player.len() != params.len() || !found.is_empty() && !player.is_empty() {
            return Err(Error::Unsupported(
                "mixed or unpaired shader player variant groups".into(),
            ));
        }
        for (group, (records, indices)) in player.iter().zip(params).enumerate() {
            let (records, indices) = (array(records)?, array(indices)?);
            if records.len() != indices.len() {
                return Err(Error::Malformed("unpaired shader player variants".into()));
            }
            for (record, index) in records.iter().zip(indices) {
                let index = index
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .ok_or_else(|| Error::Malformed("shader parameter entry index".into()))?;
                found.push(StageVariant {
                    record,
                    parameter_index: Some(index),
                    group,
                });
            }
        }
    }
    Ok(found)
}

/// Resolves parsed keyword indices in either generation of the shader format.
pub fn variant_keywords(form: &Value, pass: &Value, record: &Value) -> Result<Vec<String>> {
    let mut found = Vec::new();
    visit_keywords(form, pass, record, |word| {
        found.push(word.to_owned());
        Ok(())
    })?;
    Ok(found)
}

// A listing may reference the same long keyword many times. Let the writer
// charge each occurrence against its budget before making a copy.
pub fn visit_keywords(
    form: &Value,
    pass: &Value,
    record: &Value,
    mut visit: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let global = form.get("m_KeywordNames").map(array).transpose()?;
    let names = if global.is_none() {
        Some(Names::new(pass)?)
    } else {
        None
    };
    for field in keyword_fields(record) {
        for index in array(record.field(field)?)? {
            let index = index
                .as_i64()
                .and_then(|index| i32::try_from(index).ok())
                .ok_or_else(|| Error::Malformed("shader keyword index".into()))?;
            let word = match (global, &names) {
                (_, Some(names)) => names.name(index)?,
                (Some(global), None) => usize::try_from(index)
                    .ok()
                    .and_then(|index| global.get(index))
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Malformed(format!("no shader keyword {index}")))?,
                _ => return Err(Error::Malformed("no shader keyword table".into())),
            };
            visit(word)?;
        }
    }
    Ok(())
}

/// The number of a keyword in the shader's table, which Unity has from 2021 on.
pub fn keyword_index(form: &Value, keyword: &str) -> Result<Option<u16>> {
    array(form.field("m_KeywordNames")?)?
        .iter()
        .position(|word| word.as_str() == Some(keyword))
        .map(|index| {
            u16::try_from(index).map_err(|_| Error::Unsupported("too many shader keywords".into()))
        })
        .transpose()
}

/// The same, after adding the keyword if the shader does not have it.
pub fn register_keyword(form: &mut Value, keyword: &str) -> Result<u16> {
    if let Some(index) = keyword_index(form, keyword)? {
        return Ok(index);
    }
    let names = array_mut(form.field_mut("m_KeywordNames")?)?;
    let index = u16::try_from(names.len())
        .map_err(|_| Error::Unsupported("too many shader keywords".into()))?;
    names.push(Value::String(keyword.as_bytes().to_vec()));
    match form.field_mut("m_KeywordFlags")? {
        Value::Bytes(flags) if flags.len() == usize::from(index) => flags.push(0),
        _ => return Err(Error::Unsupported("shader keyword flags".into())),
    }
    Ok(index)
}

/// Adds a keyword to those that a pass knows.
pub fn allow_keyword(pass: &mut Value, keyword: u16) -> Result<()> {
    if let Some(mask) = pass.get_mut("m_SerializedKeywordStateMask") {
        insert_keyword(array_mut(mask)?, keyword);
    }
    Ok(())
}

/// Adds a keyword to a sorted list, unless it is there.
pub fn insert_keyword(list: &mut Vec<Value>, keyword: u16) {
    let word = Value::U16(keyword);
    if !list.contains(&word) {
        list.push(word);
        list.sort_by_key(Value::as_i64);
    }
}

pub fn subprograms(pass: &Value) -> Result<Vec<&Value>> {
    let mut found = Vec::new();
    for stage in STAGES {
        found.extend(stage_programs(pass, stage)?);
    }
    Ok(found)
}

pub const LOCAL_KEYWORDS: &str = "m_LocalKeywordIndices";

/// Unity 2019 split keywords into global and local ones. Global ones, or all
/// before that, come first.
pub fn keyword_fields(program: &Value) -> &'static [&'static str] {
    if program.get("m_KeywordIndices").is_some() {
        &["m_KeywordIndices"]
    } else {
        &["m_GlobalKeywordIndices", LOCAL_KEYWORDS]
    }
}

pub fn keyword_field(program: &Value) -> &'static str {
    match keyword_fields(program) {
        [global, ..] => global,
        [] => "",
    }
}

pub fn keywords(program: &Value) -> Result<impl Iterator<Item = i32>> {
    let indices = program.field(keyword_field(program))?;
    let indices = indices.as_array().unwrap_or_default().iter();
    Ok(indices.filter_map(|index| i32::try_from(index.as_i64()?).ok()))
}

pub fn blob_index(program: &Value) -> Result<usize> {
    usize::try_from(integer(program, "m_BlobIndex")?)
        .map_err(|_| Error::Malformed("negative shader program index".into()))
}

pub fn integer(value: &Value, field: &str) -> Result<i64> {
    let number = value.field(field)?.as_i64();
    number.ok_or_else(|| Error::Malformed(format!("{field} is not a number")))
}

/// Changes a number without changing its type, which the type tree fixes.
pub fn set_integer(slot: &mut Value, new: i64) -> Result<()> {
    let range = |_| Error::Unsupported(format!("{new} does not fit in its field"));
    match slot {
        Value::I8(old) => *old = new.try_into().map_err(range)?,
        Value::U8(old) => *old = new.try_into().map_err(range)?,
        Value::I16(old) => *old = new.try_into().map_err(range)?,
        Value::U16(old) => *old = new.try_into().map_err(range)?,
        Value::I32(old) => *old = new.try_into().map_err(range)?,
        Value::U32(old) => *old = new.try_into().map_err(range)?,
        Value::U64(old) => *old = new.try_into().map_err(range)?,
        Value::I64(old) => *old = new,
        _ => return Err(Error::Malformed("expected a number".into())),
    }
    Ok(())
}

pub fn array_mut(value: &mut Value) -> Result<&mut Vec<Value>> {
    match value {
        Value::Array(values) => Ok(values),
        _ => Err(Error::Malformed("expected an array".into())),
    }
}

pub fn unsigned(value: i32) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Malformed(format!("negative shader field {value}")))
}

pub fn signed(value: u32) -> Result<i32> {
    i32::try_from(value).map_err(|_| Error::Unsupported(format!("shader field {value}")))
}
