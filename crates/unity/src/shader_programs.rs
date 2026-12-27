//! Compiled shader programs, as stored in a `Shader` object's `compressedBlob`.
//!
//! From Unity 2021, the table also holds separate parameter entries.

use std::collections::{BTreeSet, HashMap};

use bundle_fairy_core::{Error, Limits, Result};

use crate::wire::{Endian, EndianReader, EndianWriter};

/// Every program compiled for one graphics API, in `m_BlobIndex` order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderPrograms<T = ShaderProgram> {
    pub programs: Vec<T>,
    /// From 2019.3, each table entry also names a segment.
    pub segmented: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderProgram {
    pub version: i32,
    /// Unity's program type, such as 15 for a Shader Model 4 vertex shader.
    pub kind: i32,
    statistics: [i32; 4],
    pub keywords: Vec<String>,
    /// Present in version 201806140 only.
    pub local_keywords: Option<Vec<String>>,
    /// A short prefix, then the DXBC container.
    pub code: Vec<u8>,
    /// A bit for each kind of vertex data used.
    pub source_map: i32,
    /// Vertex data and the attribute it goes to. Only Direct3D programs have it.
    pub channels: Vec<[i32; 2]>,
    /// The first has no name and holds loose parameters.
    pub buffers: Vec<ConstantBufferInfo>,
    pub bindings: Vec<ShaderBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShaderEntry {
    Program(ShaderProgram),
    Parameters(ShaderParameters),
}

/// The variant-specific portion of the metadata from Unity 2021 onward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderParameters {
    pub buffers: Vec<ConstantBufferInfo>,
    pub bindings: Vec<ShaderBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConstantBufferInfo {
    pub name: String,
    /// Bytes.
    pub size: i32,
    pub parameters: Vec<ShaderParameter>,
    pub structs: Vec<StructParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShaderParameter {
    pub name: String,
    /// 0 for floats, 1 for integers.
    pub component: i32,
    pub rows: i32,
    pub columns: i32,
    pub is_matrix: i32,
    /// Zero if not an array.
    pub array_size: i32,
    /// Bytes from the start of the buffer.
    pub offset: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StructParameter {
    pub name: String,
    pub offset: i32,
    pub array_size: i32,
    pub size: i32,
    pub members: Vec<ShaderParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShaderBinding {
    pub name: String,
    /// The `t#`, `cb#` or `u#` register.
    pub register: i32,
    pub kind: ShaderBindingKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderBindingKind {
    Texture {
        /// Unity's `TextureDimension`: 2 is 2D and 5 is a 2D array.
        dimension: i32,
        /// -1 if the texture has no sampler of its own.
        sampler: i32,
        multisampled: bool,
    },
    ConstantBuffer(i32),
    /// Structured buffers, unordered access views and samplers.
    Other {
        kind: i32,
        value: i32,
    },
}

const LOCAL_KEYWORDS: i32 = 201_806_140;
/// From here a texture's sampler has its own field.
const SAMPLER_FIELD: i32 = 201_802_150;
pub const PLAYER_BLOB_VERSION: i32 = 202_012_090;
const VERSIONS: [i32; 4] = [
    201_708_220,
    SAMPLER_FIELD,
    LOCAL_KEYWORDS,
    PLAYER_BLOB_VERSION,
];

impl ShaderPrograms {
    /// Reads one decompressed segment. `segmented` is true from Unity 2019.3.
    pub fn parse(data: &[u8], segmented: bool, limits: &Limits) -> Result<Self> {
        Self::parse_entries(data, segmented, limits, |_, entry| {
            ShaderProgram::parse(entry)
        })
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        self.write_entries(ShaderProgram::write)
    }
}

impl ShaderPrograms<ShaderEntry> {
    /// The parsed form identifies parameter entries through `m_ParameterBlobIndices`.
    pub fn parse_with_parameters(
        data: &[u8],
        segmented: bool,
        parameters: &BTreeSet<usize>,
        limits: &Limits,
    ) -> Result<Self> {
        let table = Self::parse_entries(data, segmented, limits, |index, entry| {
            if parameters.contains(&index) {
                ShaderParameters::parse(entry).map(ShaderEntry::Parameters)
            } else {
                ShaderProgram::parse(entry).map(ShaderEntry::Program)
            }
        })?;
        if parameters
            .last()
            .is_some_and(|index| *index >= table.programs.len())
        {
            return Err(Error::Malformed(
                "shader parameter index out of range".into(),
            ));
        }
        Ok(table)
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        self.write_entries(|entry| match entry {
            ShaderEntry::Program(program) => program.write(),
            ShaderEntry::Parameters(parameters) => parameters.write(),
        })
    }

    pub fn program(&self, index: usize) -> Result<&ShaderProgram> {
        match self.programs.get(index) {
            Some(ShaderEntry::Program(program)) => Ok(program),
            _ => Err(Error::Malformed(format!("no shader program {index}"))),
        }
    }

    pub fn parameters(&self, index: usize) -> Result<&ShaderParameters> {
        match self.programs.get(index) {
            Some(ShaderEntry::Parameters(parameters)) => Ok(parameters),
            _ => Err(Error::Malformed(format!(
                "no shader parameter entry {index}"
            ))),
        }
    }
}

impl<T> ShaderPrograms<T> {
    fn parse_entries(
        data: &[u8],
        segmented: bool,
        limits: &Limits,
        parse: impl Fn(usize, &[u8]) -> Result<T>,
    ) -> Result<Self> {
        let mut table = EndianReader::new(data, Endian::Little);
        let count = table.count()?;
        let (mut programs, mut used) = (Vec::new(), 0u64);
        for index in 0..count {
            let (offset, length) = (table.count()?, table.count()?);
            if segmented && table.i32()? != 0 {
                return Err(Error::Unsupported("shader with several segments".into()));
            }
            // Entries may overlap, so the input size does not bound the total.
            used = used.saturating_add(length as u64);
            limits.check_unpacked(used)?;
            let entry = data
                .get(offset..)
                .and_then(|rest| rest.get(..length))
                .ok_or_else(|| Error::Malformed("shader program out of range".into()))?;
            programs.push(parse(index, entry)?);
        }
        Ok(Self {
            programs,
            segmented,
        })
    }

    /// Writes the segment. Equal programs share one copy.
    fn write_entries(&self, write: impl Fn(&T) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
        let stride = if self.segmented { 12 } else { 8 };
        let start = 4 + self.programs.len() * stride;
        let mut table = EndianWriter::new(Endian::Little);
        table.count(self.programs.len())?;
        let (mut data, mut known) = (Vec::new(), HashMap::new());
        for program in &self.programs {
            let entry = write(program)?;
            let length = entry.len();
            let offset = *known.entry(entry).or_insert_with_key(|entry| {
                let offset = start + data.len();
                data.extend(entry);
                offset
            });
            table.count(offset)?;
            table.count(length)?;
            if self.segmented {
                table.count(0)?;
            }
        }
        let mut out = table.out;
        out.append(&mut data);
        Ok(out)
    }
}

impl ShaderProgram {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut reader = EndianReader::new(data, Endian::Little);
        let input = &mut reader;
        let version = input.i32()?;
        if !VERSIONS.contains(&version) {
            return Err(Error::Unsupported(format!(
                "shader program version {version}"
            )));
        }
        let kind = input.i32()?;
        let statistics = [input.i32()?, input.i32()?, input.i32()?, input.i32()?];
        let keywords = list(input, string)?;
        let local_keywords = match version {
            LOCAL_KEYWORDS => Some(list(input, string)?),
            _ => None,
        };
        let code = bytes(input)?;
        let source_map = input.i32()?;
        let channels = list(input, |input| Ok([input.i32()?, input.i32()?]))?;
        let (buffers, bindings) = if version == PLAYER_BLOB_VERSION {
            (Vec::new(), Vec::new())
        } else {
            let meta = ShaderParameters::read_body(input, version)?;
            (meta.buffers, meta.bindings)
        };
        finish(input, "program")?;
        Ok(Self {
            version,
            kind,
            statistics,
            keywords,
            local_keywords,
            code,
            source_map,
            channels,
            buffers,
            bindings,
        })
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        let mut writer = EndianWriter::new(Endian::Little);
        let out = &mut writer;
        ints(out, &[self.version, self.kind]);
        ints(out, &self.statistics);
        for keywords in [Some(&self.keywords), self.local_keywords.as_ref()]
            .into_iter()
            .flatten()
        {
            out.count(keywords.len())?;
            for keyword in keywords {
                put_bytes(out, keyword.as_bytes())?;
            }
        }
        put_bytes(out, &self.code)?;
        ints(out, &[self.source_map]);
        out.count(self.channels.len())?;
        for channel in &self.channels {
            ints(out, channel);
        }
        if self.version != PLAYER_BLOB_VERSION {
            put_metadata(out, self.version, &self.buffers, &self.bindings)?;
        }
        Ok(writer.out)
    }

    /// A copy with other code and nothing bound to it.
    pub fn with_code(&self, kind: i32, code: Vec<u8>) -> Self {
        Self {
            kind,
            statistics: [0; 4],
            code,
            source_map: 0,
            channels: Vec::new(),
            buffers: vec![ConstantBufferInfo {
                name: String::new(),
                size: 0,
                parameters: Vec::new(),
                structs: Vec::new(),
            }],
            bindings: Vec::new(),
            ..self.clone()
        }
    }

    pub fn has_keyword(&self, keyword: &str) -> bool {
        self.keywords.iter().any(|known| known == keyword)
    }
}

impl ShaderParameters {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let input = &mut EndianReader::new(data, Endian::Little);
        let version = input.i32()?;
        if version != PLAYER_BLOB_VERSION {
            return Err(Error::Unsupported(format!(
                "shader parameter blob version {version}"
            )));
        }
        let parameters = Self::read_body(input, version)?;
        finish(input, "parameter entry")?;
        Ok(parameters)
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        let mut out = EndianWriter::new(Endian::Little);
        ints(&mut out, &[PLAYER_BLOB_VERSION]);
        put_metadata(&mut out, PLAYER_BLOB_VERSION, &self.buffers, &self.bindings)?;
        Ok(out.out)
    }

    fn read_body(input: &mut EndianReader, version: i32) -> Result<Self> {
        Ok(Self {
            buffers: list(input, |input| {
                Ok(ConstantBufferInfo {
                    name: string(input)?,
                    size: input.i32()?,
                    parameters: list(input, ShaderParameter::parse)?,
                    structs: list(input, |input| {
                        Ok(StructParameter {
                            name: string(input)?,
                            offset: input.i32()?,
                            array_size: input.i32()?,
                            size: input.i32()?,
                            members: list(input, ShaderParameter::parse)?,
                        })
                    })?,
                })
            })?,
            bindings: list(input, |input| ShaderBinding::parse(input, version))?,
        })
    }
}

fn finish(input: &EndianReader, kind: &str) -> Result<()> {
    match input.inner.rest().len() {
        0 => Ok(()),
        left => Err(Error::Malformed(format!(
            "{left} bytes left after a shader {kind}"
        ))),
    }
}

fn put_metadata(
    out: &mut EndianWriter,
    version: i32,
    buffers: &[ConstantBufferInfo],
    bindings: &[ShaderBinding],
) -> Result<()> {
    out.count(buffers.len())?;
    for buffer in buffers {
        put_bytes(out, buffer.name.as_bytes())?;
        ints(out, &[buffer.size]);
        put_parameters(out, &buffer.parameters)?;
        out.count(buffer.structs.len())?;
        for item in &buffer.structs {
            put_bytes(out, item.name.as_bytes())?;
            ints(out, &[item.offset, item.array_size, item.size]);
            put_parameters(out, &item.members)?;
        }
    }
    out.count(bindings.len())?;
    for binding in bindings {
        binding.write(out, version)?;
    }
    Ok(())
}

impl ShaderParameter {
    fn parse(input: &mut EndianReader) -> Result<Self> {
        Ok(Self {
            name: string(input)?,
            component: input.i32()?,
            rows: input.i32()?,
            columns: input.i32()?,
            is_matrix: input.i32()?,
            array_size: input.i32()?,
            offset: input.i32()?,
        })
    }
}

impl ShaderBinding {
    fn parse(input: &mut EndianReader, version: i32) -> Result<Self> {
        let name = string(input)?;
        let (kind, register, value) = (input.i32()?, input.i32()?, input.i32()?);
        let kind = match kind {
            0 => {
                let last = input.i32()?;
                let (dimension, sampler, flag) = if version >= SAMPLER_FIELD {
                    (last >> 1, value, last & 1)
                } else {
                    // The sampler is signed, so this keeps -1.
                    (value & 0xff, value >> 8, last)
                };
                if !(0..=0xff).contains(&dimension) || !(0..=1).contains(&flag) {
                    return Err(Error::Unsupported(format!("texture binding of {name}")));
                }
                ShaderBindingKind::Texture {
                    dimension,
                    sampler,
                    multisampled: flag != 0,
                }
            }
            1 => ShaderBindingKind::ConstantBuffer(value),
            kind => ShaderBindingKind::Other { kind, value },
        };
        Ok(Self {
            name,
            register,
            kind,
        })
    }

    fn write(&self, out: &mut EndianWriter, version: i32) -> Result<()> {
        put_bytes(out, self.name.as_bytes())?;
        match self.kind {
            ShaderBindingKind::Texture {
                dimension,
                sampler,
                multisampled,
            } => {
                let flag = i32::from(multisampled);
                let fields = if version >= SAMPLER_FIELD {
                    [sampler, dimension << 1 | flag]
                } else {
                    [sampler << 8 | dimension, flag]
                };
                ints(out, &[0, self.register]);
                ints(out, &fields);
            }
            ShaderBindingKind::ConstantBuffer(value) => ints(out, &[1, self.register, value]),
            ShaderBindingKind::Other { kind, value } => ints(out, &[kind, self.register, value]),
        }
        Ok(())
    }
}

fn list<T>(
    input: &mut EndianReader,
    item: impl Fn(&mut EndianReader) -> Result<T>,
) -> Result<Vec<T>> {
    // Every item takes input, so a false count fails before it costs much.
    (0..input.count()?).map(|_| item(input)).collect()
}

fn bytes(input: &mut EndianReader) -> Result<Vec<u8>> {
    let len = input.count()?;
    let bytes = input.take(len)?.to_vec();
    input.align(4)?;
    Ok(bytes)
}

fn string(input: &mut EndianReader) -> Result<String> {
    String::from_utf8(bytes(input)?).map_err(|_| Error::Malformed("shader name is not text".into()))
}

fn ints(out: &mut EndianWriter, values: &[i32]) {
    for value in values {
        out.le(value.to_le_bytes());
    }
}

fn put_bytes(out: &mut EndianWriter, bytes: &[u8]) -> Result<()> {
    out.count(bytes.len())?;
    out.bytes(bytes);
    out.align(4);
    Ok(())
}

fn put_parameters(out: &mut EndianWriter, parameters: &[ShaderParameter]) -> Result<()> {
    out.count(parameters.len())?;
    for item in parameters {
        put_bytes(out, item.name.as_bytes())?;
        ints(
            out,
            &[
                item.component,
                item.rows,
                item.columns,
                item.is_matrix,
                item.array_size,
                item.offset,
            ],
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(version: i32) -> ShaderProgram {
        let parameter = ShaderParameter {
            name: "unity_MatrixVP".into(),
            component: 0,
            rows: 4,
            columns: 4,
            is_matrix: 1,
            array_size: 0,
            offset: 272,
        };
        let texture = |register, sampler| ShaderBinding {
            name: "_MainTex".into(),
            register,
            kind: ShaderBindingKind::Texture {
                dimension: 2,
                sampler,
                multisampled: false,
            },
        };
        ShaderProgram {
            version,
            kind: 15,
            statistics: [1, 2, 3, 4],
            keywords: vec!["POINT".into()],
            local_keywords: (version == LOCAL_KEYWORDS).then(|| vec!["_A".into()]),
            code: vec![1, 2, 3, 4, 5],
            source_map: 25,
            channels: vec![[0, 0], [4, 5]],
            buffers: vec![ConstantBufferInfo {
                name: "UnityPerFrame".into(),
                size: 368,
                parameters: vec![parameter.clone()],
                structs: vec![StructParameter {
                    name: "s".into(),
                    offset: 0,
                    array_size: 2,
                    size: 64,
                    members: vec![parameter],
                }],
            }],
            bindings: vec![
                texture(0, 3),
                texture(1, -1),
                ShaderBinding {
                    name: "UnityPerFrame".into(),
                    register: 1,
                    kind: ShaderBindingKind::ConstantBuffer(0),
                },
                ShaderBinding {
                    name: "_Buffer".into(),
                    register: 2,
                    kind: ShaderBindingKind::Other { kind: 2, value: 0 },
                },
            ],
        }
    }

    #[test]
    fn round_trips_every_version_and_shares_equal_programs() {
        for version in VERSIONS {
            let mut one = program(version);
            if version == PLAYER_BLOB_VERSION {
                one.buffers.clear();
                one.bindings.clear();
            }
            let entry = one.write().unwrap();
            assert_eq!(ShaderProgram::parse(&entry).unwrap(), one);
            for len in 0..entry.len() {
                assert!(ShaderProgram::parse(&entry[..len]).is_err());
            }
            for segmented in [false, true] {
                let all = ShaderPrograms {
                    programs: vec![one.clone(), one.clone()],
                    segmented,
                };
                let data = all.write().unwrap();
                assert_eq!(
                    data.len(),
                    4 + 2 * (8 + usize::from(segmented) * 4) + entry.len()
                );
                let limits = Limits::default();
                assert_eq!(
                    ShaderPrograms::parse(&data, segmented, &limits).unwrap(),
                    all
                );
            }
        }
    }

    #[test]
    fn reads_interleaved_player_entries() {
        let bytes = [
            2i32,
            28,
            28,
            0,
            56,
            52,
            0, // two table entries
            PLAYER_BLOB_VERSION,
            1,
            0,
            0,
            0,
            0,
            0, // one empty buffer and no bindings
            PLAYER_BLOB_VERSION,
            15,
            8,
            0,
            0,
            2,
            0,
            2,
            0x4241,
            1,
            1,
            0,
            0,
        ]
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect::<Vec<_>>();
        let limits = Limits::default();
        let table =
            ShaderPrograms::parse_with_parameters(&bytes, true, &BTreeSet::from([0]), &limits)
                .unwrap();
        let program = table.program(1).unwrap();
        assert_eq!(program.code, b"AB");
        assert_eq!(program.channels, [[0, 0]]);
        assert_eq!(table.parameters(0).unwrap().buffers.len(), 1);
        assert_eq!(table.write().unwrap(), bytes);
        assert!(table.program(0).is_err());
        assert!(table.parameters(1).is_err());
    }

    #[test]
    fn rejects_other_versions() {
        let mut entry = program(LOCAL_KEYWORDS).write().unwrap();
        entry[..4].copy_from_slice(&0i32.to_le_bytes());
        assert!(matches!(
            ShaderProgram::parse(&entry),
            Err(Error::Unsupported(_))
        ));
    }
}
