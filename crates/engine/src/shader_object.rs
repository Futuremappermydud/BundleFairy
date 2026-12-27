//! Reads and edits Unity's `Shader` objects: the parsed form, which has
//! keywords, state and bindings, and the compiled programs it refers to.

use std::{collections::BTreeSet, ops::RangeInclusive};

use bundle_fairy_core::{Error, Limits, Result};
use bundle_fairy_unity::{
    ConstantBufferInfo, ShaderBinding, ShaderBindingKind, ShaderEntry, ShaderParameter,
    ShaderProgram, ShaderPrograms, StructParameter, Value,
};

pub const SHADER_CLASS: i32 = 48;
pub const D3D11: u64 = 4;
pub const SINGLE_PASS: &str = "UNITY_SINGLE_PASS_STEREO";
pub const INSTANCED: &str = "STEREO_INSTANCING_ON";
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

/// The compiled programs, and where they go in the shader object.
pub struct Blob<T = ShaderProgram> {
    pub programs: ShaderPrograms<T>,
    pub platform: usize,
    /// Entries already replaced, so that no pass overwrites another's.
    replaced: BTreeSet<usize>,
}

impl Blob {
    /// Reads the programs for one graphics API, which must be the only one.
    pub fn read(shader: &Value, api: u64, limits: &Limits) -> Result<Self> {
        read_blob(shader, api, false, limits, |data, segmented| {
            ShaderPrograms::parse(data, segmented, limits)
        })
    }

    /// The same for either generation of the format. From Unity 2021 on, the API
    /// has to be the only one.
    pub fn read_player(shader: &Value, api: u64, limits: &Limits) -> Result<PlayerBlob> {
        let is_player = shader
            .field("m_ParsedForm")?
            .get("m_KeywordNames")
            .is_some();
        Self::read_programs(shader, api, !is_player, limits)
    }

    /// Reads the programs for one of several graphics APIs. Only variants whose
    /// program type belongs to it refer to them.
    pub fn read_among(shader: &Value, api: u64, limits: &Limits) -> Result<PlayerBlob> {
        Self::read_programs(shader, api, true, limits)
    }

    fn read_programs(
        shader: &Value,
        api: u64,
        allow_multiple: bool,
        limits: &Limits,
    ) -> Result<PlayerBlob> {
        let form = shader.field("m_ParsedForm")?;
        let types = if api == D3D11 {
            D3D11_PROGRAMS
        } else {
            GLES3_PROGRAMS
        };
        let mut indices = BTreeSet::new();
        for pass in passes(form)? {
            for stage in STAGES.into_iter().chain(["progRayTracing"]) {
                for variant in stage_variants(pass, stage)? {
                    if let Some(index) = variant.parameter_index
                        && types.contains(&integer(variant.record, "m_GpuProgramType")?)
                    {
                        indices.insert(index);
                    }
                }
            }
        }
        read_blob(shader, api, allow_multiple, limits, |data, segmented| {
            ShaderPrograms::parse_with_parameters(data, segmented, &indices, limits)
        })
    }

    pub fn write(&self, shader: &mut Value) -> Result<()> {
        self.write_data(shader, self.programs.write()?)
    }

    /// Stores a program, in its old place if that is still free.
    pub fn store(&mut self, program: ShaderProgram, old: Option<usize>) -> Result<usize> {
        if let Some(index) = old
            && self.replaced.insert(index)
            && let Some(slot) = self.programs.programs.get_mut(index)
        {
            *slot = program;
            return Ok(index);
        }
        self.programs.programs.push(program);
        Ok(self.programs.programs.len() - 1)
    }
}

pub type PlayerBlob = Blob<ShaderEntry>;

impl PlayerBlob {
    pub fn write(&self, shader: &mut Value) -> Result<()> {
        self.write_data(shader, self.programs.write()?)
    }

    /// Replaces the entire table with a single graphics API and one segment.
    pub fn write_only(&mut self, shader: &mut Value, api: u32) -> Result<()> {
        for field in [
            "platforms",
            "offsets",
            "compressedLengths",
            "decompressedLengths",
        ] {
            let slots = array_mut(shader.field_mut(field)?)?;
            let chosen = slots
                .get(self.platform)
                .cloned()
                .ok_or_else(|| Error::Malformed(format!("no shader {field}")))?;
            *slots = vec![chosen];
        }
        // Not every version of Unity has this one.
        if let Some(counts) = shader.get_mut("stageCounts") {
            let counts = array_mut(counts)?;
            if let Some(chosen) = counts.get(self.platform).cloned() {
                *counts = vec![chosen];
            }
        }
        self.platform = 0;
        let platform = array_mut(shader.field_mut("platforms")?)?
            .first_mut()
            .ok_or_else(|| Error::Malformed("no shader platform".into()))?;
        set_integer(platform, api.into())?;
        self.write(shader)
    }

    /// Combines one variant with its stage metadata for bytecode translation.
    pub fn resolve(
        &self,
        pass: &Value,
        stage: &str,
        variant: &StageVariant,
    ) -> Result<ShaderProgram> {
        let mut program = self.programs.program(blob_index(variant.record)?)?.clone();
        let Some(index) = variant.parameter_index else {
            return Ok(program);
        };
        let delta = self.programs.parameters(index)?;
        let names = Names::new(pass)?;
        let common = pass.field(stage)?.field("m_CommonParameters")?;
        for raw in array(common.field("m_ConstantBuffers")?)? {
            program.buffers.push(common_buffer(raw, &names)?);
        }
        let common_count = program.buffers.len();
        for delta in &delta.buffers {
            if let Some(buffer) = program
                .buffers
                .iter_mut()
                .take(common_count)
                .find(|b| b.name == delta.name)
            {
                buffer.size = delta.size;
                buffer.parameters.extend(delta.parameters.iter().cloned());
                buffer.structs.extend(delta.structs.iter().cloned());
            } else {
                program.buffers.push(delta.clone());
            }
        }
        for (field, kind) in [
            ("m_ConstantBufferBindings", 1),
            ("m_TextureParams", 0),
            ("m_BufferParams", 2),
        ] {
            for raw in array(common.field(field)?)? {
                let name = names.name(num(raw, "m_NameIndex")?)?.to_owned();
                let register = num(raw, "m_Index")?;
                let kind = match kind {
                    0 => ShaderBindingKind::Texture {
                        dimension: num(raw, "m_Dim")?,
                        sampler: num(raw, "m_SamplerIndex")?,
                        multisampled: raw.field("m_MultiSampled")?.as_bool().ok_or_else(|| {
                            Error::Malformed("shader texture multisample flag".into())
                        })?,
                    },
                    1 => ShaderBindingKind::ConstantBuffer(0),
                    kind => ShaderBindingKind::Other { kind, value: 0 },
                };
                program.bindings.push(ShaderBinding {
                    name,
                    register,
                    kind,
                });
            }
        }
        program.bindings.extend(delta.bindings.iter().cloned());
        Ok(program)
    }
}

fn read_blob<T>(
    shader: &Value,
    api: u64,
    allow_multiple: bool,
    limits: &Limits,
    parse: impl FnOnce(&[u8], bool) -> Result<ShaderPrograms<T>>,
) -> Result<Blob<T>> {
    let platforms = shader.field("platforms")?.as_array().unwrap_or_default();
    let platform = platforms
        .iter()
        .position(|platform| platform.as_u64() == Some(api))
        .ok_or_else(|| Error::Unsupported(format!("no programs for graphics API {api}")))?;
    if !allow_multiple && platforms.len() != 1 {
        return Err(Error::Unsupported("several graphics APIs".into()));
    }
    let (offset, segmented) = segment(shader, "offsets", platform)?;
    let (length, _) = segment(shader, "compressedLengths", platform)?;
    let (size, _) = segment(shader, "decompressedLengths", platform)?;
    limits.check_unpacked(size)?;
    let malformed = || Error::Malformed("compressed shader programs".into());
    let compressed = shader
        .field("compressedBlob")?
        .as_bytes()
        .and_then(|blob| {
            let start = usize::try_from(offset).ok()?;
            blob.get(start..)?.get(..usize::try_from(length).ok()?)
        })
        .ok_or_else(malformed)?;
    let size = usize::try_from(size).map_err(|_| malformed())?;
    let data = lz4_flex::block::decompress(compressed, size).map_err(|_| malformed())?;
    if data.len() != size {
        return Err(malformed());
    }
    Ok(Blob {
        programs: parse(&data, segmented)?,
        platform,
        replaced: BTreeSet::new(),
    })
}

impl<T> Blob<T> {
    fn write_data(&self, shader: &mut Value, data: Vec<u8>) -> Result<()> {
        let compressed = lz4_flex::block::compress(&data);
        for (field, value) in [
            ("offsets", 0),
            ("compressedLengths", compressed.len()),
            ("decompressedLengths", data.len()),
        ] {
            let value = u32::try_from(value)
                .map_err(|_| Error::LimitExceeded("shader programs over 4 GiB".into()))?;
            let slot = array_mut(shader.field_mut(field)?)?
                .get_mut(self.platform)
                .ok_or_else(|| Error::Malformed(format!("no {field}")))?;
            match slot {
                Value::Array(segments) => *segments = vec![Value::U32(value)],
                slot => *slot = Value::U32(value),
            }
        }
        *shader.field_mut("compressedBlob")? = Value::Bytes(compressed);
        Ok(())
    }
}

/// The value for one platform, and whether it was in a list of segments.
pub fn segment(shader: &Value, field: &str, platform: usize) -> Result<(u64, bool)> {
    let value = shader
        .field(field)?
        .as_array()
        .and_then(|values| values.get(platform))
        .ok_or_else(|| Error::Malformed(format!("no {field}")))?;
    let (value, segmented) = match value {
        Value::Array(segments) => match segments.as_slice() {
            [only] => (only, true),
            _ => return Err(Error::Unsupported("shader with several segments".into())),
        },
        value => (value, false),
    };
    let value = value
        .as_u64()
        .ok_or_else(|| Error::Malformed(format!("{field} is not a number")))?;
    Ok((value, segmented))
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

/// A pass's `m_NameIndices`, which gives every name in it a number.
pub struct Names {
    entries: Vec<(String, i32)>,
}

impl Names {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn new(pass: &Value) -> Result<Self> {
        let malformed = || Error::Malformed("shader name table".into());
        let entries = pass
            .field("m_NameIndices")?
            .as_map()
            .ok_or_else(malformed)?
            .iter()
            .map(|(name, index)| {
                let index = index.as_i64().and_then(|index| i32::try_from(index).ok());
                Ok((
                    name.as_str().ok_or_else(malformed)?.to_owned(),
                    index.ok_or_else(malformed)?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self { entries })
    }

    pub fn name(&self, index: i32) -> Result<&str> {
        self.entries
            .iter()
            .find(|(_, known)| *known == index)
            .map(|(name, _)| name.as_str())
            .ok_or_else(|| Error::Malformed(format!("no shader name {index}")))
    }

    pub fn index(&mut self, name: &str) -> Result<i32> {
        if let Some((_, index)) = self.entries.iter().find(|(known, _)| known == name) {
            return Ok(*index);
        }
        let highest = self.entries.iter().map(|(_, index)| *index).max();
        let index = match highest {
            Some(index) => index
                .checked_add(1)
                .ok_or_else(|| Error::Unsupported("too many shader names".into()))?,
            None => 0,
        };
        self.entries.push((name.to_owned(), index));
        Ok(index)
    }

    /// Gives `new` the number that `old` had.
    #[allow(dead_code)]
    pub fn rename(&mut self, old: &str, new: &str) -> Result<i32> {
        if self.entries.iter().any(|(name, _)| name == new) {
            return Err(Error::Unsupported(format!("{new} is already in use")));
        }
        let entry = self.entries.iter_mut().find(|(name, _)| name == old);
        let (name, index) = entry.ok_or_else(|| Error::Malformed(format!("no name {old}")))?;
        *name = new.to_owned();
        Ok(*index)
    }

    /// Unity writes the table in name order.
    pub fn write(mut self, pass: &mut Value) -> Result<()> {
        self.entries.sort_unstable();
        let entries = self.entries.into_iter();
        *pass.field_mut("m_NameIndices")? = Value::Map(
            entries
                .map(|(name, index)| (Value::String(name.into_bytes()), Value::I32(index)))
                .collect(),
        );
        Ok(())
    }
}

fn num(value: &Value, field: &str) -> Result<i32> {
    i32::try_from(integer(value, field)?)
        .map_err(|_| Error::Unsupported(format!("large {field} in shader metadata")))
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .ok_or_else(|| Error::Malformed("expected a shader array".into()))
}

fn common_buffer(raw: &Value, names: &Names) -> Result<ConstantBufferInfo> {
    Ok(ConstantBufferInfo {
        name: names.name(num(raw, "m_NameIndex")?)?.to_owned(),
        size: num(raw, "m_Size")?,
        parameters: common_parameters(raw, names, "m_MatrixParams", "m_VectorParams")?,
        structs: array(raw.field("m_StructParams")?)?
            .iter()
            .map(|item| {
                Ok(StructParameter {
                    name: names.name(num(item, "m_NameIndex")?)?.to_owned(),
                    offset: num(item, "m_Index")?,
                    array_size: num(item, "m_ArraySize")?,
                    size: num(item, "m_StructSize")?,
                    members: common_parameters(item, names, "m_MatrixMembers", "m_VectorMembers")?,
                })
            })
            .collect::<Result<_>>()?,
    })
}

fn common_parameters(
    raw: &Value,
    names: &Names,
    matrices: &str,
    vectors: &str,
) -> Result<Vec<ShaderParameter>> {
    let mut parameters = Vec::new();
    for (field, matrix) in [(matrices, true), (vectors, false)] {
        for item in array(raw.field(field)?)? {
            parameters.push(ShaderParameter {
                name: names.name(num(item, "m_NameIndex")?)?.to_owned(),
                component: num(item, "m_Type")?,
                rows: if matrix { num(item, "m_RowCount")? } else { 1 },
                columns: if matrix { 4 } else { num(item, "m_Dim")? },
                is_matrix: matrix.into(),
                array_size: num(item, "m_ArraySize")?,
                offset: num(item, "m_Index")?,
            });
        }
    }
    Ok(parameters)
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

pub fn name_index(pass: &Value, name: &str) -> Result<Option<i32>> {
    let index = pass.field("m_NameIndices")?.get(name);
    Ok(index
        .and_then(Value::as_i64)
        .and_then(|index| i32::try_from(index).ok()))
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

#[cfg(test)]
mod tests {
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

    #[test]
    fn renames_and_adds_names() {
        let mut value = pass(&[("A", 4), (SINGLE_PASS, 2)]);
        let mut names = Names::new(&value).unwrap();
        assert_eq!(names.rename(SINGLE_PASS, INSTANCED).unwrap(), 2);
        assert!(names.rename("A", INSTANCED).is_err());
        assert_eq!(names.index("A").unwrap(), 4);
        assert_eq!(names.index("UnityStereoGlobals").unwrap(), 5);
        names.write(&mut value).unwrap();
        assert_eq!(
            value,
            pass(&[("A", 4), (INSTANCED, 2), ("UnityStereoGlobals", 5)])
        );

        let mut full = Names::new(&pass(&[("Max", i32::MAX)])).unwrap();
        assert_eq!(full.index("Max").unwrap(), i32::MAX);
        assert!(matches!(full.index("Overflow"), Err(Error::Unsupported(_))));
    }
}
