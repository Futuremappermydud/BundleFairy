use bundle_fairy_core::{Error, Result};

use super::{
    declaration::{Declaration, Dimension, ReturnType, return_token, unpack_return_type},
    opcode::Opcode,
    operand::{ComponentMask, Operand},
    tokens::Tokens,
};
use crate::token::{Pack, Unpack, invalid, token_enum};

token_enum! {
    Stage, "shader stage" {
        Pixel = 0 "ps",
        Vertex = 1 "vs",
        Geometry = 2 "gs",
        Hull = 3 "hs",
        Domain = 4 "ds",
        Compute = 5 "cs",
    }
}

token_enum! {
    Test, "condition" {
        Zero = 0 "_z",
        NonZero = 1 "_nz",
    }
}

token_enum! {
    /// Custom data other than the immediate constant buffer.
    CustomDataClass, "custom data class" {
        Comment = 0 "comment",
        DebugInfo = 1 "debug info",
        Opaque = 2 "opaque",
        ShaderMessage = 4 "shader message",
        ClipPlaneMappings = 5 "clip plane mappings",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub stage: Stage,
    /// Shader Model version: 4.0, 4.1 or 5.0.
    pub major: u8,
    pub minor: u8,
    pub instructions: Vec<Instruction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    Declaration(Declaration),
    /// The rows of the `icb` register.
    ImmediateConstantBuffer(Vec<[u32; 4]>),
    /// Kept as is. It does not affect what the shader computes.
    CustomData {
        class: CustomDataClass,
        data: Vec<u32>,
    },
    Operation(Operation),
}

/// An instruction with ordinary operands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub opcode: Opcode,
    pub control: Control,
    /// Clamp the result to 0..=1.
    pub saturate: bool,
    /// Components whose result must not be changed by optimisation.
    pub precise: ComponentMask,
    /// Texel offset for U, V and W, each in -8..=7.
    pub offsets: Option<[i8; 3]>,
    /// Shader Model 5 repeats the declared shape on each access.
    pub shape: Option<ResourceShape>,
    pub return_type: Option<[ReturnType; 4]>,
    /// Destinations first. See [`Opcode::destinations`].
    pub operands: Vec<Operand>,
}

/// Settings that belong to particular opcodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    None,
    /// For [`Opcode::is_conditional`] opcodes.
    Test(Test),
    /// For `resinfo`.
    ResourceInfo(InfoReturn),
    /// For `sampleinfo`: true for integers, false for floats.
    SampleInfo {
        uint: bool,
    },
    /// For `sync`.
    Sync {
        threads: bool,
        shared_memory: bool,
        uav_group: bool,
        uav_global: bool,
    },
}

token_enum! {
    /// How `resinfo` returns sizes.
    InfoReturn, "resinfo return type" {
        Float = 0 "",
        ReciprocalFloat = 1 "_rcpFloat",
        Uint = 2 "_uint",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResourceShape {
    pub dimension: Dimension,
    /// Bytes. Zero unless a structured buffer.
    pub stride: u32,
}

const CUSTOM_DATA: u32 = 53;
const IMMEDIATE_CONSTANT_BUFFER: u32 = 3;
const MAX_LENGTH: u32 = 127;

impl Operation {
    /// An operation with no modifiers.
    pub fn new(opcode: Opcode, operands: Vec<Operand>) -> Self {
        Self {
            opcode,
            control: match opcode {
                Opcode::Resinfo => Control::ResourceInfo(InfoReturn::Float),
                Opcode::SampleInfo => Control::SampleInfo { uint: false },
                Opcode::Sync => Control::Sync {
                    threads: false,
                    shared_memory: false,
                    uav_group: false,
                    uav_global: false,
                },
                _ if opcode.is_conditional() => Control::Test(Test::NonZero),
                _ => Control::None,
            },
            saturate: false,
            precise: ComponentMask::NONE,
            offsets: None,
            shape: None,
            return_type: None,
            operands,
        }
    }

    fn decode(
        opcode: Opcode,
        control: &mut Unpack,
        extended: bool,
        tokens: &mut Tokens,
    ) -> Result<Self> {
        let mut operation = Self::new(opcode, Vec::new());
        operation.control = match opcode {
            Opcode::Resinfo => Control::ResourceInfo(InfoReturn::from_token(control.take(11, 2))?),
            Opcode::SampleInfo => Control::SampleInfo {
                uint: control.flag(11),
            },
            Opcode::Sync => Control::Sync {
                threads: control.flag(11),
                shared_memory: control.flag(12),
                uav_group: control.flag(13),
                uav_global: control.flag(14),
            },
            _ if opcode.is_conditional() => Control::Test(Test::from_token(control.take(18, 1))?),
            _ => Control::None,
        };
        if opcode != Opcode::Sync {
            operation.saturate = control.flag(13);
            operation.precise = ComponentMask::from_bits(control.take(19, 4));
        }
        let (mut more, mut last) = (extended, 0);
        while more {
            let mut token = Unpack(tokens.next()?);
            let kind = token.take(0, 6);
            // The encoder writes these in order, once each.
            if kind <= last {
                return Err(Error::Unsupported("order of extended opcodes".into()));
            }
            last = kind;
            match kind {
                1 => {
                    let mut offsets = [0; 3];
                    for (shift, offset) in (9..).step_by(4).zip(&mut offsets) {
                        // Moves the 4-bit sign to the top and back.
                        *offset = (token.take(shift, 4) << 4) as u8 as i8 >> 4;
                    }
                    operation.offsets = Some(offsets);
                }
                2 => {
                    operation.shape = Some(ResourceShape {
                        dimension: Dimension::from_token(token.take(6, 5))?,
                        stride: token.take(11, 12),
                    });
                }
                3 => operation.return_type = Some(unpack_return_type(&mut token, 6)?),
                _ => return Err(Error::Unsupported(format!("extended opcode {kind}"))),
            }
            more = token.flag(31);
            token.finish("extended opcode")?;
        }
        for _ in 0..opcode.destinations() + opcode.sources() {
            operation.operands.push(Operand::decode(tokens)?);
        }
        Ok(operation)
    }

    fn encode(&self, out: &mut Vec<u32>) -> Result<Pack> {
        let opcode = self.opcode;
        if self.operands.len() != opcode.destinations() + opcode.sources() {
            return Err(invalid(format!("wrong operand count for {opcode}")));
        }
        let mut head = Pack(opcode as u32);
        match (self.control, opcode) {
            (Control::Test(test), _) if opcode.is_conditional() => {
                head.put(18, 1, test as u32)?;
            }
            (Control::ResourceInfo(info), Opcode::Resinfo) => head.put(11, 2, info as u32)?,
            (Control::SampleInfo { uint }, Opcode::SampleInfo) => head.put(11, 1, uint.into())?,
            (
                Control::Sync {
                    threads,
                    shared_memory,
                    uav_group,
                    uav_global,
                },
                Opcode::Sync,
            ) => {
                for (shift, flag) in (11..).zip([threads, shared_memory, uav_group, uav_global]) {
                    head.put(shift, 1, flag.into())?;
                }
            }
            (Control::None, _) if Self::new(opcode, Vec::new()).control == Control::None => {}
            _ => return Err(invalid(format!("wrong control for {opcode}"))),
        }
        if opcode != Opcode::Sync {
            head.put(13, 1, self.saturate.into())?;
            head.put(19, 4, self.precise.bits())?;
        } else if self.saturate || self.precise != ComponentMask::NONE {
            return Err(invalid("sync has no result to modify"));
        }

        let mut extended = Vec::new();
        if let Some(offsets) = self.offsets {
            let mut token = Pack(1);
            for (shift, offset) in (9..).step_by(4).zip(offsets) {
                if !(-8..=7).contains(&offset) {
                    return Err(invalid(format!("texel offset {offset}")));
                }
                token.put(shift, 4, (offset as u8 & 0xf).into())?;
            }
            extended.push(token);
        }
        if let Some(shape) = self.shape {
            let mut token = Pack(2);
            token.put(6, 5, shape.dimension as u32)?;
            token.put(11, 12, shape.stride)?;
            extended.push(token);
        }
        if let Some(types) = &self.return_type {
            extended.push(Pack(3 | return_token(types) << 6));
        }
        // Every token says whether another extended token follows it.
        let count = extended.len();
        head.put(31, 1, (count > 0).into())?;
        for (index, mut token) in extended.into_iter().enumerate() {
            token.put(31, 1, (index + 1 < count).into())?;
            out.push(token.0);
        }
        for operand in &self.operands {
            operand.encode(out)?;
        }
        Ok(head)
    }
}

impl Instruction {
    fn decode(tokens: &mut Tokens) -> Result<Self> {
        let mut head = Unpack(tokens.next()?);
        let opcode = head.take(0, 11);
        if opcode == CUSTOM_DATA {
            let length = tokens.next()?;
            let length = length
                .checked_sub(2)
                .ok_or_else(|| Error::Malformed(format!("custom data length {length}")))?;
            let data = tokens.split(length as usize)?.rest();
            return Self::custom_data(head.take(11, 21), data);
        }
        let length = head.take(24, 7);
        let extended = head.flag(31);
        let length = length
            .checked_sub(1)
            .ok_or_else(|| Error::Unsupported(format!("opcode {opcode} without a length")))?;
        let mut body = tokens.split(length as usize)?;
        let (name, instruction) = if let Some(opcode) = Opcode::from_token(opcode) {
            let operation = Operation::decode(opcode, &mut head, extended, &mut body)?;
            (opcode.name().to_owned(), Self::Operation(operation))
        } else if let Some(declaration) = Declaration::decode(opcode, &mut head, &mut body)? {
            if extended {
                return Err(Error::Unsupported("extended declaration".into()));
            }
            let name = format!("declaration {opcode}");
            (name, Self::Declaration(declaration))
        } else {
            return Err(Error::Unsupported(format!("shader opcode {opcode}")));
        };
        head.finish(&name)?;
        if !body.is_empty() {
            return Err(Error::Malformed(format!("{name} is too long")));
        }
        Ok(instruction)
    }

    fn custom_data(class: u32, data: &[u32]) -> Result<Self> {
        if class != IMMEDIATE_CONSTANT_BUFFER {
            return Ok(Self::CustomData {
                class: CustomDataClass::from_token(class)?,
                data: data.to_vec(),
            });
        }
        let (rows, rest) = data.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(Error::Malformed("partial immediate constant row".into()));
        }
        Ok(Self::ImmediateConstantBuffer(rows.to_vec()))
    }

    fn encode(&self, out: &mut Vec<u32>) -> Result<()> {
        let start = out.len();
        let (class, data) = match self {
            Self::ImmediateConstantBuffer(rows) => (IMMEDIATE_CONSTANT_BUFFER, rows.as_flattened()),
            Self::CustomData { class, data } => (*class as u32, data.as_slice()),
            Self::Declaration(_) | Self::Operation(_) => {
                out.push(0);
                let mut head = match self {
                    Self::Declaration(declaration) => declaration.encode(out)?,
                    Self::Operation(operation) => operation.encode(out)?,
                    _ => return Err(invalid("custom data")),
                };
                let length = length(out.len() - start)?;
                if length > MAX_LENGTH {
                    return Err(invalid("instruction is too long"));
                }
                head.put(24, 7, length)?;
                if let Some(slot) = out.get_mut(start) {
                    *slot = head.0;
                }
                return Ok(());
            }
        };
        out.push(CUSTOM_DATA | class << 11);
        out.push(length(data.len() + 2)?);
        out.extend(data);
        Ok(())
    }
}

impl Program {
    /// Decodes the data of a `SHDR` or `SHEX` chunk.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let (words, rest) = data.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(Error::Malformed("partial shader token".into()));
        }
        let words: Vec<u32> = words.iter().map(|word| u32::from_le_bytes(*word)).collect();
        let mut tokens = Tokens::new(&words);
        let [version, length] = tokens.array()?;
        if length as usize != words.len() {
            return Err(Error::Malformed(format!(
                "shader length is {length}, but {} tokens are present",
                words.len()
            )));
        }
        let mut version = Unpack(version);
        let (minor, major) = (version.take(0, 4), version.take(4, 4));
        let stage = Stage::from_token(version.take(16, 16))?;
        version.finish("shader version")?;
        check_version(major, minor)?;
        let mut instructions = Vec::new();
        while !tokens.is_empty() {
            instructions.push(Instruction::decode(&mut tokens)?);
        }
        Ok(Self {
            stage,
            major: major as u8,
            minor: minor as u8,
            instructions,
        })
    }

    /// Writes the data of a `SHDR` or `SHEX` chunk.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let (major, minor) = (self.major.into(), self.minor.into());
        check_version(major, minor)?;
        let mut out = vec![(self.stage as u32) << 16 | major << 4 | minor, 0];
        for instruction in &self.instructions {
            instruction.encode(&mut out)?;
        }
        let length = length(out.len())?;
        if let Some(slot) = out.get_mut(1) {
            *slot = length;
        }
        Ok(out.iter().flat_map(|word| word.to_le_bytes()).collect())
    }
}

/// Shader Model 5.1 is D3D12 only and lays out resource operands differently.
fn check_version(major: u32, minor: u32) -> Result<()> {
    match (major, minor) {
        (4, 0 | 1) | (5, 0) => Ok(()),
        _ => Err(Error::Unsupported(format!("shader model {major}.{minor}"))),
    }
}

fn length(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| invalid("too many tokens"))
}
