//! `RDEF`: names and types of constant buffers and resource bindings.
//!
//! Unity strips this chunk and keeps its own metadata, so no corpus shader has
//! one. Shaders compiled by other tools usually do. Decode only.

use std::fmt;

use bundle_fairy_core::{Error, Result};

use super::names::{Reader, record};
use crate::{
    sm5::ReturnType,
    token::{Unpack, token_enum},
};

token_enum! {
    BufferKind, "constant buffer kind" {
        Constant = 0 "cbuffer",
        Texture = 1 "tbuffer",
        InterfacePointers = 2 "interfaces",
        /// Describes the element type of a structured buffer.
        ResourceBindInfo = 3 "resource bind info",
    }
}

token_enum! {
    BindingKind, "resource binding kind" {
        ConstantBuffer = 0 "cbuffer",
        TextureBuffer = 1 "tbuffer",
        Texture = 2 "texture",
        Sampler = 3 "sampler",
        RwTyped = 4 "UAV",
        Structured = 5 "structured",
        RwStructured = 6 "rwstructured",
        ByteAddress = 7 "byte",
        RwByteAddress = 8 "rwbyte",
        Append = 9 "append",
        Consume = 10 "consume",
        RwStructuredWithCounter = 11 "rwstructured+counter",
    }
}

token_enum! {
    /// `D3D_SRV_DIMENSION`, which is numbered unlike the dimensions in bytecode.
    ViewDimension, "resource view dimension" {
        Unknown = 0 "NA",
        Buffer = 1 "buf",
        Texture1d = 2 "1d",
        Texture1dArray = 3 "1darray",
        Texture2d = 4 "2d",
        Texture2dArray = 5 "2darray",
        Texture2dMs = 6 "2dMS",
        Texture2dMsArray = 7 "2dMSarray",
        Texture3d = 8 "3d",
        TextureCube = 9 "cube",
        TextureCubeArray = 10 "cubearray",
        BufferEx = 11 "bufex",
    }
}

token_enum! {
    TypeClass, "shader type class" {
        Scalar = 0 "scalar",
        Vector = 1 "vector",
        MatrixRows = 2 "row_major matrix",
        MatrixColumns = 3 "matrix",
        Object = 4 "object",
        Struct = 5 "struct",
    }
}

token_enum! {
    /// The component types a constant buffer or structured buffer can hold.
    VariableType, "shader variable type" {
        Void = 0 "void",
        Bool = 1 "bool",
        Int = 2 "int",
        Float = 3 "float",
        Uint = 19 "uint",
        Double = 39 "double",
        Min8Float = 54 "min8float",
        Min10Float = 55 "min10float",
        Min16Float = 56 "min16float",
        Min12Int = 57 "min12int",
        Min16Int = 58 "min16int",
        Min16Uint = 59 "min16uint",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reflection {
    pub major: u8,
    pub minor: u8,
    /// Compiler flags, such as those for debugging or matrix packing.
    pub flags: u32,
    /// The compiler's name and version.
    pub creator: String,
    pub constant_buffers: Vec<ConstantBuffer>,
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantBuffer {
    pub name: String,
    pub kind: BufferKind,
    /// Bytes.
    pub size: u32,
    pub flags: u32,
    pub variables: Vec<Variable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    /// Bytes from the start of the buffer.
    pub offset: u32,
    pub size: u32,
    pub flags: u32,
    pub ty: Type,
    pub default: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Type {
    /// Shader Model 5 only.
    pub name: Option<String>,
    pub class: TypeClass,
    pub component: VariableType,
    pub rows: u16,
    pub columns: u16,
    /// Array length, or zero if not an array.
    pub elements: u16,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// Bytes from the start of the structure.
    pub offset: u32,
    pub ty: Type,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub name: String,
    pub kind: BindingKind,
    pub return_type: Option<ReturnType>,
    pub dimension: ViewDimension,
    /// The sample count of a multisampled texture, or the stride of a
    /// structured buffer. `u32::MAX` for other textures.
    pub samples: u32,
    pub slot: u32,
    pub count: u32,
    pub flags: u32,
}

/// Structures nest, and hostile offsets could form a loop.
const MAX_DEPTH: usize = 32;

impl Reflection {
    /// Decodes the data of an `RDEF` chunk.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let [
            buffers,
            buffer_table,
            bindings,
            binding_table,
            version,
            flags,
            creator,
        ] = reader.fields(0)?;
        let mut version = Unpack(version);
        let (minor, major) = (version.take(0, 8) as u8, version.take(8, 8) as u8);
        let extended = match (major, minor) {
            (4, 0 | 1) => false,
            (5, 0) => {
                // Marks the larger records, then gives the size of each kind.
                let sizes: [u32; 8] = reader.fields(28)?;
                if sizes != [u32::from_le_bytes(*b"RD11"), 60, 24, 32, 40, 36, 12, 0] {
                    return Err(Error::Unsupported("RDEF record sizes".into()));
                }
                true
            }
            _ => {
                return Err(Error::Unsupported(format!(
                    "RDEF for shader model {major}.{minor}"
                )));
            }
        };
        Ok(Self {
            major,
            minor,
            flags,
            creator: reader.string(creator)?,
            constant_buffers: (0..buffers)
                .map(|index| {
                    let start = record(buffer_table as usize, index, 24)?;
                    constant_buffer(&mut reader, start, extended)
                })
                .collect::<Result<_>>()?,
            bindings: (0..bindings)
                .map(|index| binding(&mut reader, record(binding_table as usize, index, 32)?))
                .collect::<Result<_>>()?,
        })
    }
}

fn constant_buffer(reader: &mut Reader, start: usize, extended: bool) -> Result<ConstantBuffer> {
    let [name, count, table, size, flags, kind] = reader.fields(start)?;
    let stride = if extended { 40 } else { 24 };
    let variables = (0..count)
        .map(|index| {
            let start = record(table as usize, index, stride)?;
            let [name, offset, size, flags, ty, default] = reader.fields(start)?;
            Ok(Variable {
                name: reader.string(name)?,
                offset,
                size,
                flags,
                ty: shader_type(reader, ty as usize, extended, 0)?,
                default: match default {
                    0 => None,
                    start => Some(reader.bytes(start, size)?),
                },
            })
        })
        .collect::<Result<_>>()?;
    Ok(ConstantBuffer {
        name: reader.string(name)?,
        kind: BufferKind::from_token(kind)?,
        size,
        flags,
        variables,
    })
}

fn shader_type(reader: &mut Reader, start: usize, extended: bool, depth: usize) -> Result<Type> {
    if depth > MAX_DEPTH {
        return Err(Error::LimitExceeded("shader type nesting".into()));
    }
    let [kind, shape, counts, table] = reader.fields(start)?;
    let name = if extended {
        // The four fields between describe interfaces and base classes.
        let [name] = reader.fields(record(start, 1, 32)?)?;
        Some(reader.string(name)?)
    } else {
        None
    };
    let members = (0..counts >> 16)
        .map(|index| {
            let [name, ty, offset] = reader.fields(record(table as usize, index, 12)?)?;
            Ok(Member {
                name: reader.string(name)?,
                offset,
                ty: shader_type(reader, ty as usize, extended, depth + 1)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Type {
        name,
        class: TypeClass::from_token(kind & 0xffff)?,
        component: VariableType::from_token(kind >> 16)?,
        rows: shape as u16,
        columns: (shape >> 16) as u16,
        elements: counts as u16,
        members,
    })
}

fn binding(reader: &mut Reader, start: usize) -> Result<Binding> {
    let [
        name,
        kind,
        return_type,
        dimension,
        samples,
        slot,
        count,
        flags,
    ] = reader.fields(start)?;
    Ok(Binding {
        name: reader.string(name)?,
        kind: BindingKind::from_token(kind)?,
        return_type: match return_type {
            0 => None,
            value => Some(ReturnType::from_token(value)?),
        },
        dimension: ViewDimension::from_token(dimension)?,
        samples,
        slot,
        count,
        flags,
    })
}

impl fmt::Display for Reflection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for buffer in &self.constant_buffers {
            writeln!(
                f,
                "// {} {} // {} bytes",
                buffer.kind, buffer.name, buffer.size
            )?;
            for variable in &buffer.variables {
                writeln!(
                    f,
                    "//   {} {} // offset {} size {}",
                    variable.ty, variable.name, variable.offset, variable.size
                )?;
            }
        }
        for binding in &self.bindings {
            writeln!(
                f,
                "// {} {} {} slot {} count {}",
                binding.name, binding.kind, binding.dimension, binding.slot, binding.count
            )?;
        }
        Ok(())
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            TypeClass::Struct => {
                write!(f, "struct {}", self.name.as_deref().unwrap_or_default())?;
            }
            TypeClass::Vector => write!(f, "{}{}", self.component, self.columns)?,
            TypeClass::MatrixRows | TypeClass::MatrixColumns => {
                write!(f, "{}{}x{}", self.component, self.rows, self.columns)?;
            }
            TypeClass::Scalar | TypeClass::Object => write!(f, "{}", self.component)?,
        }
        if self.elements != 0 {
            write!(f, "[{}]", self.elements)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One buffer holding `struct { float4 v; } s` and one 2D texture.
    fn chunk(major: u32) -> Vec<u8> {
        let extended = major == 5;
        let (header, variable, ty) = if extended { (60, 40, 36) } else { (28, 24, 16) };
        let buffer = header;
        let binding = buffer + 24;
        let var = binding + 32;
        let outer = var + variable;
        let inner = outer + ty;
        let member = inner + ty;
        let default = member + 12;
        let names = default + 16;
        let mut words = vec![1, buffer, 1, binding, major << 8, 7, names];
        if extended {
            words.extend([u32::from_le_bytes(*b"RD11"), 60, 24, 32, 40, 36, 12, 0]);
        }
        words.extend([names, 1, var, 16, 0, 0]);
        words.extend([names, 2, 5, 4, u32::MAX, 3, 1, 12]);
        words.extend([names, 0, 16, 2, outer, default]);
        if extended {
            words.extend([u32::MAX, 0, u32::MAX, 0]);
        }
        for shape in [[5, 0, 1 << 16, member], [1 | 3 << 16, 1 | 4 << 16, 0, 0]] {
            words.extend(shape);
            if extended {
                words.extend([0, 0, 0, 0, names]);
            }
        }
        words.extend([names, inner, 0]);
        words.extend([1.0f32.to_bits(); 4]);
        let mut data: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        data.extend(b"abc\0");
        data
    }

    #[test]
    fn decodes_both_record_sizes_and_rejects_truncation() {
        for major in [4, 5] {
            let data = chunk(major);
            let decoded = Reflection::decode(&data).unwrap();
            assert_eq!(u32::from(decoded.major), major);
            assert_eq!(decoded.creator, "abc");
            let binding = &decoded.bindings[0];
            assert_eq!(binding.dimension, ViewDimension::Texture2d);
            assert_eq!(binding.return_type, Some(ReturnType::Float));
            assert_eq!((binding.slot, binding.count), (3, 1));
            let variable = &decoded.constant_buffers[0].variables[0];
            assert_eq!(variable.default.as_ref().unwrap().len(), 16);
            assert_eq!(variable.ty.class, TypeClass::Struct);
            assert_eq!(variable.ty.members[0].ty.to_string(), "float4");
            assert_eq!(variable.ty.name.is_some(), major == 5);
            for len in 0..data.len() {
                assert!(Reflection::decode(&data[..len]).is_err(), "{len}");
            }
        }
    }

    #[test]
    fn bounds_recursive_types() {
        let mut data = chunk(4);
        // Point the member's type back at the structure that holds it.
        let (outer, member) = (28 + 24 + 32 + 24, 28 + 24 + 32 + 24 + 32);
        data[member + 4..member + 8].copy_from_slice(&(outer as u32).to_le_bytes());
        let result = Reflection::decode(&data);
        assert!(matches!(result, Err(Error::LimitExceeded(_))));
        // Many members, each repeating the loop, must also stop early.
        data[outer + 8..outer + 12].copy_from_slice(&(2u32 << 16).to_le_bytes());
        assert!(Reflection::decode(&data).is_err());
    }
}
