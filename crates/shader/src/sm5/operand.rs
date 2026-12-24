use bundle_fairy_core::{Error, Result};

use super::tokens::Tokens;
use crate::token::{Pack, Unpack, invalid, token_enum};

token_enum! {
    RegisterFile, "operand type" {
        Temp = 0 "r",
        Input = 1 "v",
        Output = 2 "o",
        IndexableTemp = 3 "x",
        Sampler = 6 "s",
        Resource = 7 "t",
        ConstantBuffer = 8 "cb",
        ImmediateConstantBuffer = 9 "icb",
        Label = 10 "l",
        InputPrimitiveId = 11 "vPrim",
        OutputDepth = 12 "oDepth",
        Null = 13 "null",
        Rasterizer = 14 "rasterizer",
        OutputCoverageMask = 15 "oMask",
        Stream = 16 "m",
        OutputControlPointId = 22 "vOutputControlPointID",
        ForkInstanceId = 23 "vForkInstanceID",
        JoinInstanceId = 24 "vJoinInstanceID",
        InputControlPoint = 25 "vicp",
        OutputControlPoint = 26 "vocp",
        InputPatchConstant = 27 "vpc",
        InputDomainPoint = 28 "vDomain",
        UnorderedAccessView = 30 "u",
        ThreadGroupSharedMemory = 31 "g",
        ThreadId = 32 "vThreadID",
        ThreadGroupId = 33 "vThreadGroupID",
        ThreadIdInGroup = 34 "vThreadIDInGroup",
        InputCoverageMask = 35 "vCoverage",
        ThreadIdInGroupFlattened = 36 "vThreadIDInGroupFlattened",
        GsInstanceId = 37 "vGSInstanceID",
        OutputDepthGreaterEqual = 38 "oDepthGE",
        OutputDepthLessEqual = 39 "oDepthLE",
        CycleCounter = 40 "vCycleCounter",
        OutputStencilRef = 41 "oStencilRef",
        InnerCoverage = 42 "vInnerCoverage",
    }
}

token_enum! {
    MinPrecision, "minimum precision" {
        Default = 0 "default",
        Float16 = 1 "min16f",
        Float2_8 = 2 "min2_8f",
        Int16 = 4 "min16i",
        Uint16 = 5 "min16u",
    }
}

token_enum! {
    Component, "component" {
        X = 0 "x",
        Y = 1 "y",
        Z = 2 "z",
        W = 3 "w",
    }
}

impl Component {
    pub const ALL: [Self; 4] = [Self::X, Self::Y, Self::Z, Self::W];
}

/// Any combination of the four components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ComponentMask(u8);

impl ComponentMask {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(0xf);

    /// Bit 0 is X. Bits above the fourth are ignored.
    pub const fn from_bits(bits: u32) -> Self {
        Self((bits & 0xf) as u8)
    }

    pub const fn bits(self) -> u32 {
        self.0 as u32
    }

    pub fn contains(self, component: Component) -> bool {
        self.bits() & 1 << component as u32 != 0
    }

    pub fn components(self) -> impl Iterator<Item = Component> {
        let contained = move |component: &Component| self.contains(*component);
        Component::ALL.into_iter().filter(contained)
    }
}

/// How many components an operand has, and which of them are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Components {
    /// No data, as for samplers.
    None,
    Scalar,
    /// Destinations and declarations.
    Mask(ComponentMask),
    Swizzle([Component; 4]),
    Select(Component),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    pub kind: OperandKind,
    pub components: Components,
    /// Applied after `absolute`.
    pub negate: bool,
    pub absolute: bool,
    pub precision: MinPrecision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperandKind {
    /// At most three indices. The first is usually the register number.
    Register {
        file: RegisterFile,
        indices: Vec<Index>,
    },
    /// Raw bits. Bytecode does not say if they are floats or integers.
    Immediate(u32),
    Immediate4([u32; 4]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Index {
    Immediate(u32),
    /// The value of the operand plus a constant. `offset` is `None` if the
    /// encoding has no constant, which is distinct from a constant of zero.
    Relative {
        base: Box<Operand>,
        offset: Option<u32>,
    },
}

const IMMEDIATE32: u32 = 4;
/// Indices nest, as in `cb0[x0[r1.x].y]`. Compilers use one or two levels.
const MAX_DEPTH: usize = 8;

impl Operand {
    pub(super) fn decode(tokens: &mut Tokens) -> Result<Self> {
        Self::decode_at(tokens, 0)
    }

    fn decode_at(tokens: &mut Tokens, depth: usize) -> Result<Self> {
        if depth > MAX_DEPTH {
            return Err(Error::Unsupported("deeply nested operand index".into()));
        }
        let mut token = Unpack(tokens.next()?);
        let components = match token.take(0, 2) {
            0 => Components::None,
            1 => Components::Scalar,
            2 => match token.take(2, 2) {
                0 => Components::Mask(ComponentMask::from_bits(token.take(4, 4))),
                1 => {
                    let mut swizzle = Component::ALL;
                    for (shift, component) in (4..).step_by(2).zip(&mut swizzle) {
                        *component = Component::from_token(token.take(shift, 2))?;
                    }
                    Components::Swizzle(swizzle)
                }
                2 => Components::Select(Component::from_token(token.take(4, 2))?),
                mode => return Err(unsupported("component selection", mode)),
            },
            count => return Err(unsupported("component count", count)),
        };
        let kind = token.take(12, 8);
        let dimension = token.take(20, 2);
        let mut forms = [0; 3];
        for (shift, form) in (22..).step_by(3).zip(&mut forms).take(dimension as usize) {
            *form = token.take(shift, 3);
        }
        let extended = token.flag(31);
        token.finish("operand")?;

        let mut operand = Self {
            kind: OperandKind::Immediate(0),
            components,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        };
        if extended {
            let mut token = Unpack(tokens.next()?);
            if token.0 == 1 {
                // Legal, but it would be lost because it changes nothing.
                return Err(Error::Unsupported("empty operand modifier".into()));
            }
            let form = token.take(0, 6);
            if form != 1 {
                return Err(unsupported("extended operand", form));
            }
            operand.negate = token.flag(6);
            operand.absolute = token.flag(7);
            operand.precision = MinPrecision::from_token(token.take(14, 3))?;
            token.finish("extended operand")?;
        }
        operand.kind = if kind == IMMEDIATE32 {
            if dimension != 0 {
                return Err(Error::Unsupported("indexed immediate operand".into()));
            }
            match components {
                Components::None => {
                    return Err(Error::Unsupported("immediate without components".into()));
                }
                Components::Scalar => OperandKind::Immediate(tokens.next()?),
                _ => OperandKind::Immediate4(tokens.array()?),
            }
        } else {
            OperandKind::Register {
                file: RegisterFile::from_token(kind)?,
                indices: forms
                    .iter()
                    .take(dimension as usize)
                    .map(|form| Index::decode(tokens, *form, depth))
                    .collect::<Result<_>>()?,
            }
        };
        Ok(operand)
    }

    pub(super) fn encode(&self, out: &mut Vec<u32>) -> Result<()> {
        let mut token = Pack(0);
        match self.components {
            Components::None => {}
            Components::Scalar => token.put(0, 2, 1)?,
            Components::Mask(mask) => {
                token.put(0, 4, 2)?;
                token.put(4, 4, mask.bits())?;
            }
            Components::Swizzle(swizzle) => {
                token.put(0, 4, 2 | 1 << 2)?;
                for (shift, component) in (4..).step_by(2).zip(swizzle) {
                    token.put(shift, 2, component as u32)?;
                }
            }
            Components::Select(component) => {
                token.put(0, 4, 2 | 2 << 2)?;
                token.put(4, 2, component as u32)?;
            }
        }
        match &self.kind {
            OperandKind::Register { file, indices } => {
                token.put(12, 8, *file as u32)?;
                if indices.len() > 3 {
                    return Err(invalid("operand with more than three indices"));
                }
                token.put(20, 2, indices.len() as u32)?;
                for (shift, index) in (22..).step_by(3).zip(indices) {
                    token.put(shift, 3, index.form())?;
                }
            }
            OperandKind::Immediate(_) | OperandKind::Immediate4(_) => {
                token.put(12, 8, IMMEDIATE32)?;
            }
        }
        let mut extension = Pack(0);
        extension.put(6, 1, self.negate.into())?;
        extension.put(7, 1, self.absolute.into())?;
        extension.put(14, 3, self.precision as u32)?;
        if extension.0 != 0 {
            extension.put(0, 6, 1)?;
            token.put(31, 1, 1)?;
            out.extend([token.0, extension.0]);
        } else {
            out.push(token.0);
        }
        match (&self.kind, self.components) {
            (OperandKind::Register { indices, .. }, _) => {
                for index in indices {
                    index.encode(out)?;
                }
            }
            (OperandKind::Immediate(value), Components::Scalar) => out.push(*value),
            (OperandKind::Immediate4(values), components)
                if !matches!(components, Components::None | Components::Scalar) =>
            {
                out.extend(values);
            }
            _ => return Err(invalid("immediate with the wrong component count")),
        }
        Ok(())
    }

    /// The register file and, if it is a constant, the first index.
    pub fn register(&self) -> Option<(RegisterFile, Option<u32>)> {
        let OperandKind::Register { file, indices } = &self.kind else {
            return None;
        };
        let number = match indices.first() {
            Some(Index::Immediate(number)) => Some(*number),
            _ => None,
        };
        Some((*file, number))
    }
}

impl Index {
    fn decode(tokens: &mut Tokens, form: u32, depth: usize) -> Result<Self> {
        let offset = match form {
            0 => return Ok(Self::Immediate(tokens.next()?)),
            2 => None,
            3 => Some(tokens.next()?),
            _ => return Err(unsupported("operand index form", form)),
        };
        let base = Box::new(Operand::decode_at(tokens, depth + 1)?);
        Ok(Self::Relative { base, offset })
    }

    fn form(&self) -> u32 {
        match self {
            Self::Immediate(_) => 0,
            Self::Relative { offset: None, .. } => 2,
            Self::Relative { .. } => 3,
        }
    }

    fn encode(&self, out: &mut Vec<u32>) -> Result<()> {
        match self {
            Self::Immediate(value) => out.push(*value),
            Self::Relative { base, offset } => {
                out.extend(offset);
                base.encode(out)?;
            }
        }
        Ok(())
    }
}

fn unsupported(what: &str, value: u32) -> Error {
    Error::Unsupported(format!("{what} {value}"))
}
