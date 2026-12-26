//! Writes linked shader stages as one GLSL ES program.
//!
//! The text follows what Unity 2019.3 stores for Quest: both stages in one
//! string, separated by `#ifdef`, with the same macros at the top. Unity's
//! player may edit those macros for the device it finds, so they are kept as
//! they are. Names are Unity's too, because the player binds by name.

use std::{collections::BTreeSet, fmt::Write as _};

mod array_blocks;
mod geometry;
pub mod parse;
mod tessellation;
pub use array_blocks::ArrayBlock;
pub use geometry::write_geometry;
pub use tessellation::write_tessellated_geometry;

use bundle_fairy_core::{Error, Result};

use crate::ir::{
    Binary, Block, Comparison, Expr, ExprKind, Function, Module, Place, Sample, SampleMode, Scalar,
    Statement, Texture, TextureShape, Type, Unary, Uniform, Varying,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Write GLSL ES 3.10, which structured buffers need, instead of 3.00.
    pub es31: bool,
    /// Draw both eyes with OVR multiview and explicit layers on geometry passes.
    pub multiview: bool,
}

/// A program and what the host has to bind to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    pub source: String,
    pub fragment_uniforms: Vec<Uniform>,
    pub vertex_uniforms: Vec<Uniform>,
    pub hull_uniforms: Vec<Uniform>,
    pub domain_uniforms: Vec<Uniform>,
    pub geometry_uniforms: Vec<Uniform>,
    /// In binding order.
    pub textures: Vec<Texture>,
    /// Uniform blocks in binding order. `None` is `UnityStereoGlobals`.
    pub blocks: Vec<Option<Block>>,
    /// Array blocks occupy the next bindings after stereo and instancing.
    pub array_blocks: Vec<ArrayBlock>,
    /// Binding and name of each storage buffer.
    pub buffers: Vec<(u32, String)>,
}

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

/// Links two stages. Interfaces are matched by semantic, as Direct3D does.
pub fn write(vertex: &Module, fragment: &Module, options: Options) -> Result<Linked> {
    write_stages(vertex, None, None, fragment, options)
}

fn write_stages(
    vertex: &Module,
    tessellation: Option<&crate::ir::Tessellation>,
    geometry: Option<&crate::ir::Geometry>,
    fragment: &Module,
    options: Options,
) -> Result<Linked> {
    let producer = geometry.map_or(vertex, |g| &g.module);
    let mut outputs = producer.outputs.clone();
    let mut inputs = Vec::new();
    for input in &fragment.inputs {
        let mut candidates = outputs.iter_mut().enumerate();
        let found = candidates
            .find(|(_, output)| (&output.name, output.index) == (&input.name, input.index));
        let Some((location, output)) = found else {
            if geometry.is_some() {
                return Err(Error::Unsupported(format!(
                    "geometry output missing for {}",
                    input.name
                )));
            }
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

    let linked_widths: Vec<u8> = inputs.iter().map(|(_, input)| input.ty.width).collect();
    let mut textures: Vec<Texture> = Vec::new();
    let mut blocks: Vec<Option<Block>> = Vec::new();
    let mut buffers: Vec<(u32, String)> = Vec::new();
    let mut vertex_writer = Writer::new(vertex, options, &[]);
    vertex_writer.corner_helper = geometry.is_some() && tessellation.is_none();
    vertex_writer.patch_output = tessellation.map(|_| tessellation::VERTEX_OUT);
    let mut fragment_writer = Writer::new(fragment, options, &linked_widths);
    vertex_writer.body(None)?;
    fragment_writer.body(None)?;
    let passes_eye = fragment_writer.eye || fragment_writer.stereo;
    let patch = tessellation
        .map(|t| tessellation::Writers::new(&vertex_writer, t, options))
        .transpose()?;
    let upstream = patch.as_ref().map_or(&vertex_writer, |p| &p.domain);
    let geometry_writer = geometry
        .map(|g| {
            let inline_emit = options
                .multiview
                .then(|| geometry::emit(&g.module, passes_eye, true));
            geometry::writer(
                upstream.module,
                &g.module,
                options,
                upstream.patch_output,
                None,
                inline_emit.as_deref(),
            )
        })
        .transpose()?;
    if vertex_writer.stereo
        || patch.as_ref().is_some_and(|p| p.hull.stereo)
        || fragment_writer.stereo
        || geometry_writer.as_ref().is_some_and(|w| w.stereo)
    {
        blocks.push(None);
    }
    let stages = [fragment, vertex]
        .into_iter()
        .chain(tessellation.into_iter().flat_map(|t| [&t.hull, &t.domain]))
        .chain(geometry.map(|g| &g.module));
    for module in stages.clone() {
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
            if geometry.is_some()
                && blocks
                    .iter()
                    .flatten()
                    .any(|b| b.name == block.name && b != block)
            {
                return Err(Error::Unsupported(format!(
                    "incompatible layouts of {}",
                    block.name
                )));
            }
            if !blocks.contains(&Some(block.clone())) {
                blocks.push(Some(block.clone()));
            }
        }
        for buffer in &module.buffers {
            if buffers.contains(buffer) {
                continue;
            }
            if buffers
                .iter()
                .any(|(slot, name)| *slot == buffer.0 || (geometry.is_some() && *name == buffer.1))
            {
                return Err(Error::Unsupported("two buffers in one slot".into()));
            }
            buffers.push(buffer.clone());
        }
    }
    if !buffers.is_empty() && !options.es31 {
        return Err(Error::Unsupported(
            "structured buffer in GLSL ES 3.00".into(),
        ));
    }

    let array_blocks = array_blocks::plan(stages, &textures)?;
    let shared = Shared {
        options,
        textures: &textures,
        blocks: &blocks,
        array_blocks: &array_blocks,
        passes_eye,
        eye_location: outputs.len(),
    };
    let mut source = String::from("#ifdef VERTEX\n");
    shared.header(&mut source, vertex);
    // A layered GS still draws into Unity's two-view OVR framebuffer.
    if options.multiview {
        source.push_str("layout(num_views = 2) in;\n");
    }
    for input in &vertex.inputs {
        let (ty, name) = (type_name(input.ty), attribute(input));
        line(&mut source, format_args!("in highp {ty} {name};"));
    }
    let mut geometry_source = String::new();
    if let (Some(g), Some(writer)) = (geometry, geometry_writer) {
        if let Some(writers) = &patch {
            writers.stages(
                &mut source,
                &mut geometry_source,
                &vertex_writer,
                g.input,
                &shared,
            );
        }
        geometry::stages(
            &mut source,
            &mut geometry_source,
            g,
            &writer,
            upstream,
            &outputs,
            &shared,
        )?;
    } else {
        for (location, output) in outputs.iter().enumerate() {
            shared.varying(&mut source, "out", location, output);
        }
        shared.eye(&mut source, "out");
        vertex_writer.finish(&mut source, &shared);
    }
    source.push_str("\n#endif\n#ifdef FRAGMENT\n");

    shared.header(&mut source, fragment);
    for (location, input) in &inputs {
        match location {
            Some(location) => shared.varying(&mut source, "in", *location, input),
            None => {
                let (ty, name) = (type_name(input.ty), passed(input));
                line(&mut source, format_args!("const {ty} {name} = {ty}(0);"));
            }
        }
    }
    shared.eye(&mut source, "in");
    for output in &fragment.outputs {
        let (ty, index) = (type_name(output.ty), output.index);
        let name = target(output);
        line(
            &mut source,
            format_args!("layout(location = {index}) out highp {ty} {name};"),
        );
    }
    fragment_writer.finish(&mut source, &shared);
    source.push_str("\n#endif\n");
    source.push_str(&geometry_source);

    Ok(Linked {
        source,
        fragment_uniforms: shared.loose(fragment),
        vertex_uniforms: shared.loose(vertex),
        hull_uniforms: tessellation
            .map(|t| shared.loose(&t.hull))
            .unwrap_or_default(),
        domain_uniforms: tessellation
            .map(|t| shared.loose(&t.domain))
            .unwrap_or_default(),
        geometry_uniforms: geometry
            .map(|g| shared.loose(&g.module))
            .unwrap_or_default(),
        textures,
        blocks,
        array_blocks,
        buffers,
    })
}

/// What both stages declare alike.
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

    fn header(&self, out: &mut String, module: &Module) {
        let version = if self.options.es31 { "310" } else { "300" };
        line(out, format_args!("#version {version} es"));
        let vertex = module.stage == crate::sm5::Stage::Vertex;
        if vertex && self.options.multiview {
            out.push_str("#extension GL_OVR_multiview2 : require\n");
        }
        if module.stage == crate::sm5::Stage::Geometry {
            out.push_str("#extension GL_EXT_geometry_shader : require\n");
        }
        if matches!(
            module.stage,
            crate::sm5::Stage::Hull | crate::sm5::Stage::Domain
        ) {
            out.push_str("#extension GL_EXT_tessellation_shader : require\n");
        }
        if !module.blocks.is_empty() {
            out.push_str(INSTANCING_SIZE);
        }
        out.push('\n');
        if !vertex {
            out.push_str("precision highp float;\nprecision highp int;\n");
        }
        out.push_str(MACROS);
    }

    fn varying(&self, out: &mut String, direction: &str, location: usize, item: &Varying) {
        if self.options.es31 {
            let _ = write!(out, "layout(location = {location}) ");
        }
        let how = match (item.flat, item.centroid) {
            (true, _) => "flat ",
            (false, true) => "centroid ",
            (false, false) => "",
        };
        let (ty, name) = (type_name(item.ty), passed(item));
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
    linked_widths: &'a [u8],
    body: String,
    temps: BTreeSet<(u32, bool)>,
    /// Reads `UnityStereoGlobals`.
    stereo: bool,
    /// Reads the eye itself.
    eye: bool,
    converts: bool,
    corner_helper: bool,
    patch_input: Option<&'static str>,
    patch_output: Option<&'static str>,
    vertex_id: bool,
    instance_id: bool,
    geometry_inputs: Vec<(usize, &'static str)>,
    invalid_geometry_io: bool,
}

impl<'a> Writer<'a> {
    fn new(module: &'a Module, options: Options, linked_widths: &'a [u8]) -> Self {
        Self {
            module,
            options,
            linked_widths,
            body: String::new(),
            temps: BTreeSet::new(),
            stereo: false,
            eye: false,
            converts: false,
            corner_helper: false,
            patch_input: None,
            patch_output: None,
            vertex_id: false,
            instance_id: false,
            geometry_inputs: Vec::new(),
            invalid_geometry_io: false,
        }
    }

    fn is_vertex(&self) -> bool {
        self.module.stage == crate::sm5::Stage::Vertex
    }

    fn body(&mut self, inline_emit: Option<&str>) -> Result<()> {
        let module = self.module;
        for statement in &module.body {
            if let (Statement::Emit, Some(block)) = (statement, inline_emit) {
                self.body.push_str(block);
                continue;
            }
            let text = self.statement(statement);
            self.body.push_str(&text);
        }
        if self.invalid_geometry_io {
            return Err(Error::Unsupported(
                "invalid geometry stage input or output".into(),
            ));
        }
        Ok(())
    }

    fn declarations(&self, out: &mut String, shared: &Shared, prior: Option<&Module>) {
        for uniform in &self.module.uniforms {
            if shared.packed(uniform) || prior.is_some_and(|m| m.uniforms.contains(uniform)) {
                continue;
            }
            declare_uniform(out, uniform, "uniform \t");
        }
        if self.stereo && prior.is_none() {
            declare_stereo(out);
        }
        for block in &self.module.blocks {
            if prior.is_some_and(|m| m.blocks.contains(block)) {
                continue;
            }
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
            let uses = |m: &Module| m.uniforms.iter().any(|u| block.members.contains(u));
            if uses(self.module) && !prior.is_some_and(uses) {
                block_start(out, shared.blocks.len() + index, &block.name);
                for member in &block.members {
                    declare_uniform(out, member, "\tUNITY_UNIFORM ");
                }
                block_end(out);
            }
        }
        for texture in &self.module.textures {
            if prior.is_some_and(|m| m.textures.contains(texture)) {
                continue;
            }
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
            if prior.is_some_and(|m| m.buffers.iter().any(|(s, _)| s == slot)) {
                continue;
            }
            line(
                out,
                format_args!(
                    "layout(std430, binding = {slot}) readonly buffer {name} {{\n\tuint {name}_buf[];\n}};"
                ),
            );
        }
    }

    fn locals(&self, out: &mut String) {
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
    }

    fn finish(self, out: &mut String, shared: &Shared) {
        self.declarations(out, shared, None);
        self.locals(out);
        if self.module.is_direct3d_position {
            out.push_str("vec4 bf_position;\n");
        }
        if self.converts {
            out.push_str(TO_DIRECT3D);
        }
        out.push_str("void main()\n{\n");
        if self.is_vertex() && shared.passes_eye {
            out.push_str("    bf_Eye = int(gl_ViewID_OVR);\n");
        }
        out.push_str(&self.body);
        out.push_str("}\n");
    }

    fn statement(&mut self, statement: &Statement) -> String {
        match statement {
            Statement::Let(id, value) => {
                let ty = type_name(value.ty);
                format!("    {ty} bf_s{id} = {};\n", self.expr(value))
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
                format!("    {place}{mask} = {};\n", self.expr(value))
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
            Statement::Emit | Statement::Cut => {
                self.invalid_geometry_io |= self.module.stage != crate::sm5::Stage::Geometry;
                if matches!(statement, Statement::Emit) {
                    "    bf_emit();\n".into()
                } else {
                    "    EndPrimitive();\n".into()
                }
            }
            Statement::Return
                if self.is_vertex()
                    && !self.corner_helper
                    && self.patch_output.is_none()
                    && self.module.is_direct3d_position =>
            {
                "    \
                gl_Position = vec4(bf_position.x, -bf_position.y, \
                bf_position.w - 2.0 * bf_position.z, bf_position.w);\n    return;\n"
                    .into()
            }
            Statement::Return => "    return;\n".into(),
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
            Place::GeometryInput { input, corner } => {
                self.invalid_geometry_io |=
                    self.module.stage != crate::sm5::Stage::Geometry && self.patch_input.is_none();
                let corner = self.expr(corner);
                match input {
                    None if self.patch_input.is_some() => format!("gl_in[{corner}].gl_Position"),
                    None => format!("bf_cornerPosition[{corner}]"),
                    Some(index) => match self.geometry_inputs.get(*index) {
                        Some((binding, suffix)) => {
                            let name = self.patch_input.unwrap_or("bf_cornerOut");
                            format!("{name}{binding}[{corner}]{suffix}")
                        }
                        None => {
                            self.invalid_geometry_io = true;
                            String::new()
                        }
                    },
                }
            }
            Place::TessCoord => {
                self.invalid_geometry_io |= self.module.stage != crate::sm5::Stage::Domain;
                "gl_TessCoord".into()
            }
            Place::PrimitiveId | Place::GsInstanceId => {
                self.invalid_geometry_io |= self.module.stage != crate::sm5::Stage::Geometry;
                match place {
                    Place::PrimitiveId => "gl_PrimitiveIDIn".into(),
                    // The low bit selects the layer. Preserve the source SV_GSInstanceID.
                    Place::GsInstanceId if self.options.multiview => {
                        "(gl_InvocationID >> 1)".into()
                    }
                    _ => "gl_InvocationID".into(),
                }
            }
            Place::Input(index) if self.corner_helper => format!("bf_input{index}[bf_corner]"),
            Place::Input(index) => match self.module.inputs.get(*index) {
                Some(input) if self.is_vertex() => attribute(input),
                Some(input) => {
                    let mut name = passed(input);
                    let linked = self
                        .linked_widths
                        .get(*index)
                        .copied()
                        .unwrap_or(input.ty.width);
                    if linked > input.ty.width
                        && let Some(suffix) = match input.ty.width {
                            1 => Some(".x"),
                            2 => Some(".xy"),
                            3 => Some(".xyz"),
                            _ => None,
                        }
                    {
                        name.push_str(suffix);
                    }
                    name
                }
                None => String::new(),
            },
            Place::Output(index) if self.corner_helper => format!("bf_cornerOut{index}[bf_corner]"),
            Place::Output(index) if self.module.stage == crate::sm5::Stage::Geometry => {
                format!("bf_output{index}")
            }
            Place::Output(index) => match (self.patch_output, self.module.outputs.get(*index)) {
                (Some(name), _) => format!("{name}{index}"),
                (_, Some(output)) if self.is_vertex() => passed(output),
                (_, Some(output)) => target(output),
                (_, None) => String::new(),
            },
            Place::Position if self.corner_helper => "bf_cornerPosition[bf_corner]".into(),
            Place::Position if self.patch_output.is_some() => "gl_Position".into(),
            Place::Position
                if self.module.is_direct3d_position
                    || self.module.stage == crate::sm5::Stage::Geometry =>
            {
                "bf_position".into()
            }
            Place::Position => "gl_Position".into(),
            // Depth as Direct3D measures it, and w before the division.
            Place::FragCoord => {
                "vec4(gl_FragCoord.xy, 1.0 - gl_FragCoord.z, 1.0 / gl_FragCoord.w)".into()
            }
            Place::GlFragCoord => "gl_FragCoord".into(),
            Place::FragDepth => "gl_FragDepth".into(),
            Place::FrontFacing => "(gl_FrontFacing ? -1 : 0)".into(),
            Place::VertexId if self.corner_helper => {
                self.vertex_id = true;
                "bf_vertexID[bf_corner]".into()
            }
            Place::InstanceId if self.corner_helper => {
                self.instance_id = true;
                "bf_instanceID[bf_corner]".into()
            }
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
                self.invalid_geometry_io |= self.patch_output.is_some();
                self.stereo = true;
                format!("hlslcc_mtx4x4{name}[{}]", self.expr(row))
            }
            Place::StereoPosition => {
                self.invalid_geometry_io |= self.patch_output.is_some();
                self.stereo = true;
                format!("unity_StereoWorldSpaceCameraPos[{}]", self.eye_text())
            }
            Place::StereoPositionAt(eye) => {
                // The hull runs before GS duplicates the views. It may use a
                // proven fixed camera for its shared LOD, never a per-eye read.
                if self.patch_output.is_some() {
                    self.invalid_geometry_io |= self.module.stage != crate::sm5::Stage::Hull
                        || !self.options.multiview
                        || eye.ty != Type::new(Scalar::Int, 1)
                        || !matches!(&eye.kind, ExprKind::Literal(bits) if matches!(bits.as_slice(), [0 | 1]));
                }
                self.stereo = true;
                format!("unity_StereoWorldSpaceCameraPos[{}]", self.expr(eye))
            }
            Place::Word { buffer, index } => {
                let buffer = self.module.buffers.get(*buffer);
                let name = buffer.map_or("", |(_, name)| name.as_str());
                format!("{name}_buf[{}]", self.expr(index))
            }
        }
    }

    fn eye_text(&self) -> String {
        if self.corner_helper || self.module.stage == crate::sm5::Stage::Geometry {
            return "bf_targetEye".into();
        }
        match (self.options.multiview, self.is_vertex()) {
            (false, _) => "0".into(),
            (true, true) => "int(gl_ViewID_OVR)".into(),
            (true, false) => "bf_Eye".into(),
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

fn passed(item: &Varying) -> String {
    // GLSL reserves consecutive underscores. These links are private to the
    // stage pair, so escape the complete semantic in our own namespace and
    // keep the index separate. Unity still receives its usual attributes.
    if item.name.starts_with('_') || item.name.contains("__") {
        let mut name = format!("bf_varying_{}_", item.index);
        for byte in item.name.bytes() {
            let _ = write!(name, "{byte:02x}");
        }
        return name;
    }
    format!("vs_{}{}", item.name, item.index)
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
        assert_eq!(passed(&varying("TEXCOORD", 3)), "vs_TEXCOORD3");
        assert_eq!(passed(&varying("LIGHT_COLOR", 2)), "vs_LIGHT_COLOR2");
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
        let names = cases.map(|(name, index)| passed(&varying(name, index)));
        assert!(names.iter().all(|s| !s.contains("__")));
        assert_eq!(
            names.into_iter().collect::<BTreeSet<_>>().len(),
            cases.len()
        );
    }
}
