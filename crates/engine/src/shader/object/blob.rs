//! The compiled programs of a shader object.

use std::collections::BTreeSet;

use bundle_fairy_core::{Error, Limits, Result};
use bundle_fairy_unity::{
    ConstantBufferInfo, ShaderBinding, ShaderBindingKind, ShaderEntry, ShaderParameter,
    ShaderProgram, ShaderPrograms, StructParameter, Value,
};

use super::*;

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

fn num(value: &Value, field: &str) -> Result<i32> {
    i32::try_from(integer(value, field)?)
        .map_err(|_| Error::Unsupported(format!("large {field} in shader metadata")))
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
