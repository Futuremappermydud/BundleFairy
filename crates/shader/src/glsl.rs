//! Writes the stages of a pass as one GLSL ES program.
//!
//! The text follows what Unity 2019.3 stores for Quest: all stages in one
//! string, separated by `#ifdef`, with the same macros at the top. Unity's
//! player may edit those macros for the device it finds, so they are kept as
//! they are. Names are Unity's too, because the player binds by name.

use std::{collections::BTreeSet, fmt::Write as _};

mod array_blocks;
pub mod parse;
mod pipeline;
mod sine_hash;

pub use array_blocks::ArrayBlock;
pub use pipeline::write_pipeline;

use bundle_fairy_core::{Error, Result};

use crate::sm5::Stage;

use crate::ir::{
    Binary, Block, Comparison, Expr, ExprKind, Function, Module, Place, Sample, SampleMode, Scalar,
    Statement, Texture, TextureShape, Type, Unary, Uniform, Varying,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Write GLSL ES 3.10, which structured buffers need, instead of 3.00.
    pub es31: bool,
    /// Draw both eyes at once through `GL_OVR_multiview2`.
    pub multiview: bool,
}

/// A program and what the host has to bind to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    pub source: String,
    /// The pair needs at least GLSL ES 3.10 even if its inputs were SM4.
    pub es31: bool,
    pub fragment_uniforms: Vec<Uniform>,
    pub vertex_uniforms: Vec<Uniform>,
    /// Those of the hull, domain and geometry stages, if there are any.
    pub other_uniforms: Vec<Vec<Uniform>>,
    /// In binding order.
    pub textures: Vec<Texture>,
    /// Uniform blocks in binding order. `None` is `UnityStereoGlobals`.
    pub blocks: Vec<Option<Block>>,
    /// Array blocks occupy the next bindings after stereo and instancing.
    pub array_blocks: Vec<ArrayBlock>,
    /// Binding and name of each storage buffer.
    pub buffers: Vec<(u32, String)>,
}

const MULTIVIEW: &str = "#extension GL_OVR_multiview2 : require\n";

/// Prefixes of values that stages pass on, by the stage that writes them.
const VS: &str = "vs";
const HS: &str = "hs";
const DS: &str = "ds";
const GS: &str = "gs";
/// For values that are kept until they can be passed on.
const HELD: &str = "bf_out";

const MACROS: &str = "\
#define HLSLCC_ENABLE_UNIFORM_BUFFERS 1
#if HLSLCC_ENABLE_UNIFORM_BUFFERS
#define UNITY_UNIFORM
#else
#define UNITY_UNIFORM uniform
#endif
#define UNITY_SUPPORTS_UNIFORM_LOCATION 1
#if UNITY_SUPPORTS_UNIFORM_LOCATION
#define UNITY_LOCATION(x) layout(location = x)
#define UNITY_BINDING(x) layout(binding = x, std140)
#else
#define UNITY_LOCATION(x)
#define UNITY_BINDING(x) layout(std140)
#endif
";

/// Unity's player replaces this size with the largest the device allows.
const INSTANCING_SIZE: &str = "\
#ifndef UNITY_RUNTIME_INSTANCING_ARRAY_SIZE
	#define UNITY_RUNTIME_INSTANCING_ARRAY_SIZE 2
#endif
";

/// The matrices in `UnityStereoGlobals`, in order. Each has one for each eye.
pub const STEREO_MATRICES: [&str; 8] = [
    "unity_StereoMatrixP",
    "unity_StereoMatrixV",
    "unity_StereoMatrixInvV",
    "unity_StereoMatrixVP",
    "unity_StereoCameraProjection",
    "unity_StereoCameraInvProjection",
    "unity_StereoWorldToCamera",
    "unity_StereoCameraToWorld",
];

/// Unity draws upside down with reversed depth on Direct3D.
const TO_DIRECT3D: &str = "\
vec4 bf_toDirect3d(vec4 row)
{
    return vec4(row.x, -row.y, 0.5 * (row.w - row.z), row.w);
}
";

/// Writes the position for OpenGL's clip space.
const TO_OPENGL: &str = "    gl_Position = vec4(bf_position.x, -bf_position.y, \
    bf_position.w - 2.0 * bf_position.z, bf_position.w);\n";

/// Links two stages. Interfaces are matched by semantic, as Direct3D does.
pub fn write(vertex: &Module, fragment: &Module, options: Options) -> Result<Linked> {
    write_pair(vertex, fragment, options, false)
}

/// Like [`write`], but allow an intermediate fragment stage to exceed the
/// sampler budget while planning texture packing. All other checks still apply.
pub fn write_for_packing(vertex: &Module, fragment: &Module, options: Options) -> Result<Linked> {
    write_pair(vertex, fragment, options, true)
}

fn write_pair(
    vertex: &Module,
    fragment: &Module,
    options: Options,
    defer_fragment_limit: bool,
) -> Result<Linked> {
    if vertex.stage != Stage::Vertex || fragment.stage != Stage::Pixel {
        return Err(Error::Unsupported("stages other than two".into()));
    }
    let (outputs, inputs) = link(&vertex.outputs, &fragment.inputs)?;
    let linked_widths: Vec<u8> = inputs.iter().map(|(_, input)| input.ty.width).collect();
    let mut vertex_writer = Writer::new(vertex, options, &[]);
    let mut fragment_writer = Writer::new(fragment, options, &linked_widths);
    vertex_writer.body();
    fragment_writer.body();
    let stereo = vertex_writer.stereo || fragment_writer.stereo;
    let Resources {
        textures,
        blocks,
        array_blocks,
        buffers,
    } = resources(&[fragment, vertex], stereo, defer_fragment_limit)?;
    if !buffers.is_empty() && !options.es31 {
        return Err(Error::Unsupported(
            "structured buffer in GLSL ES 3.00".into(),
        ));
    }

    // Explicit fused arithmetic is available from ES 3.10 with gpu_shader5.
    // Both stages and the Unity program record must agree on the version.
    let mut options = options;
    options.es31 |= !vertex_writer.hash_dots.is_empty() || !fragment_writer.hash_dots.is_empty();
    let shared = Shared {
        options,
        textures: &textures,
        blocks: &blocks,
        array_blocks: &array_blocks,
        passes_eye: options.multiview && (fragment_writer.eye || fragment_writer.stereo),
        eye_location: outputs.len(),
    };
    let mut source = String::from("#ifdef VERTEX\n");
    shared.header(&mut source, &vertex_writer);
    if options.multiview {
        source.push_str("layout(num_views = 2) in;\n");
    }
    for input in &vertex.inputs {
        let (ty, name) = (type_name(input.ty), attribute(input));
        line(&mut source, format_args!("in highp {ty} {name};"));
    }
    for (location, output) in outputs.iter().enumerate() {
        shared.varying(&mut source, "out", location, output, &passed(VS, output));
    }
    shared.eye(&mut source, "out");
    vertex_writer.finish(&mut source, &shared);
    source.push_str("\n#endif\n#ifdef FRAGMENT\n");

    shared.header(&mut source, &fragment_writer);
    for (location, input) in &inputs {
        match location {
            Some(location) => {
                shared.varying(&mut source, "in", *location, input, &passed(VS, input));
            }
            None => declare_missing(&mut source, input, VS),
        }
    }
    shared.eye(&mut source, "in");
    declare_targets(&mut source, fragment);
    fragment_writer.finish(&mut source, &shared);
    source.push_str("\n#endif\n");

    Ok(Linked {
        source,
        es31: options.es31,
        fragment_uniforms: shared.loose(fragment),
        vertex_uniforms: shared.loose(vertex),
        other_uniforms: Vec::new(),
        textures,
        blocks,
        array_blocks,
        buffers,
    })
}

/// A value that a stage gets, and the location of the output it comes from.
type LinkedInput = (Option<usize>, Varying);

/// Finds the output for each input. What is returned is declared alike on both
/// sides, so an input can be wider than the stage asked for.
fn link(outputs: &[Varying], wanted: &[Varying]) -> Result<(Vec<Varying>, Vec<LinkedInput>)> {
    let mut outputs = outputs.to_vec();
    let mut inputs = Vec::new();
    for input in wanted {
        let mut candidates = outputs.iter_mut().enumerate();
        let found = candidates
            .find(|(_, output)| (&output.name, output.index) == (&input.name, input.index));
        let Some((location, output)) = found else {
            // Direct3D leaves this undefined. Zero is at least stable.
            inputs.push((None, input.clone()));
            continue;
        };
        if output.ty.scalar != input.ty.scalar || output.ty.width < input.ty.width {
            let name = &input.name;
            return Err(Error::Unsupported(format!("stages disagree about {name}")));
        }
        output.flat |= input.flat;
        output.centroid |= input.centroid;
        inputs.push((Some(location), output.clone()));
    }
    for output in &mut outputs {
        output.flat |= output.ty.scalar != Scalar::Float;
    }
    for (_, input) in &mut inputs {
        input.flat |= input.ty.scalar != Scalar::Float;
    }
    Ok((outputs, inputs))
}

/// Textures in one stage. OpenGL ES 3 guarantees no more, and a program with more
/// may not link.
const MAX_TEXTURES: usize = 16;

/// What a host has to bind, as in [`Linked`].
struct Resources {
    textures: Vec<Texture>,
    blocks: Vec<Option<Block>>,
    array_blocks: Vec<ArrayBlock>,
    buffers: Vec<(u32, String)>,
}

/// Lists what the stages need. `stereo` says if any reads `UnityStereoGlobals`.
fn resources(modules: &[&Module], stereo: bool, defer_fragment_limit: bool) -> Result<Resources> {
    let mut textures: Vec<Texture> = Vec::new();
    let mut blocks: Vec<Option<Block>> = Vec::new();
    let mut buffers: Vec<(u32, String)> = Vec::new();
    if stereo {
        blocks.push(None);
    }
    for module in modules {
        if module.textures.len() > MAX_TEXTURES
            && !(defer_fragment_limit && module.stage == Stage::Pixel)
        {
            return Err(Error::Unsupported(format!(
                "more than {MAX_TEXTURES} textures in one stage"
            )));
        }
        for texture in &module.textures {
            match textures.iter_mut().find(|known| known.name == texture.name) {
                Some(known) if known.shape == texture.shape => known.shadow |= texture.shadow,
                Some(known) => {
                    let name = &known.name;
                    return Err(Error::Unsupported(format!("two shapes of {name}")));
                }
                None => textures.push(texture.clone()),
            }
            if texture.shape == TextureShape::CubeArray {
                return Err(Error::Unsupported("cube map array".into()));
            }
        }
        for block in &module.blocks {
            if let Some(previous) = blocks.iter().flatten().find(|item| item.name == block.name) {
                if previous != block {
                    return Err(Error::Unsupported(format!(
                        "incompatible layouts of {}",
                        block.name
                    )));
                }
            } else {
                blocks.push(Some(block.clone()));
            }
        }
        for buffer in &module.buffers {
            if buffers.contains(buffer) {
                continue;
            }
            if buffers.iter().any(|(slot, _)| *slot == buffer.0) {
                return Err(Error::Unsupported("two buffers in one slot".into()));
            }
            if buffers.iter().any(|(_, name)| *name == buffer.1) {
                return Err(Error::Unsupported("one buffer in two slots".into()));
            }
            buffers.push(buffer.clone());
        }
    }
    let array_blocks = array_blocks::plan(modules.iter().copied(), &textures)?;
    Ok(Resources {
        textures,
        blocks,
        array_blocks,
        buffers,
    })
}

/// What all stages declare alike.
struct Shared<'a> {
    options: Options,
    textures: &'a [Texture],
    blocks: &'a [Option<Block>],
    array_blocks: &'a [ArrayBlock],
    passes_eye: bool,
    eye_location: usize,
}

impl Shared<'_> {
    fn packed(&self, uniform: &Uniform) -> bool {
        self.array_blocks
            .iter()
            .any(|b| b.members.contains(uniform))
    }

    fn loose(&self, module: &Module) -> Vec<Uniform> {
        module
            .uniforms
            .iter()
            .filter(|u| !self.packed(u))
            .cloned()
            .collect()
    }

    fn header(&self, out: &mut String, writer: &Writer) {
        let version = if self.options.es31 { "310" } else { "300" };
        let extension = match writer.module.stage {
            Stage::Vertex if self.options.multiview => MULTIVIEW,
            _ => "",
        };
        Self::start(out, writer, version, extension);
    }

    fn start(out: &mut String, writer: &Writer, version: &str, extension: &str) {
        let module = writer.module;
        line(out, format_args!("#version {version} es"));
        out.push_str(extension);
        if !writer.hash_dots.is_empty() && version == "310" {
            out.push_str(sine_hash::EXTENSION);
        }
        if !module.blocks.is_empty() {
            out.push_str(INSTANCING_SIZE);
        }
        out.push('\n');
        if module.stage == Stage::Pixel {
            out.push_str("precision highp float;\nprecision highp int;\n");
        }
        out.push_str(MACROS);
    }

    fn varying(
        &self,
        out: &mut String,
        direction: &str,
        location: usize,
        item: &Varying,
        name: &str,
    ) {
        if self.options.es31 {
            let _ = write!(out, "layout(location = {location}) ");
        }
        let how = match (item.flat, item.centroid) {
            (true, _) => "flat ",
            (false, true) => "centroid ",
            (false, false) => "",
        };
        let ty = type_name(item.ty);
        line(out, format_args!("{how}{direction} highp {ty} {name};"));
    }

    fn eye(&self, out: &mut String, direction: &str) {
        if !self.passes_eye {
            return;
        }
        if self.options.es31 {
            let _ = write!(out, "layout(location = {}) ", self.eye_location);
        }
        line(out, format_args!("flat {direction} highp int bf_Eye;"));
    }
}

/// Ignores the result because writing to a string cannot fail.
fn line(out: &mut String, text: std::fmt::Arguments) {
    let _ = writeln!(out, "{text}");
}

/// Writes the body first, noting what it uses, then the declarations.
struct Writer<'a> {
    module: &'a Module,
    options: Options,
    /// Components that each input has in the stage before, where it is known.
    /// Zero if that stage does not write it.
    linked_widths: &'a [u8],
    /// Prefixes of the values this stage reads and writes.
    reads: &'static str,
    writes: &'static str,
    /// Values that are different for each eye. In a vertex program these are
    /// outputs, and in a geometry program inputs.
    by_eye: &'a [bool],
    /// Tells the pixel program which eye it is drawing.
    passes_eye: bool,
    body: String,
    temps: BTreeSet<(u32, bool)>,
    /// Reads `UnityStereoGlobals`.
    stereo: bool,
    /// Reads the eye itself.
    eye: bool,
    converts: bool,
    hash_sines: BTreeSet<u32>,
    hash_dots: BTreeSet<usize>,
}

impl<'a> Writer<'a> {
    fn new(module: &'a Module, options: Options, linked_widths: &'a [u8]) -> Self {
        let hash_sines = if module.preserve_sine_hashes {
            sine_hash::sine_hashes(&module.body)
        } else {
            BTreeSet::new()
        };
        let hash_dots = if hash_sines.is_empty() {
            BTreeSet::new()
        } else {
            sine_hash::dots::dot_inputs(&module.body, &hash_sines)
        };
        Self {
            hash_sines,
            hash_dots,
            module,
            options,
            linked_widths,
            reads: VS,
            writes: VS,
            by_eye: &[],
            passes_eye: false,
            body: String::new(),
            temps: BTreeSet::new(),
            stereo: false,
            eye: false,
            converts: false,
        }
    }

    fn is_vertex(&self) -> bool {
        self.module.stage == Stage::Vertex
    }

    /// Whether the position is kept until it can be written.
    fn holds_position(&self) -> bool {
        self.module.is_direct3d_position || self.module.stage == Stage::Geometry
    }

    fn body(&mut self) {
        let module = self.module;
        for (index, statement) in module.body.iter().enumerate() {
            let text = self.statement(index, statement);
            self.body.push_str(&text);
        }
    }

    fn finish(self, out: &mut String, shared: &Shared) {
        self.declarations(out, shared);
        out.push_str("void main()\n{\n");
        if self.is_vertex() && shared.passes_eye {
            out.push_str("    bf_Eye = int(gl_ViewID_OVR);\n");
        }
        out.push_str(&self.body);
        out.push_str("}\n");
    }

    /// Everything before `main` that is not passed between stages.
    fn declarations(&self, out: &mut String, shared: &Shared) {
        for uniform in &self.module.uniforms {
            if !shared.packed(uniform) {
                declare_uniform(out, uniform, "uniform \t");
            }
        }
        if self.stereo {
            declare_stereo(out);
        }
        for block in &self.module.blocks {
            let known = shared.blocks.iter();
            let binding = known
                .take_while(|item| item.as_ref() != Some(block))
                .count();
            let (name, rows) = (&block.name, block.rows);
            block_start(out, binding, name);
            line(
                out,
                format_args!(
                    "\tUNITY_UNIFORM vec4 bf_{name}[UNITY_RUNTIME_INSTANCING_ARRAY_SIZE * {rows}];"
                ),
            );
            block_end(out);
        }
        for (index, block) in shared.array_blocks.iter().enumerate() {
            if self
                .module
                .uniforms
                .iter()
                .any(|u| block.members.contains(u))
            {
                block_start(out, shared.blocks.len() + index, &block.name);
                for member in &block.members {
                    declare_uniform(out, member, "\tUNITY_UNIFORM ");
                }
                block_end(out);
            }
        }
        for texture in &self.module.textures {
            let known = shared.textures.iter();
            let index = known.take_while(|item| item.name != texture.name).count();
            let shape = match texture.shape {
                TextureShape::D2 => "2D",
                TextureShape::D2Array => "2DArray",
                TextureShape::D3 => "3D",
                TextureShape::Cube => "Cube",
                TextureShape::CubeArray => "CubeArray",
            };
            let name = &texture.name;
            if texture.shadow {
                line(out, format_args!("uniform highp sampler{shape} {name};"));
                line(
                    out,
                    format_args!(
                        "UNITY_LOCATION({index}) uniform highp sampler{shape}Shadow hlslcc_zcmp{name};"
                    ),
                );
            } else {
                line(
                    out,
                    format_args!("UNITY_LOCATION({index}) uniform highp sampler{shape} {name};"),
                );
            }
        }
        for (slot, name) in &self.module.buffers {
            line(
                out,
                format_args!(
                    "layout(std430, binding = {slot}) readonly buffer {name} {{\n\tuint {name}_buf[];\n}};"
                ),
            );
        }
        if !self.module.immediates.is_empty() {
            let count = self.module.immediates.len();
            let rows: Vec<String> = self
                .module
                .immediates
                .iter()
                .map(|[x, y, z, w]| format!("uvec4({x}u, {y}u, {z}u, {w}u)"))
                .collect();
            let rows = rows.join(", ");
            line(
                out,
                format_args!("const uvec4 bf_icb[{count}] = uvec4[{count}]({rows});"),
            );
        }
        for (register, rows) in &self.module.indexable {
            line(out, format_args!("ivec4 bf_x{register}[{rows}];"));
        }
        for (register, int) in &self.temps {
            match int {
                true => line(out, format_args!("ivec4 bf_i{register};")),
                false => line(out, format_args!("vec4 bf_r{register};")),
            }
        }
        if self.holds_position() {
            out.push_str("vec4 bf_position;\n");
        }
        if self.converts {
            out.push_str(TO_DIRECT3D);
        }
        if !self.hash_sines.is_empty() {
            out.push_str(sine_hash::SINE);
        }
        if !self.hash_dots.is_empty() {
            out.push_str(sine_hash::DOT);
        }
    }

    fn statement(&mut self, index: usize, statement: &Statement) -> String {
        match statement {
            Statement::Let(id, value) => {
                let ty = type_name(value.ty);
                let rhs = match &value.kind {
                    ExprKind::Call(Function::Sin, args) if self.hash_sines.contains(id) => {
                        format!("bf_hashSin({})", self.list(args))
                    }
                    _ => self.expr(value),
                };
                format!("    {ty} bf_s{id} = {rhs};\n")
            }
            Statement::Assign {
                place,
                components,
                value,
            } => {
                let all = match place {
                    Place::Output(index) => self
                        .module
                        .outputs
                        .get(*index)
                        .map_or(4, |output| usize::from(output.ty.width)),
                    Place::FragDepth => 1,
                    _ => 4,
                };
                let whole = components.len() == all;
                let place = self.place(place);
                let mask = if whole {
                    String::new()
                } else {
                    swizzle_text(components)
                };
                let rhs = match &value.kind {
                    ExprKind::Call(Function::Dot, args) if self.hash_dots.contains(&index) => {
                        format!("bf_hashDot({})", self.list(args))
                    }
                    _ => self.expr(value),
                };
                format!("    {place}{mask} = {rhs};\n")
            }
            Statement::If(test) => format!("    if ({}) {{\n", self.condition(test)),
            Statement::Else => "    } else {\n".into(),
            Statement::EndIf | Statement::EndLoop => "    }\n".into(),
            Statement::Loop => "    while (true) {\n".into(),
            Statement::Switch(value) => format!("    switch ({}) {{\n", self.expr(value)),
            Statement::Case(value) => format!("    case {}:\n", int_text(*value as u32)),
            Statement::Default => "    default:\n".into(),
            // A label must have a statement after it.
            Statement::EndSwitch => "    break;\n    }\n".into(),
            Statement::Break => "    break;\n".into(),
            Statement::Continue => "    continue;\n".into(),
            Statement::Discard => "    discard;\n".into(),
            Statement::Return if self.module.is_direct3d_position && self.is_vertex() => {
                format!("{TO_OPENGL}    return;\n")
            }
            Statement::Return => "    return;\n".into(),
            Statement::Emit => self.emit(),
            Statement::EndPrimitive => "    EndPrimitive();\n".into(),
        }
    }

    /// A comparison as a bool.
    fn condition(&mut self, expr: &Expr) -> String {
        if let ExprKind::Compare(comparison, a, b) = &expr.kind {
            let is_zero = matches!(&b.kind, ExprKind::Literal(bits) if bits == &[0]);
            if *comparison == Comparison::NotEqual
                && is_zero
                && matches!(a.kind, ExprKind::Compare(..))
            {
                return self.condition(a);
            }
            let operator = match comparison {
                Comparison::Equal => "==",
                Comparison::NotEqual => "!=",
                Comparison::Less => "<",
                Comparison::GreaterEqual => ">=",
            };
            return format!("{} {operator} {}", self.expr(a), self.expr(b));
        }
        format!("{} != 0", self.expr(expr))
    }

    fn expr(&mut self, expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Literal(bits) => literal_text(expr.ty.scalar, bits),
            ExprKind::Read(place) => self.place(place),
            ExprKind::Swizzle(inner, components) => {
                let text = self.expr(inner);
                if inner.width() > 1 {
                    return format!("{text}{}", swizzle_text(components));
                }
                if components.len() == 1 {
                    return text;
                }
                format!("{}({text})", type_name(expr.ty))
            }
            ExprKind::Vector(parts) => {
                let parts = self.list(parts);
                format!("{}({parts})", type_name(expr.ty))
            }
            ExprKind::Bits(inner) => {
                let text = self.expr(inner);
                let function = match (inner.ty.scalar, expr.ty.scalar) {
                    (Scalar::Float, Scalar::Int) => "floatBitsToInt",
                    (Scalar::Float, Scalar::Uint) => "floatBitsToUint",
                    (Scalar::Int, Scalar::Float) => "intBitsToFloat",
                    (Scalar::Uint, Scalar::Float) => "uintBitsToFloat",
                    _ => type_name(expr.ty),
                };
                format!("{function}({text})")
            }
            ExprKind::Convert(inner) => {
                format!("{}({})", type_name(expr.ty), self.expr(inner))
            }
            ExprKind::Unary(Unary::Negate, inner) => format!("(-{})", self.expr(inner)),
            ExprKind::Unary(Unary::Not, inner) => format!("(~{})", self.expr(inner)),
            ExprKind::Binary(operator, a, b) => {
                let operator = match operator {
                    Binary::Add => "+",
                    Binary::Subtract => "-",
                    Binary::Multiply => "*",
                    Binary::Divide => "/",
                    Binary::Remainder => "%",
                    Binary::And => "&",
                    Binary::Or => "|",
                    Binary::Xor => "^",
                    Binary::ShiftLeft => "<<",
                    Binary::ShiftRight => ">>",
                };
                format!("({} {operator} {})", self.expr(a), self.expr(b))
            }
            ExprKind::Call(function, arguments) => {
                let name = match function {
                    Function::Abs => "abs",
                    Function::Ceil => "ceil",
                    Function::Cos => "cos",
                    Function::DerivativeX => "dFdx",
                    Function::DerivativeY => "dFdy",
                    Function::Dot => "dot",
                    Function::Exp2 => "exp2",
                    Function::Floor => "floor",
                    Function::Fract => "fract",
                    Function::InverseSqrt => "inversesqrt",
                    Function::Log2 => "log2",
                    Function::Max => "max",
                    Function::Min => "min",
                    Function::RoundEven => "roundEven",
                    Function::Sin => "sin",
                    Function::Sqrt => "sqrt",
                    Function::Truncate => "trunc",
                    Function::ToDirect3d => {
                        self.converts = true;
                        "bf_toDirect3d"
                    }
                };
                format!("{name}({})", self.list(arguments))
            }
            ExprKind::Compare(..) => format!("({} ? -1 : 0)", self.condition(expr)),
            ExprKind::Select(test, a, b) => {
                let test = self.condition(test);
                format!("({test} ? {} : {})", self.expr(a), self.expr(b))
            }
            ExprKind::Sample(sample) => self.sample(sample),
            ExprKind::TextureSize { texture, level } => {
                let name = self.texture_name(*texture);
                format!("textureSize({name}, {})", self.expr(level))
            }
        }
    }

    fn list(&mut self, parts: &[Expr]) -> String {
        let parts: Vec<String> = parts.iter().map(|part| self.expr(part)).collect();
        parts.join(", ")
    }

    fn texture_name(&self, texture: usize) -> &'a str {
        let texture = self.module.textures.get(texture);
        texture.map_or("", |texture| texture.name.as_str())
    }

    fn sample(&mut self, sample: &Sample) -> String {
        let name = self.texture_name(sample.texture);
        let shape = self.module.textures.get(sample.texture);
        let shape = shape.map_or(TextureShape::D2, |texture| texture.shape);
        let at = self.expr(&sample.coordinates);
        let (offset, offset_name) = match (sample.offset, shape) {
            (Some([x, y, z]), TextureShape::D3) => (format!(", ivec3({x}, {y}, {z})"), "Offset"),
            (Some([x, y, _]), _) => (format!(", ivec2({x}, {y})"), "Offset"),
            (None, _) => (String::new(), ""),
        };
        match &sample.mode {
            SampleMode::Implicit => format!("texture{offset_name}({name}, {at}{offset})"),
            SampleMode::Bias(bias) => {
                let bias = self.expr(bias);
                format!("texture{offset_name}({name}, {at}{offset}, {bias})")
            }
            SampleMode::Level(level) => {
                let level = self.expr(level);
                format!("textureLod{offset_name}({name}, {at}, {level}{offset})")
            }
            SampleMode::Gradient(x, y) => {
                let (x, y) = (self.expr(x), self.expr(y));
                format!("textureGrad{offset_name}({name}, {at}, {x}, {y}{offset})")
            }
            SampleMode::Fetch(level) => {
                let level = self.expr(level);
                format!("texelFetch{offset_name}({name}, {at}, {level}{offset})")
            }
            SampleMode::Compare(value) => {
                let value = self.expr(value);
                let ty = if shape == TextureShape::D2 { 3 } else { 4 };
                format!("texture{offset_name}(hlslcc_zcmp{name}, vec{ty}({at}, {value}){offset})")
            }
            SampleMode::CompareLevelZero(value) => {
                let value = self.expr(value);
                let name = format!("hlslcc_zcmp{name}");
                match shape {
                    TextureShape::D2 => {
                        format!("textureLod{offset_name}({name}, vec3({at}, {value}), 0.0{offset})")
                    }
                    TextureShape::D2Array => format!(
                        "textureGrad{offset_name}({name}, vec4({at}, {value}), vec2(0.0), \
                         vec2(0.0){offset})"
                    ),
                    // There is no way to name a level, but shadow maps have one.
                    _ => format!("texture({name}, vec4({at}, {value}))"),
                }
            }
        }
    }

    fn place(&mut self, place: &Place) -> String {
        match place {
            Place::Temp { register, int } => {
                self.temps.insert((*register, *int));
                let kind = if *int { 'i' } else { 'r' };
                format!("bf_{kind}{register}")
            }
            Place::Scratch(id) => format!("bf_s{id}"),
            Place::Indexable { register, row } => format!("bf_x{register}[{}]", self.expr(row)),
            Place::Immediates(row) => format!("bf_icb[{}]", self.expr(row)),
            Place::Input(index) => match self.module.inputs.get(*index) {
                Some(input) if self.is_vertex() => attribute(input),
                Some(input) => {
                    let name = passed(self.reads, input);
                    format!("{name}{}", self.narrow(*index, input))
                }
                None => String::new(),
            },
            Place::Output(index) => match self.module.outputs.get(*index) {
                Some(output) if self.module.stage == Stage::Pixel => target(output),
                // Geometry output registers survive EmitVertex in DXBC, unlike GLSL outputs.
                Some(output) if self.module.stage == Stage::Geometry => passed(HELD, output),
                Some(output) if self.by_eye.get(*index) == Some(&true) && self.is_vertex() => {
                    passed(HELD, output)
                }
                Some(output) => passed(self.writes, output),
                None => String::new(),
            },
            Place::Position if self.holds_position() => "bf_position".into(),
            Place::Position => "gl_Position".into(),
            // Depth as Direct3D measures it, and w before the division.
            Place::FragCoord => {
                "vec4(gl_FragCoord.xy, 1.0 - gl_FragCoord.z, 1.0 / gl_FragCoord.w)".into()
            }
            Place::GlFragCoord => "gl_FragCoord".into(),
            Place::FragDepth => "gl_FragDepth".into(),
            Place::FrontFacing => "(gl_FrontFacing ? -1 : 0)".into(),
            Place::VertexId => "gl_VertexID".into(),
            Place::InstanceId => "gl_InstanceID".into(),
            Place::Eye => {
                self.eye = true;
                self.eye_text()
            }
            Place::Uniform { uniform, row } => {
                let Some(uniform) = self.module.uniforms.get(*uniform) else {
                    return String::new();
                };
                let name = uniform_name(uniform);
                match row {
                    Some(row) => format!("{name}[{}]", self.expr(row)),
                    None => name,
                }
            }
            Place::Block { block, row } => {
                let block = self.module.blocks.get(*block);
                let name = block.map_or("", |block| block.name.as_str());
                format!("bf_{name}[{}]", self.expr(row))
            }
            Place::StereoMatrix { name, row } => {
                self.stereo = true;
                format!("hlslcc_mtx4x4{name}[{}]", self.expr(row))
            }
            Place::StereoPosition => {
                self.stereo = true;
                format!("unity_StereoWorldSpaceCameraPos[{}]", self.eye_text())
            }
            Place::StereoPositionAt(eye) => {
                self.stereo = true;
                format!("unity_StereoWorldSpaceCameraPos[{}]", self.expr(eye))
            }
            Place::Word { buffer, index } => {
                let buffer = self.module.buffers.get(*buffer);
                let name = buffer.map_or("", |(_, name)| name.as_str());
                format!("{name}_buf[{}]", self.expr(index))
            }
            Place::VertexInput { vertex, input } => {
                let vertex = self.expr(vertex);
                self.vertex_input(*input, &vertex)
            }
            Place::PrimitiveId => "gl_PrimitiveIDIn".into(),
            // Each authored geometry instance gets two invocations in stereo.
            Place::GsInstanceId if self.options.multiview => "(gl_InvocationID >> 1)".into(),
            Place::GsInstanceId => "gl_InvocationID".into(),
            Place::DomainPoint => "gl_TessCoord".into(),
            Place::Patch(row) => format!("bf_patch[{}]", self.expr(row)),
        }
    }

    fn eye_text(&self) -> String {
        let by_eye = !self.by_eye.is_empty();
        match (self.options.multiview, self.module.stage) {
            (false, _) => "0".into(),
            (true, Stage::Vertex) if !by_eye => "int(gl_ViewID_OVR)".into(),
            (true, Stage::Pixel) => "bf_Eye".into(),
            (true, Stage::Geometry) => "bf_targetEye".into(),
            (true, _) => "bf_view".into(),
        }
    }

    /// Picks the components of an input that this stage knows of, if there are
    /// more.
    fn narrow(&self, index: usize, input: &Varying) -> &'static str {
        let linked = self.linked_widths.get(index);
        if linked.is_none_or(|linked| *linked <= input.ty.width) {
            return "";
        }
        match input.ty.width {
            1 => ".x",
            2 => ".xy",
            3 => ".xyz",
            _ => "",
        }
    }
}

fn declare_uniform(out: &mut String, uniform: &Uniform, qualifier: &str) {
    let name = uniform_name(uniform);
    let ty = type_name(Type::new(uniform.scalar, uniform.columns));
    let size = match (uniform.is_matrix, uniform.array_size) {
        (true, count) => format!("[{}]", 4 * count.max(1)),
        (false, 0) => String::new(),
        (false, count) => format!("[{count}]"),
    };
    line(out, format_args!("{qualifier}{ty} {name}{size};"));
}

fn uniform_name(uniform: &Uniform) -> String {
    let prefix = if uniform.is_matrix {
        "hlslcc_mtx4x4"
    } else {
        ""
    };
    format!("{prefix}{}", uniform.name)
}

fn block_start(out: &mut String, binding: usize, name: &str) {
    line(
        out,
        format_args!(
            "#if HLSLCC_ENABLE_UNIFORM_BUFFERS\nUNITY_BINDING({binding}) uniform {name} {{\n#endif"
        ),
    );
}

fn block_end(out: &mut String) {
    out.push_str("#if HLSLCC_ENABLE_UNIFORM_BUFFERS\n};\n#endif\n");
}

fn declare_stereo(out: &mut String) {
    block_start(out, 0, "UnityStereoGlobals");
    for name in STEREO_MATRICES {
        line(
            out,
            format_args!("\tUNITY_UNIFORM vec4 hlslcc_mtx4x4{name}[8];"),
        );
    }
    out.push_str("\tUNITY_UNIFORM vec3 unity_StereoWorldSpaceCameraPos[2];\n");
    out.push_str("\tUNITY_UNIFORM vec4 unity_StereoScaleOffset[2];\n");
    block_end(out);
}

fn attribute(item: &Varying) -> String {
    format!("in_{}{}", item.name, item.index)
}

fn passed(prefix: &str, item: &Varying) -> String {
    // GLSL reserves consecutive underscores. These links are private to the
    // stage pair, so escape the complete semantic in our own namespace and
    // keep the index separate. Unity still receives its usual attributes.
    if item.name.starts_with('_') || item.name.contains("__") {
        let mut name = if prefix == VS {
            format!("bf_varying_{}_", item.index)
        } else {
            format!("bf_varying_{prefix}_{}_", item.index)
        };
        for byte in item.name.bytes() {
            let _ = write!(name, "{byte:02x}");
        }
        return name;
    }
    format!("{prefix}_{}{}", item.name, item.index)
}

/// Declares an input that the stage before does not write.
fn declare_missing(out: &mut String, input: &Varying, prefix: &str) {
    let (ty, name) = (type_name(input.ty), passed(prefix, input));
    line(out, format_args!("const {ty} {name} = {ty}(0);"));
}

fn declare_targets(out: &mut String, fragment: &Module) {
    for output in &fragment.outputs {
        let (ty, index) = (type_name(output.ty), output.index);
        let name = target(output);
        line(
            out,
            format_args!("layout(location = {index}) out highp {ty} {name};"),
        );
    }
}

fn target(item: &Varying) -> String {
    format!("SV_Target{}", item.index)
}

fn type_name(ty: Type) -> &'static str {
    match (ty.scalar, ty.width) {
        (Scalar::Float, 1) => "float",
        (Scalar::Float, 2) => "vec2",
        (Scalar::Float, 3) => "vec3",
        (Scalar::Float, _) => "vec4",
        (Scalar::Int, 1) => "int",
        (Scalar::Int, 2) => "ivec2",
        (Scalar::Int, 3) => "ivec3",
        (Scalar::Int, _) => "ivec4",
        (Scalar::Uint, 1) => "uint",
        (Scalar::Uint, 2) => "uvec2",
        (Scalar::Uint, 3) => "uvec3",
        (Scalar::Uint, _) => "uvec4",
    }
}

fn swizzle_text(components: &[u8]) -> String {
    let mut text = String::from(".");
    text.extend(components.iter().map(|component| match component {
        0 => 'x',
        1 => 'y',
        2 => 'z',
        _ => 'w',
    }));
    text
}

fn literal_text(scalar: Scalar, bits: &[u32]) -> String {
    let one = |bits: u32| match scalar {
        Scalar::Float => float_text(bits),
        Scalar::Int => int_text(bits),
        Scalar::Uint => format!("{bits}u"),
    };
    match bits {
        [only] => one(*only),
        [first, rest @ ..] => {
            let ty = type_name(Type::new(scalar, bits.len() as u8));
            if rest.iter().all(|item| item == first) {
                return format!("{ty}({})", one(*first));
            }
            let parts: Vec<String> = bits.iter().map(|bits| one(*bits)).collect();
            format!("{ty}({})", parts.join(", "))
        }
        [] => String::new(),
    }
}

/// The shortest text that reads back as the same float. ANGLE can reject
/// the shortest decimal for ±MAX as overflow before rounding to float.
fn float_text(bits: u32) -> String {
    let value = f32::from_bits(bits);
    if value == 0.0 && value.is_sign_positive() || value.is_normal() && value.abs() != f32::MAX {
        if value < 0.0 {
            return format!("({value:?})");
        }
        return format!("{value:?}");
    }
    format!("uintBitsToFloat({bits}u)")
}

fn int_text(bits: u32) -> String {
    match bits as i32 {
        i32::MIN => "int(2147483648u)".into(),
        value if value < 0 => format!("({value})"),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fragment_sampler_budget_can_be_deferred_for_packing() {
        let options = Options {
            es31: true,
            multiview: false,
        };
        let mut vertex = Module::new(Stage::Vertex);
        let mut fragment = Module::new(Stage::Pixel);
        fragment
            .textures
            .extend((0..=MAX_TEXTURES).map(|index| Texture {
                name: format!("Image{index}"),
                shape: TextureShape::D2,
                shadow: false,
            }));
        assert!(write(&vertex, &fragment, options).is_err());
        let packing = write_for_packing(&vertex, &fragment, options).unwrap();
        assert_eq!(packing.textures, fragment.textures);
        vertex.textures.clone_from(&fragment.textures);
        assert!(write_for_packing(&vertex, &fragment, options).is_err());
        vertex.textures.clear();
        fragment.textures[0].shape = TextureShape::CubeArray;
        assert!(write_for_packing(&vertex, &fragment, options).is_err());
    }

    #[test]
    fn largest_finite_literals_preserve_exact_bits_without_overflow() {
        for value in [f32::MAX, f32::MIN] {
            let bits = value.to_bits();
            assert_eq!(float_text(bits), format!("uintBitsToFloat({bits}u)"));
        }
        assert_eq!(float_text(1.0f32.to_bits()), "1.0");
    }

    fn varying(name: &str, index: u32) -> Varying {
        Varying {
            name: name.into(),
            index,
            ty: Type::new(Scalar::Float, 4),
            flat: false,
            centroid: false,
        }
    }

    #[test]
    fn ordinary_links_and_unity_attributes_keep_their_names() {
        assert_eq!(passed(VS, &varying("TEXCOORD", 3)), "vs_TEXCOORD3");
        assert_eq!(passed(VS, &varying("LIGHT_COLOR", 2)), "vs_LIGHT_COLOR2");
        assert_eq!(attribute(&varying("_COLOR", 0)), "in__COLOR0");
    }

    #[test]
    fn escaped_links_avoid_reserved_names_and_collisions() {
        let cases = [
            ("_COLOR", 0),
            ("__COLOR", 0),
            ("COLOR", 0),
            ("A__B", 0),
            ("A_B", 0),
            ("_A1", 2),
            ("_A", 12),
        ];
        let names = cases.map(|(name, index)| passed(VS, &varying(name, index)));
        assert!(names.iter().all(|s| !s.contains("__")));
        assert_eq!(
            names.into_iter().collect::<BTreeSet<_>>().len(),
            cases.len()
        );
    }
}
