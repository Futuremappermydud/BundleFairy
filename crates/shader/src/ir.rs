//! A typed form of shader programs, between bytecode and GLSL ES.
//!
//! Statements are a flat list with explicit block ends, like the bytecode they
//! come from. Expressions are trees with a type at every node. The IR covers
//! only what the corpus uses.

mod depth;
mod eye;
mod flow;
mod lower;
mod multiview;
mod opengl;
#[cfg(test)]
mod tests;

pub use depth::adapt_camera_depth;
pub use eye::{eye_outputs, reads_eye};
pub use lower::{
    BufferLayout, MemberLayout, Pipeline, StageInput, check_geometry_link, lower, lower_pipeline,
    lower_tessellation, multiview_hull,
};
pub use multiview::{CameraNames, direct3d_clip_space, from_single_pass, multiview};
pub use opengl::{inline_eye_numbers, opengl_clip_space};

use crate::sm5::Stage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scalar {
    Float,
    Int,
    Uint,
}

/// A scalar, or a vector of up to four.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Type {
    pub scalar: Scalar,
    pub width: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    pub ty: Type,
    pub kind: ExprKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    /// Raw bits, one item for each component.
    Literal(Vec<u32>),
    Read(Place),
    /// Picks components, or repeats a scalar.
    Swizzle(Box<Expr>, Vec<u8>),
    /// Joins parts whose widths add up.
    Vector(Vec<Expr>),
    /// The same bits as another type.
    Bits(Box<Expr>),
    /// The same number as another type.
    Convert(Box<Expr>),
    Unary(Unary, Box<Expr>),
    Binary(Binary, Box<Expr>, Box<Expr>),
    Call(Function, Vec<Expr>),
    /// -1 if a scalar comparison holds, otherwise 0.
    Compare(Comparison, Box<Expr>, Box<Expr>),
    /// The second item if the first, a scalar, is not zero.
    Select(Box<Expr>, Box<Expr>, Box<Expr>),
    Sample(Box<Sample>),
    /// Texture size at a mip level, and the number of levels.
    TextureSize {
        texture: usize,
        level: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unary {
    Negate,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    And,
    Or,
    Xor,
    ShiftLeft,
    ShiftRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    GreaterEqual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Function {
    Abs,
    Ceil,
    Cos,
    DerivativeX,
    DerivativeY,
    Dot,
    Exp2,
    Floor,
    Fract,
    InverseSqrt,
    Log2,
    Max,
    Min,
    RoundEven,
    Sin,
    Sqrt,
    Truncate,
    /// Turns a row of an OpenGL projection into what Unity gives Direct3D.
    ToDirect3d,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub texture: usize,
    pub coordinates: Expr,
    pub mode: SampleMode,
    pub offset: Option<[i8; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampleMode {
    Implicit,
    Bias(Expr),
    Level(Expr),
    Gradient(Expr, Expr),
    /// Compares with the reference value at mip 0. The result is a scalar.
    CompareLevelZero(Expr),
    Compare(Expr),
    /// One texel, by integer position and mip level.
    Fetch(Expr),
}

/// Somewhere a value can be read from, and in some cases written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Each register has float and integer storage. Which one holds a
    /// component is worked out by def-use analysis.
    Temp {
        register: u32,
        int: bool,
    },
    /// Holds a value within one instruction.
    Scratch(u32),
    /// A row of an indexable temporary, always kept as integers.
    Indexable {
        register: u32,
        row: Box<Expr>,
    },
    /// A row of the immediate constant buffer, as unsigned integers.
    Immediates(Box<Expr>),
    Input(usize),
    Output(usize),
    Position,
    FragCoord,
    /// Window coordinates as measured by OpenGL.
    GlFragCoord,
    FragDepth,
    /// -1 or 0.
    FrontFacing,
    VertexId,
    InstanceId,
    /// The eye being drawn, as an integer.
    Eye,
    /// A uniform. `row` picks from arrays and matrices.
    Uniform {
        uniform: usize,
        row: Option<Box<Expr>>,
    },
    /// A 16-byte row of a uniform block.
    Block {
        block: usize,
        row: Box<Expr>,
    },
    /// A row of a matrix for one eye. The first of two is at `first`.
    StereoMatrix {
        name: &'static str,
        row: Box<Expr>,
    },
    /// The camera position for the eye being drawn.
    StereoPosition,
    /// The camera position at an explicitly sourced eye index.
    StereoPositionAt(Box<Expr>),
    /// A 32-bit word of a structured buffer.
    Word {
        buffer: usize,
        index: Box<Expr>,
    },
    /// What the stage before gave one vertex of the primitive or patch.
    VertexInput {
        vertex: Box<Expr>,
        input: usize,
    },
    /// The number of the primitive that a geometry program was given.
    PrimitiveId,
    /// The authored geometry invocation, independent of the stereo eye.
    GsInstanceId,
    /// Where a domain program is in the triangle, as three weights.
    DomainPoint,
    /// A row of what a hull program works out for a whole patch.
    Patch(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    /// Declares a [`Place::Scratch`].
    Let(u32, Expr),
    /// Writes some components, in ascending order.
    Assign {
        place: Place,
        components: Vec<u8>,
        value: Expr,
    },
    /// Runs the block if a scalar integer is not zero.
    If(Expr),
    Else,
    EndIf,
    Loop,
    EndLoop,
    Switch(Expr),
    Case(i32),
    Default,
    EndSwitch,
    Break,
    Continue,
    Discard,
    Return,
    /// Adds a vertex with the outputs as they are now.
    Emit,
    /// Ends a strip, so that the next vertex starts another.
    EndPrimitive,
}

/// A value passed between stages, a vertex attribute or a render target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Varying {
    /// The semantic, such as `TEXCOORD`, in upper case.
    pub name: String,
    pub index: u32,
    pub ty: Type,
    pub flat: bool,
    pub centroid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uniform {
    pub name: String,
    pub scalar: Scalar,
    /// Components of a vector, or 4 for a matrix.
    pub columns: u8,
    pub is_matrix: bool,
    /// Zero if not an array.
    pub array_size: u32,
}

/// A constant buffer that stays a buffer, because it holds an array of
/// structures with one element for each instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub name: String,
    /// 16-byte rows in each element.
    pub rows: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureShape {
    D2,
    D2Array,
    D3,
    Cube,
    CubeArray,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub name: String,
    pub shape: TextureShape,
    /// Sampled with a depth comparison.
    pub shadow: bool,
}

/// The vertices that a geometry program gets at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Primitive {
    Point,
    Line,
    Triangle,
    LineAdjacency,
    TriangleAdjacency,
}

/// What the vertices that a geometry program emits are joined into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Topology {
    Points,
    LineStrip,
    TriangleStrip,
}

/// How the edges of a patch are divided when a factor is not a whole number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Spacing {
    /// Rounded up.
    Equal,
    FractionalOdd,
    FractionalEven,
}

/// What stages other than the vertex and pixel ones declare about primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Layout {
    #[default]
    Plain,
    Geometry {
        input: Primitive,
        output: Topology,
        max_vertices: u32,
        /// Invocations per primitive before any stereo expansion.
        invocations: u32,
    },
    /// Passes a triangle on as it is, and works out how finely to divide it.
    /// The factors for its three edges and its inside are each at a row and
    /// component of [`Place::Patch`].
    Hull {
        factors: [(u32, u8); 4],
    },
    Domain {
        spacing: Spacing,
    },
}

/// One stage. Indices in places and samples point into these lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub stage: Stage,
    pub layout: Layout,
    pub inputs: Vec<Varying>,
    pub outputs: Vec<Varying>,
    pub uniforms: Vec<Uniform>,
    pub blocks: Vec<Block>,
    pub textures: Vec<Texture>,
    /// Names of structured buffers, by register.
    pub buffers: Vec<(u32, String)>,
    pub immediates: Vec<[u32; 4]>,
    /// Register and number of rows.
    pub indexable: Vec<(u32, u32)>,
    pub body: Vec<Statement>,
    /// The program uses the height or depth of clip space for more than its
    /// position, so it matters that Direct3D and OpenGL differ.
    pub uses_clip_space: bool,
    /// The position is for Direct3D's clip space and has to be converted.
    pub is_direct3d_position: bool,
    /// Match desktop phase reduction for sensitive procedural noise on GLES.
    pub preserve_sine_hashes: bool,
}

impl Module {
    /// A program that does nothing.
    pub fn new(stage: Stage) -> Self {
        Self {
            stage,
            layout: Layout::Plain,
            inputs: Vec::new(),
            outputs: Vec::new(),
            uniforms: Vec::new(),
            blocks: Vec::new(),
            textures: Vec::new(),
            buffers: Vec::new(),
            immediates: Vec::new(),
            indexable: Vec::new(),
            body: Vec::new(),
            uses_clip_space: false,
            is_direct3d_position: false,
            preserve_sine_hashes: false,
        }
    }
}

impl Primitive {
    pub const fn vertices(self) -> u32 {
        match self {
            Self::Point => 1,
            Self::Line => 2,
            Self::Triangle => 3,
            Self::LineAdjacency => 4,
            Self::TriangleAdjacency => 6,
        }
    }
}

impl Type {
    pub const fn new(scalar: Scalar, width: u8) -> Self {
        Self { scalar, width }
    }
}

impl Expr {
    pub fn new(scalar: Scalar, width: usize, kind: ExprKind) -> Self {
        let ty = Type::new(scalar, width as u8);
        Self { ty, kind }
    }

    pub fn int(value: i32) -> Self {
        Self::new(Scalar::Int, 1, ExprKind::Literal(vec![value as u32]))
    }

    pub fn float(value: f32) -> Self {
        Self::new(Scalar::Float, 1, ExprKind::Literal(vec![value.to_bits()]))
    }

    pub fn width(&self) -> usize {
        self.ty.width.into()
    }

    /// The same bits as `scalar`.
    pub fn bits(self, scalar: Scalar) -> Self {
        if self.ty.scalar == scalar {
            return self;
        }
        let width = self.width();
        match self.kind {
            ExprKind::Literal(bits) => Self::new(scalar, width, ExprKind::Literal(bits)),
            ExprKind::Bits(inner) => inner.bits(scalar),
            _ => Self::new(scalar, width, ExprKind::Bits(Box::new(self))),
        }
    }

    /// The same number as `scalar`.
    pub fn convert(self, scalar: Scalar) -> Self {
        let width = self.width();
        Self::new(scalar, width, ExprKind::Convert(Box::new(self)))
    }

    pub fn swizzle(self, components: &[u8]) -> Self {
        if components.len() == self.width() && components.iter().copied().eq(0..self.ty.width) {
            return self;
        }
        let scalar = self.ty.scalar;
        if let ExprKind::Literal(bits) = &self.kind {
            let picked = components
                .iter()
                .map(|component| bits.get(usize::from(*component)));
            let picked = picked.map(|bits| bits.copied().unwrap_or_default());
            return Self::new(
                scalar,
                components.len(),
                ExprKind::Literal(picked.collect()),
            );
        }
        Self::new(
            scalar,
            components.len(),
            ExprKind::Swizzle(Box::new(self), components.to_vec()),
        )
    }

    /// Repeats a scalar.
    pub fn splat(self, width: usize) -> Self {
        self.swizzle(&vec![0; width])
    }

    /// Joins parts of the same scalar type.
    pub fn vector(mut parts: Vec<Self>) -> Self {
        if parts.len() == 1
            && let Some(only) = parts.pop()
        {
            return only;
        }
        let scalar = parts.first().map_or(Scalar::Float, |part| part.ty.scalar);
        let width = parts.iter().map(Self::width).sum();
        Self::new(scalar, width, ExprKind::Vector(parts))
    }

    pub fn call(function: Function, arguments: Vec<Self>) -> Self {
        let ty = arguments
            .first()
            .map_or(Type::new(Scalar::Float, 1), |argument| argument.ty);
        let width = if function == Function::Dot {
            1
        } else {
            ty.width
        };
        Self {
            ty: Type::new(ty.scalar, width),
            kind: ExprKind::Call(function, arguments),
        }
    }

    pub fn binary(operator: Binary, left: Self, right: Self) -> Self {
        let ty = left.ty;
        let kind = ExprKind::Binary(operator, Box::new(left), Box::new(right));
        Self { ty, kind }
    }

    pub fn negate(self) -> Self {
        let ty = self.ty;
        let kind = ExprKind::Unary(Unary::Negate, Box::new(self));
        Self { ty, kind }
    }

    pub fn read(place: Place, ty: Type) -> Self {
        let kind = ExprKind::Read(place);
        Self { ty, kind }
    }

    /// Calls `visit` on every expression in the tree, innermost first.
    pub fn walk_mut(&mut self, visit: &mut impl FnMut(&mut Expr)) {
        match &mut self.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Read(place) => place.walk_mut(visit),
            ExprKind::Swizzle(inner, _)
            | ExprKind::Bits(inner)
            | ExprKind::Convert(inner)
            | ExprKind::Unary(_, inner)
            | ExprKind::TextureSize { level: inner, .. } => inner.walk_mut(visit),
            ExprKind::Vector(parts) | ExprKind::Call(_, parts) => {
                parts.iter_mut().for_each(|part| part.walk_mut(visit));
            }
            ExprKind::Binary(_, a, b) | ExprKind::Compare(_, a, b) => {
                a.walk_mut(visit);
                b.walk_mut(visit);
            }
            ExprKind::Select(a, b, c) => {
                a.walk_mut(visit);
                b.walk_mut(visit);
                c.walk_mut(visit);
            }
            ExprKind::Sample(sample) => {
                sample.coordinates.walk_mut(visit);
                match &mut sample.mode {
                    SampleMode::Implicit => {}
                    SampleMode::Bias(a)
                    | SampleMode::Level(a)
                    | SampleMode::CompareLevelZero(a)
                    | SampleMode::Compare(a)
                    | SampleMode::Fetch(a) => a.walk_mut(visit),
                    SampleMode::Gradient(a, b) => {
                        a.walk_mut(visit);
                        b.walk_mut(visit);
                    }
                }
            }
        }
        visit(self);
    }
}

impl Place {
    fn walk_mut(&mut self, visit: &mut impl FnMut(&mut Expr)) {
        match self {
            Self::Indexable { row, .. }
            | Self::Immediates(row)
            | Self::Block { row, .. }
            | Self::StereoMatrix { row, .. }
            | Self::StereoPositionAt(row)
            | Self::Word { index: row, .. }
            | Self::VertexInput { vertex: row, .. }
            | Self::Patch(row)
            | Self::Uniform { row: Some(row), .. } => row.walk_mut(visit),
            _ => {}
        }
    }
}

impl Statement {
    /// Calls `visit` on every expression in the statement, innermost first.
    pub fn walk_mut(&mut self, visit: &mut impl FnMut(&mut Expr)) {
        match self {
            Self::Assign { place, value, .. } => {
                place.walk_mut(visit);
                value.walk_mut(visit);
            }
            Self::Let(_, value) | Self::If(value) | Self::Switch(value) => value.walk_mut(visit),
            _ => {}
        }
    }
}
