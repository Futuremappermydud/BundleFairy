use bundle_fairy_core::{Error, Result};

use super::{operand::Operand, tokens::Tokens};
use crate::token::{Pack, Unpack, token_enum};

token_enum! {
    /// The shape of a resource or unordered access view.
    Dimension, "resource dimension" {
        Unknown = 0 "unknown",
        Buffer = 1 "buffer",
        Texture1d = 2 "texture1d",
        Texture2d = 3 "texture2d",
        Texture2dMs = 4 "texture2dms",
        Texture3d = 5 "texture3d",
        TextureCube = 6 "texturecube",
        Texture1dArray = 7 "texture1darray",
        Texture2dArray = 8 "texture2darray",
        Texture2dMsArray = 9 "texture2dmsarray",
        TextureCubeArray = 10 "texturecubearray",
        RawBuffer = 11 "raw_buffer",
        StructuredBuffer = 12 "structured_buffer",
    }
}

token_enum! {
    /// What one component of a resource reads as.
    ReturnType, "resource return type" {
        Unorm = 1 "unorm",
        Snorm = 2 "snorm",
        Sint = 3 "sint",
        Uint = 4 "uint",
        Float = 5 "float",
        Mixed = 6 "mixed",
        Double = 7 "double",
        Continued = 8 "continued",
        Unused = 9 "unused",
    }
}

token_enum! {
    SamplerMode, "sampler mode" {
        Default = 0 "mode_default",
        Comparison = 1 "mode_comparison",
        Mono = 2 "mode_mono",
    }
}

token_enum! {
    Interpolation, "interpolation mode" {
        Undefined = 0 "undefined",
        Constant = 1 "constant",
        Linear = 2 "linear",
        LinearCentroid = 3 "linear centroid",
        LinearNoPerspective = 4 "linear noperspective",
        LinearNoPerspectiveCentroid = 5 "linear noperspective centroid",
        LinearSample = 6 "linear sample",
        LinearNoPerspectiveSample = 7 "linear noperspective sample",
    }
}

token_enum! {
    SystemName, "system value name" {
        Undefined = 0 "undefined",
        Position = 1 "position",
        ClipDistance = 2 "clip_distance",
        CullDistance = 3 "cull_distance",
        RenderTargetArrayIndex = 4 "rendertarget_array_index",
        ViewportArrayIndex = 5 "viewport_array_index",
        VertexId = 6 "vertex_id",
        PrimitiveId = 7 "primitive_id",
        InstanceId = 8 "instance_id",
        IsFrontFace = 9 "is_front_face",
        SampleIndex = 10 "sampleIndex",
        FinalQuadUeq0EdgeTessFactor = 11 "finalQuadUeq0EdgeTessFactor",
        FinalQuadVeq0EdgeTessFactor = 12 "finalQuadVeq0EdgeTessFactor",
        FinalQuadUeq1EdgeTessFactor = 13 "finalQuadUeq1EdgeTessFactor",
        FinalQuadVeq1EdgeTessFactor = 14 "finalQuadVeq1EdgeTessFactor",
        FinalQuadUInsideTessFactor = 15 "finalQuadUInsideTessFactor",
        FinalQuadVInsideTessFactor = 16 "finalQuadVInsideTessFactor",
        FinalTriUeq0EdgeTessFactor = 17 "finalTriUeq0EdgeTessFactor",
        FinalTriVeq0EdgeTessFactor = 18 "finalTriVeq0EdgeTessFactor",
        FinalTriWeq0EdgeTessFactor = 19 "finalTriWeq0EdgeTessFactor",
        FinalTriInsideTessFactor = 20 "finalTriInsideTessFactor",
        FinalLineDetailTessFactor = 21 "finalLineDetailTessFactor",
        FinalLineDensityTessFactor = 22 "finalLineDensityTessFactor",
    }
}

token_enum! {
    OutputTopology, "geometry shader output topology" {
        PointList = 1 "pointlist",
        LineList = 2 "linelist",
        LineStrip = 3 "linestrip",
        TriangleList = 4 "trianglelist",
        TriangleStrip = 5 "trianglestrip",
        LineListAdjacency = 10 "linelist_adj",
        LineStripAdjacency = 11 "linestrip_adj",
        TriangleListAdjacency = 12 "trianglelist_adj",
        TriangleStripAdjacency = 13 "trianglestrip_adj",
    }
}

token_enum! {
    TessDomain, "tessellator domain" {
        Isoline = 1 "domain_isoline",
        Tri = 2 "domain_tri",
        Quad = 3 "domain_quad",
    }
}

token_enum! {
    TessPartitioning, "tessellator partitioning" {
        Integer = 1 "partitioning_integer",
        Pow2 = 2 "partitioning_pow2",
        FractionalOdd = 3 "partitioning_fractional_odd",
        FractionalEven = 4 "partitioning_fractional_even",
    }
}

token_enum! {
    TessOutput, "tessellator output primitive" {
        Point = 1 "output_point",
        Line = 2 "output_line",
        TriangleCw = 3 "output_triangle_cw",
        TriangleCcw = 4 "output_triangle_ccw",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputPrimitive {
    Point,
    Line,
    Triangle,
    LineAdjacency,
    TriangleAdjacency,
    /// A patch of 1 to 32 control points.
    Patch(u8),
}

impl InputPrimitive {
    fn from_token(value: u32) -> Result<Self> {
        Ok(match value {
            1 => Self::Point,
            2 => Self::Line,
            3 => Self::Triangle,
            6 => Self::LineAdjacency,
            7 => Self::TriangleAdjacency,
            8..=39 => Self::Patch((value - 7) as u8),
            _ => return Err(Error::Unsupported(format!("input primitive {value}"))),
        })
    }

    fn token(self) -> u32 {
        match self {
            Self::Point => 1,
            Self::Line => 2,
            Self::Triangle => 3,
            Self::LineAdjacency => 6,
            Self::TriangleAdjacency => 7,
            Self::Patch(points) => u32::from(points) + 7,
        }
    }
}

/// Program-wide switches, as a set of bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GlobalFlags(u8);

impl GlobalFlags {
    pub const REFACTORING_ALLOWED: Self = Self(1);
    pub const DOUBLE_PRECISION: Self = Self(1 << 1);
    pub const EARLY_DEPTH_STENCIL: Self = Self(1 << 2);
    pub const RAW_AND_STRUCTURED_BUFFERS: Self = Self(1 << 3);
    pub const SKIP_OPTIMIZATION: Self = Self(1 << 4);
    pub const MINIMUM_PRECISION: Self = Self(1 << 5);
    pub const DOUBLE_EXTENSIONS: Self = Self(1 << 6);
    pub const SHADER_EXTENSIONS: Self = Self(1 << 7);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// How an unordered access view may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct UavFlags {
    pub globally_coherent: bool,
    pub rasterizer_ordered: bool,
}

impl UavFlags {
    fn decode(control: &mut Unpack) -> Self {
        Self {
            globally_coherent: control.flag(16),
            rasterizer_ordered: control.flag(17),
        }
    }

    fn encode(self, head: &mut Pack) -> Result<()> {
        head.put(16, 1, self.globally_coherent.into())?;
        head.put(17, 1, self.rasterizer_ordered.into())
    }
}

/// A special meaning attached to an input or output register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SystemValue {
    pub system: System,
    pub name: SystemName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum System {
    /// Made by the hardware (`sgv`), such as the vertex id.
    Generated,
    /// Used by the hardware (`siv`), such as the position.
    Interpreted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Declaration {
    GlobalFlags(GlobalFlags),
    /// A typed `t#` register.
    Resource {
        dimension: Dimension,
        /// Zero unless multisampled.
        samples: u32,
        register: Operand,
        return_type: [ReturnType; 4],
    },
    ResourceRaw(Operand),
    ResourceStructured {
        register: Operand,
        stride: u32,
    },
    /// The second index of `register` is the size in 16-byte rows.
    ConstantBuffer {
        register: Operand,
        /// True if the shader computes which row to read.
        dynamic: bool,
    },
    Sampler {
        mode: SamplerMode,
        register: Operand,
    },
    IndexRange {
        register: Operand,
        count: u32,
    },
    Input {
        /// Present for pixel shaders only.
        interpolation: Option<Interpolation>,
        register: Operand,
        system: Option<SystemValue>,
    },
    Output {
        register: Operand,
        system: Option<SystemValue>,
    },
    Temps(u32),
    IndexableTemp {
        register: u32,
        count: u32,
        components: u32,
    },
    GsInputPrimitive(InputPrimitive),
    GsOutputTopology(OutputTopology),
    GsMaxOutputVertices(u32),
    GsInstances(u32),
    Stream(Operand),
    InputControlPoints(u32),
    OutputControlPoints(u32),
    TessDomain(TessDomain),
    TessPartitioning(TessPartitioning),
    TessOutput(TessOutput),
    /// The bits of a 32-bit float.
    HsMaxTessFactor(u32),
    HsForkInstances(u32),
    HsJoinInstances(u32),
    ThreadGroup([u32; 3]),
    UavTyped {
        dimension: Dimension,
        flags: UavFlags,
        register: Operand,
        return_type: [ReturnType; 4],
    },
    UavRaw {
        flags: UavFlags,
        register: Operand,
    },
    UavStructured {
        flags: UavFlags,
        /// The view must have been created with a counter.
        counter: bool,
        register: Operand,
        stride: u32,
    },
    SharedMemoryRaw {
        register: Operand,
        bytes: u32,
    },
    SharedMemoryStructured {
        register: Operand,
        stride: u32,
        count: u32,
    },
}

impl Declaration {
    /// Returns `None` if `opcode` is not a known declaration. `control` is the
    /// opcode token without its opcode and length.
    pub(super) fn decode(
        opcode: u32,
        control: &mut Unpack,
        tokens: &mut Tokens,
    ) -> Result<Option<Self>> {
        Ok(Some(match opcode {
            88 => Self::Resource {
                dimension: Dimension::from_token(control.take(11, 5))?,
                samples: control.take(16, 7),
                register: Operand::decode(tokens)?,
                return_type: return_type(tokens)?,
            },
            89 => Self::ConstantBuffer {
                dynamic: control.flag(11),
                register: Operand::decode(tokens)?,
            },
            90 => Self::Sampler {
                mode: SamplerMode::from_token(control.take(11, 4))?,
                register: Operand::decode(tokens)?,
            },
            91 => Self::IndexRange {
                register: Operand::decode(tokens)?,
                count: tokens.next()?,
            },
            92 => Self::GsOutputTopology(OutputTopology::from_token(control.take(11, 6))?),
            93 => Self::GsInputPrimitive(InputPrimitive::from_token(control.take(11, 6))?),
            94 => Self::GsMaxOutputVertices(tokens.next()?),
            95..=100 => Self::Input {
                interpolation: match opcode {
                    98..=100 => Some(Interpolation::from_token(control.take(11, 4))?),
                    _ => None,
                },
                register: Operand::decode(tokens)?,
                system: system_value((opcode - 95) % 3, tokens)?,
            },
            101..=103 => Self::Output {
                register: Operand::decode(tokens)?,
                system: system_value(opcode - 101, tokens)?,
            },
            104 => Self::Temps(tokens.next()?),
            105 => {
                let [register, count, components] = tokens.array()?;
                Self::IndexableTemp {
                    register,
                    count,
                    components,
                }
            }
            106 => Self::GlobalFlags(GlobalFlags(control.take(11, 8) as u8)),
            143 => Self::Stream(Operand::decode(tokens)?),
            147 => Self::InputControlPoints(control.take(11, 6)),
            148 => Self::OutputControlPoints(control.take(11, 6)),
            149 => Self::TessDomain(TessDomain::from_token(control.take(11, 2))?),
            150 => Self::TessPartitioning(TessPartitioning::from_token(control.take(11, 3))?),
            151 => Self::TessOutput(TessOutput::from_token(control.take(11, 3))?),
            152 => Self::HsMaxTessFactor(tokens.next()?),
            153 => Self::HsForkInstances(tokens.next()?),
            154 => Self::HsJoinInstances(tokens.next()?),
            155 => Self::ThreadGroup(tokens.array()?),
            156 => Self::UavTyped {
                dimension: Dimension::from_token(control.take(11, 5))?,
                flags: UavFlags::decode(control),
                register: Operand::decode(tokens)?,
                return_type: return_type(tokens)?,
            },
            157 => Self::UavRaw {
                flags: UavFlags::decode(control),
                register: Operand::decode(tokens)?,
            },
            158 => Self::UavStructured {
                flags: UavFlags::decode(control),
                counter: control.flag(23),
                register: Operand::decode(tokens)?,
                stride: tokens.next()?,
            },
            159 => Self::SharedMemoryRaw {
                register: Operand::decode(tokens)?,
                bytes: tokens.next()?,
            },
            160 => Self::SharedMemoryStructured {
                register: Operand::decode(tokens)?,
                stride: tokens.next()?,
                count: tokens.next()?,
            },
            161 => Self::ResourceRaw(Operand::decode(tokens)?),
            162 => Self::ResourceStructured {
                register: Operand::decode(tokens)?,
                stride: tokens.next()?,
            },
            206 => Self::GsInstances(tokens.next()?),
            _ => return Ok(None),
        }))
    }

    /// Appends everything after the opcode token, and returns that token
    /// without its length.
    pub(super) fn encode(&self, out: &mut Vec<u32>) -> Result<Pack> {
        let mut head = Pack(self.opcode());
        match self {
            Self::GlobalFlags(flags) => head.put(11, 8, flags.0.into())?,
            Self::Resource {
                dimension,
                samples,
                register,
                return_type,
            } => {
                head.put(11, 5, *dimension as u32)?;
                head.put(16, 7, *samples)?;
                register.encode(out)?;
                out.push(return_token(return_type));
            }
            Self::ResourceRaw(register) | Self::Stream(register) => register.encode(out)?,
            Self::ConstantBuffer { register, dynamic } => {
                head.put(11, 1, (*dynamic).into())?;
                register.encode(out)?;
            }
            Self::Sampler { mode, register } => {
                head.put(11, 4, *mode as u32)?;
                register.encode(out)?;
            }
            Self::IndexRange {
                register,
                count: value,
            }
            | Self::ResourceStructured {
                register,
                stride: value,
            }
            | Self::SharedMemoryRaw {
                register,
                bytes: value,
            } => {
                register.encode(out)?;
                out.push(*value);
            }
            Self::Input {
                interpolation,
                register,
                system,
            } => {
                if let Some(interpolation) = interpolation {
                    head.put(11, 4, *interpolation as u32)?;
                }
                register.encode(out)?;
                out.extend(system.map(|system| system.name as u32));
            }
            Self::Output { register, system } => {
                register.encode(out)?;
                out.extend(system.map(|system| system.name as u32));
            }
            Self::IndexableTemp {
                register,
                count,
                components,
            } => out.extend([register, count, components]),
            Self::GsInputPrimitive(primitive) => head.put(11, 6, primitive.token())?,
            Self::GsOutputTopology(topology) => head.put(11, 6, *topology as u32)?,
            Self::InputControlPoints(count) | Self::OutputControlPoints(count) => {
                head.put(11, 6, *count)?;
            }
            Self::TessDomain(domain) => head.put(11, 2, *domain as u32)?,
            Self::TessPartitioning(partitioning) => head.put(11, 3, *partitioning as u32)?,
            Self::TessOutput(primitive) => head.put(11, 3, *primitive as u32)?,
            Self::Temps(value)
            | Self::GsMaxOutputVertices(value)
            | Self::GsInstances(value)
            | Self::HsMaxTessFactor(value)
            | Self::HsForkInstances(value)
            | Self::HsJoinInstances(value) => out.push(*value),
            Self::ThreadGroup(size) => out.extend(size),
            Self::UavTyped {
                dimension,
                flags,
                register,
                return_type,
            } => {
                head.put(11, 5, *dimension as u32)?;
                flags.encode(&mut head)?;
                register.encode(out)?;
                out.push(return_token(return_type));
            }
            Self::UavRaw { flags, register } => {
                flags.encode(&mut head)?;
                register.encode(out)?;
            }
            Self::UavStructured {
                flags,
                counter,
                register,
                stride,
            } => {
                flags.encode(&mut head)?;
                head.put(23, 1, (*counter).into())?;
                register.encode(out)?;
                out.push(*stride);
            }
            Self::SharedMemoryStructured {
                register,
                stride,
                count,
            } => {
                register.encode(out)?;
                out.extend([stride, count]);
            }
        }
        Ok(head)
    }

    fn opcode(&self) -> u32 {
        match self {
            Self::Resource { .. } => 88,
            Self::ConstantBuffer { .. } => 89,
            Self::Sampler { .. } => 90,
            Self::IndexRange { .. } => 91,
            Self::GsOutputTopology(_) => 92,
            Self::GsInputPrimitive(_) => 93,
            Self::GsMaxOutputVertices(_) => 94,
            Self::Input {
                interpolation,
                system,
                ..
            } => 95 + 3 * u32::from(interpolation.is_some()) + system_offset(*system),
            Self::Output { system, .. } => 101 + system_offset(*system),
            Self::Temps(_) => 104,
            Self::IndexableTemp { .. } => 105,
            Self::GlobalFlags(_) => 106,
            Self::Stream(_) => 143,
            Self::InputControlPoints(_) => 147,
            Self::OutputControlPoints(_) => 148,
            Self::TessDomain(_) => 149,
            Self::TessPartitioning(_) => 150,
            Self::TessOutput(_) => 151,
            Self::HsMaxTessFactor(_) => 152,
            Self::HsForkInstances(_) => 153,
            Self::HsJoinInstances(_) => 154,
            Self::ThreadGroup(_) => 155,
            Self::UavTyped { .. } => 156,
            Self::UavRaw { .. } => 157,
            Self::UavStructured { .. } => 158,
            Self::SharedMemoryRaw { .. } => 159,
            Self::SharedMemoryStructured { .. } => 160,
            Self::ResourceRaw(_) => 161,
            Self::ResourceStructured { .. } => 162,
            Self::GsInstances(_) => 206,
        }
    }
}

/// Input and output opcodes come in threes: plain, generated, interpreted.
fn system_offset(system: Option<SystemValue>) -> u32 {
    match system.map(|value| value.system) {
        None => 0,
        Some(System::Generated) => 1,
        Some(System::Interpreted) => 2,
    }
}

fn system_value(offset: u32, tokens: &mut Tokens) -> Result<Option<SystemValue>> {
    let system = match offset {
        0 => return Ok(None),
        1 => System::Generated,
        _ => System::Interpreted,
    };
    let name = SystemName::from_token(tokens.next()?)?;
    Ok(Some(SystemValue { system, name }))
}

fn return_type(tokens: &mut Tokens) -> Result<[ReturnType; 4]> {
    let mut token = Unpack(tokens.next()?);
    let types = unpack_return_type(&mut token, 0)?;
    token.finish("resource return type")?;
    Ok(types)
}

pub(super) fn unpack_return_type(token: &mut Unpack, first: u32) -> Result<[ReturnType; 4]> {
    let mut types = [ReturnType::Float; 4];
    for (shift, ty) in (first..).step_by(4).zip(&mut types) {
        *ty = ReturnType::from_token(token.take(shift, 4))?;
    }
    Ok(types)
}

pub(super) fn return_token(types: &[ReturnType; 4]) -> u32 {
    types
        .iter()
        .rev()
        .fold(0, |token, ty| token << 4 | *ty as u32)
}
