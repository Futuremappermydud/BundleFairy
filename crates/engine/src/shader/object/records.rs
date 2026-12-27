//! The variants of a stage as the parsed form lists them.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::{ShaderBindingKind, ShaderParameter, ShaderProgram, Value};

use super::*;

/// What Unity adds to a variant's `m_ShaderRequirements` for multiview.
pub const MULTIVIEW_REQUIREMENTS: i64 = 0xfeb;

/// What tessellation adds to `m_ShaderRequirements`.
pub const PATCH_REQUIREMENTS: i64 = 0x30000;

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

pub fn fields(fields: Vec<(&str, Value)>) -> Value {
    let fields = fields.into_iter();
    Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
}

pub fn small(value: i32) -> Result<Value> {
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
