//! Writes passes with a geometry shader, and maybe tessellation.
//!
//! On Quest a multiview framebuffer alone does not route both geometry layers.
//! The geometry stage runs twice per authored invocation, once for each eye. The stages
//! before it run once, so what differs between the eyes there is worked out
//! twice and passed on side by side.
//!
//! That Quest draws this well was found by the authors of the vivify-quest mod,
//! which edits shaders to the same effect when the game loads them.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Result};

use super::{
    DS, GS, HS, Linked, MULTIVIEW, Options, Resources, Shared, TO_OPENGL, VS, Writer, attribute,
    declare_missing, declare_targets, line, link, literal_text, passed, resources, swizzle_text,
    type_name, uniform_name,
};
use crate::{
    ir::{
        ExprKind, Layout, Module, Pipeline, Place, Primitive, Scalar, Spacing, Topology, Type,
        Varying, eye_outputs, reads_eye,
    },
    sm5::Stage,
};

/// Unity asks for both, and devices have at least one.
const TESSELLATION: &str = "\
#ifdef GL_OES_tessellation_shader
#extension GL_OES_tessellation_shader : enable
#endif
#ifdef GL_EXT_tessellation_shader
#extension GL_EXT_tessellation_shader : enable
#endif
";

// What every device with OpenGL ES 3.2 can do.
const MAX_VERTICES: u32 = 256;
const MAX_TOTAL_COMPONENTS: u32 = 1024;
const MAX_LOCATIONS: usize = 16;
const MAX_INVOCATIONS: u32 = 32;

/// Prefixes of values that the vertex stage works out for each eye.
const LEFT: &str = "vs_left";
const RIGHT: &str = "vs_right";

/// Links all stages of a pass with a geometry shader. With `multiview` it draws
/// both eyes, and otherwise one.
pub fn write_pipeline(pipeline: &Pipeline, fragment: &Module, multiview: bool) -> Result<Linked> {
    let options = Options {
        es31: true,
        multiview,
    };
    let Pipeline {
        vertex,
        patch,
        geometry,
    } = pipeline;
    if vertex.stage != Stage::Vertex
        || geometry.stage != Stage::Geometry
        || fragment.stage != Stage::Pixel
        || patch.as_ref().is_some_and(|(hull, domain)| {
            hull.stage != Stage::Hull || domain.stage != Stage::Domain
        })
    {
        return Err(unsupported("stages in an unexpected order"));
    }
    if let Some((hull, domain)) = patch {
        for stage in [vertex, hull, domain] {
            if multiview && reads_eye(stage) || !shared_camera(stage, multiview) {
                return Err(unsupported("tessellation that depends on the eye"));
            }
        }
    }

    // Each stage gets values from the one before.
    let (before, reads) = match patch {
        Some((_, domain)) => (domain, DS),
        None => (vertex, VS),
    };
    let to_geometry = Interface::new(before, geometry, reads)?;
    let to_fragment = Interface::new(geometry, fragment, GS)?;
    let to_patch = match patch {
        Some((hull, domain)) => Some((
            Interface::new(vertex, hull, VS)?,
            Interface::new(hull, domain, HS)?,
        )),
        None => None,
    };
    // The vertex stage only runs twice if it has to.
    let by_eye = match multiview && reads_eye(vertex) {
        true => eye_outputs(vertex),
        false => Vec::new(),
    };
    let rights = right_locations(&by_eye);
    let right = |location: &Option<usize>| right_location(&rights, (*location)?);
    let inputs = to_geometry.inputs.iter();
    let read_by_eye: Vec<bool> = inputs
        .map(|(location, _)| right(location).is_some())
        .collect();

    let mut vertex_writer = Writer::new(vertex, options, &[]);
    vertex_writer.by_eye = &by_eye;
    let mut geometry_writer = to_geometry.reader(geometry, options, GS);
    geometry_writer.by_eye = &read_by_eye;
    let mut fragment_writer = to_fragment.reader(fragment, options, "");
    fragment_writer.body();
    let passes_eye = multiview && (fragment_writer.eye || fragment_writer.stereo);
    geometry_writer.passes_eye = passes_eye;
    vertex_writer.body();
    geometry_writer.body();
    let mut writers = vec![vertex_writer];
    if let (Some((hull, domain)), Some((to_hull, to_domain))) = (patch, &to_patch) {
        for mut writer in [
            to_hull.reader(hull, options, HS),
            to_domain.reader(domain, options, DS),
        ] {
            writer.body();
            writers.push(writer);
        }
    }
    writers.push(geometry_writer);

    let stereo = fragment_writer.stereo || writers.iter().any(|writer| writer.stereo);
    let mut modules = vec![fragment];
    modules.extend(writers.iter().map(|writer| writer.module));
    check_bindings(&modules)?;
    let Resources {
        textures,
        blocks,
        array_blocks,
        buffers,
    } = resources(&modules, stereo, false)?;
    let shared = Shared {
        options,
        textures: &textures,
        blocks: &blocks,
        array_blocks: &array_blocks,
        passes_eye,
        eye_location: to_fragment.outputs.len(),
    };

    let after_vertex = match &to_patch {
        Some((to_hull, _)) => to_hull,
        None => &to_geometry,
    };
    let mut source = String::new();
    for writer in writers {
        let stage = writer.module.stage;
        match (stage, &to_patch) {
            (Stage::Vertex, _) => {
                write_vertex(&mut source, &writer, (after_vertex, &rights), &shared)?;
                write_fragment(&mut source, &fragment_writer, &to_fragment, &shared);
            }
            (Stage::Hull, Some((from, to))) => {
                write_hull(&mut source, &writer, from, to, &shared)?;
            }
            (Stage::Domain, Some((_, from))) => {
                write_domain(
                    &mut source,
                    &writer,
                    from,
                    &to_geometry,
                    geometry.layout,
                    &shared,
                )?;
            }
            (Stage::Geometry, _) => {
                let from = (&to_geometry, rights.as_slice());
                write_geometry(&mut source, &writer, from, &to_fragment, &shared)?;
            }
            _ => return Err(unsupported("stages in an unexpected order")),
        }
    }

    let others = modules.iter().skip(2);
    Ok(Linked {
        source,
        fragment_uniforms: shared.loose(fragment),
        vertex_uniforms: shared.loose(vertex),
        other_uniforms: others.map(|module| shared.loose(module)).collect(),
        textures,
        blocks,
        array_blocks,
        buffers,
    })
}

// The hull may use one fixed camera to choose shared tessellation factors.
// A changing or out-of-bounds index cannot provide shared patch data.
fn shared_camera(module: &Module, multiview: bool) -> bool {
    let mut shared = true;
    for mut statement in module.body.iter().cloned() {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::StereoPositionAt(eye)) = &expr.kind {
                shared &= multiview
                    && module.stage == Stage::Hull
                    && eye.ty == Type::new(Scalar::Int, 1)
                    && matches!(&eye.kind, ExprKind::Literal(bits) if matches!(bits.as_slice(), [0 | 1]));
            }
        });
    }
    shared
}

// All stages of the linked program share a uniform namespace.
fn check_bindings(modules: &[&Module]) -> Result<()> {
    let mut uniforms = BTreeMap::new();
    let mut samplers = BTreeMap::new();
    for stage in modules {
        for field in &stage.uniforms {
            if let Some(previous) = uniforms.insert(uniform_name(field), field)
                && previous != field
            {
                return Err(unsupported(format!("conflicting uniform {}", field.name)));
            }
        }
        for texture in &stage.textures {
            if let Some(previous) = samplers.insert(&texture.name, texture)
                && previous != texture
            {
                return Err(unsupported(format!("conflicting sampler {}", texture.name)));
            }
        }
    }
    Ok(())
}

/// The values that one stage passes to the next.
struct Interface {
    prefix: &'static str,
    outputs: Vec<Varying>,
    inputs: Vec<super::LinkedInput>,
    /// Components of each input as declared, or zero if nothing writes it.
    widths: Vec<u8>,
}

impl Interface {
    fn new(from: &Module, to: &Module, prefix: &'static str) -> Result<Self> {
        let (outputs, inputs) = link(&from.outputs, &to.inputs)?;
        if outputs.len() > MAX_LOCATIONS {
            return Err(unsupported("many values between stages"));
        }
        let width = |(location, input): &super::LinkedInput| match location {
            Some(_) => input.ty.width,
            None => 0,
        };
        Ok(Self {
            prefix,
            widths: inputs.iter().map(width).collect(),
            outputs,
            inputs,
        })
    }

    /// A writer for the stage that gets these values.
    fn reader<'a>(
        &'a self,
        module: &'a Module,
        options: Options,
        writes: &'static str,
    ) -> Writer<'a> {
        let mut writer = Writer::new(module, options, &self.widths);
        writer.reads = self.prefix;
        writer.writes = writes;
        writer
    }

    fn declare_outputs(&self, out: &mut String, shared: &Shared, array: &str) {
        for (location, output) in self.outputs.iter().enumerate() {
            let name = format!("{}{array}", passed(self.prefix, output));
            shared.varying(out, "out", location, output, &name);
        }
    }

    /// Declares inputs that have a value for each vertex. `rights` is for those
    /// that come once for each eye.
    fn declare_inputs(&self, out: &mut String, shared: &Shared, rights: &[Option<usize>]) {
        for (location, input) in &self.inputs {
            let Some(location) = *location else {
                continue;
            };
            let mut declare = |prefix, location| {
                let name = format!("{}[]", passed(prefix, input));
                shared.varying(out, "in", location, input, &name);
            };
            match right_location(rights, location) {
                Some(right) => {
                    declare(LEFT, location);
                    declare(RIGHT, right);
                }
                None => declare(self.prefix, location),
            }
        }
    }
}

/// For each output of the vertex stage, where the right eye's version goes if
/// there are two. The left one's keeps the place of the original.
fn right_locations(by_eye: &[bool]) -> Vec<Option<usize>> {
    let mut next = by_eye.len();
    let mut place = |by_eye: &bool| {
        by_eye.then(|| {
            next += 1;
            next - 1
        })
    };
    by_eye.iter().map(&mut place).collect()
}

fn right_location(rights: &[Option<usize>], location: usize) -> Option<usize> {
    rights.get(location).copied().flatten()
}

fn main(out: &mut String, body: &str) {
    line(out, format_args!("void main()\n{{\n{body}}}"));
}

fn write_vertex(
    out: &mut String,
    writer: &Writer,
    (to, rights): (&Interface, &[Option<usize>]),
    shared: &Shared,
) -> Result<()> {
    out.push_str("#ifdef VERTEX\n");
    // The two-view vertex declaration is needed even with a tessellation pair.
    let views = shared.options.multiview;
    let extension = if views { MULTIVIEW } else { "" };
    Shared::start(out, writer.module, "310", extension);
    if views {
        out.push_str("layout(num_views = 2) in;\n");
    }
    for input in &writer.module.inputs {
        let (ty, name) = (type_name(input.ty), attribute(input));
        line(out, format_args!("in highp {ty} {name};"));
    }
    let mut rest = Vec::new();
    for (location, output) in to.outputs.iter().enumerate() {
        let right = right_location(rights, location);
        let prefix = if right.is_some() { LEFT } else { VS };
        shared.varying(out, "out", location, output, &passed(prefix, output));
        rest.extend(right.map(|right| (right, output)));
    }
    if to.outputs.len() + rest.len() > MAX_LOCATIONS {
        return Err(unsupported("many values between stages"));
    }
    for (location, output) in &rest {
        shared.varying(out, "out", *location, output, &passed(RIGHT, output));
    }
    if writer.by_eye.is_empty() {
        writer.declarations(out, shared);
        main(out, &writer.body);
        out.push_str("\n#endif\n");
        return Ok(());
    }

    out.push_str("int bf_view;\n");
    for (_, output) in &rest {
        let (ty, name) = (type_name(output.ty), passed(super::HELD, output));
        line(out, format_args!("{ty} {name};"));
    }
    writer.declarations(out, shared);
    line(out, format_args!("void bf_run()\n{{\n{}}}", writer.body));
    let mut runs = String::new();
    for (view, prefix) in [LEFT, RIGHT].iter().enumerate() {
        line(
            &mut runs,
            format_args!("    bf_view = {view};\n    bf_run();"),
        );
        for (_, output) in &rest {
            let (to, from) = (passed(prefix, output), passed(super::HELD, output));
            line(&mut runs, format_args!("    {to} = {from};"));
        }
    }
    main(out, &runs);
    out.push_str("\n#endif\n");
    Ok(())
}

fn write_fragment(out: &mut String, writer: &Writer, from: &Interface, shared: &Shared) {
    out.push_str("#ifdef FRAGMENT\n");
    Shared::start(out, writer.module, "310", "");
    for (location, input) in &from.inputs {
        match location {
            Some(location) => {
                shared.varying(out, "in", *location, input, &passed(GS, input));
            }
            None => declare_missing(out, input, GS),
        }
    }
    shared.eye(out, "in");
    declare_targets(out, writer.module);
    writer.declarations(out, shared);
    main(out, &writer.body);
    out.push_str("\n#endif\n");
}

fn write_hull(
    out: &mut String,
    writer: &Writer,
    from: &Interface,
    to: &Interface,
    shared: &Shared,
) -> Result<()> {
    let Layout::Hull { factors } = writer.module.layout else {
        return Err(unsupported("a hull program without factors"));
    };
    let mut copies = String::new();
    for (index, output) in to.outputs.iter().enumerate() {
        let value = writer.vertex_input(index, "gl_InvocationID");
        let name = passed(HS, output);
        line(
            &mut copies,
            format_args!("    {name}[gl_InvocationID] = {value};"),
        );
    }
    out.push_str("#ifdef HULL\n");
    Shared::start(out, writer.module, "310", TESSELLATION);
    out.push_str("layout(vertices = 3) out;\n");
    from.declare_inputs(out, shared, &[]);
    to.declare_outputs(out, shared, "[]");
    writer.declarations(out, shared);
    let rows = factors.iter().map(|(row, _)| row + 1).max().unwrap_or(1);
    line(out, format_args!("vec4 bf_patch[{rows}];"));
    let mut body = format!("{copies}    if (gl_InvocationID == 0) {{\n{}", writer.body);
    let levels = ["Outer[0]", "Outer[1]", "Outer[2]", "Inner[0]"];
    for (level, (row, component)) in levels.iter().zip(factors) {
        let component = swizzle_text(&[component]);
        line(
            &mut body,
            format_args!("    gl_TessLevel{level} = bf_patch[{row}]{component};"),
        );
    }
    body.push_str("    }\n");
    main(out, &body);
    out.push_str("\n#endif\n");
    Ok(())
}

fn write_domain(
    out: &mut String,
    writer: &Writer,
    from: &Interface,
    to: &Interface,
    geometry: Layout,
    shared: &Shared,
) -> Result<()> {
    let Layout::Domain { spacing } = writer.module.layout else {
        return Err(unsupported("a domain program without a spacing"));
    };
    let spacing = match spacing {
        Spacing::Equal => "equal",
        Spacing::FractionalOdd => "fractional_odd",
        Spacing::FractionalEven => "fractional_even",
    };
    // A point-consuming geometry stage needs one invocation per evaluated
    // vertex instead of one per tessellated triangle.
    let mode = match geometry {
        Layout::Geometry {
            input: Primitive::Triangle,
            ..
        } => "",
        Layout::Geometry {
            input: Primitive::Point,
            ..
        } => ", point_mode",
        _ => return Err(unsupported("geometry input after triangular tessellation")),
    };
    out.push_str("#ifdef DOMAIN\n");
    Shared::start(out, writer.module, "310", TESSELLATION);
    // Only clockwise triangles get here, and OpenGL calls them the opposite.
    line(
        out,
        format_args!("layout(triangles, {spacing}_spacing, ccw{mode}) in;"),
    );
    from.declare_inputs(out, shared, &[]);
    to.declare_outputs(out, shared, "");
    writer.declarations(out, shared);
    main(out, &writer.body);
    out.push_str("\n#endif\n");
    Ok(())
}

fn write_geometry(
    out: &mut String,
    writer: &Writer,
    (from, rights): (&Interface, &[Option<usize>]),
    to: &Interface,
    shared: &Shared,
) -> Result<()> {
    let Layout::Geometry {
        input,
        output,
        max_vertices,
        invocations,
    } = writer.module.layout
    else {
        return Err(unsupported("a geometry program without its primitives"));
    };
    let multiview = shared.options.multiview;
    let views = if multiview { 2 } else { 1 };
    if !(1..=MAX_INVOCATIONS / views).contains(&invocations) {
        return Err(unsupported("geometry invocation count"));
    }
    let widths = to.outputs.iter().map(|output| u32::from(output.ty.width));
    // The position, the layer and the eye.
    let own = 4 + u32::from(multiview) + u32::from(shared.passes_eye);
    let components = widths.sum::<u32>() + own;
    if !(1..=MAX_VERTICES).contains(&max_vertices)
        || max_vertices.saturating_mul(components) > MAX_TOTAL_COMPONENTS
        || to.outputs.len() + usize::from(shared.passes_eye) > MAX_LOCATIONS
    {
        return Err(unsupported(format!(
            "{max_vertices} vertices of {components} numbers from a geometry shader"
        )));
    }
    let input = match input {
        Primitive::Point => "points",
        Primitive::Line => "lines",
        Primitive::Triangle => "triangles",
        Primitive::LineAdjacency => "lines_adjacency",
        Primitive::TriangleAdjacency => "triangles_adjacency",
    };
    let output = match output {
        Topology::Points => "points",
        Topology::LineStrip => "line_strip",
        Topology::TriangleStrip => "triangle_strip",
    };
    let runs = match invocations * views {
        1 => String::new(),
        count => format!(", invocations = {count}"),
    };
    out.push_str("#ifdef GEOMETRY\n");
    Shared::start(out, writer.module, "320", "");
    if multiview {
        out.push_str("// BundleFairy: layered stereo geometry\n");
    }
    line(out, format_args!("layout({input}{runs}) in;"));
    line(
        out,
        format_args!("layout({output}, max_vertices = {max_vertices}) out;"),
    );
    from.declare_inputs(out, shared, rights);
    to.declare_outputs(out, shared, "");
    shared.eye(out, "out");
    // Both mono and multiview programs use the same eye selector.
    out.push_str("int bf_targetEye;\n");
    for output in &to.outputs {
        let (ty, name) = (type_name(output.ty), passed(super::HELD, output));
        line(out, format_args!("{ty} {name};"));
    }
    writer.declarations(out, shared);
    let start = if multiview {
        "    bf_targetEye = gl_InvocationID & 1;\n"
    } else {
        "    bf_targetEye = 0;\n"
    };
    main(out, &format!("{start}{}", writer.body));
    out.push_str("\n#endif\n");
    Ok(())
}

impl Writer<'_> {
    /// Reads what the stage before gave one vertex.
    pub(super) fn vertex_input(&self, index: usize, vertex: &str) -> String {
        let Some(input) = self.module.inputs.get(index) else {
            return String::new();
        };
        if self.linked_widths.get(index) == Some(&0) {
            return literal_text(input.ty.scalar, &vec![0; input.ty.width.into()]);
        }
        let narrow = self.narrow(index, input);
        let named = |prefix| format!("{}[{vertex}]", passed(prefix, input));
        if self.by_eye.get(index) == Some(&true) {
            let (left, right) = (named(LEFT), named(RIGHT));
            return format!("(bf_targetEye == 0 ? {left} : {right}){narrow}");
        }
        format!("{}{narrow}", named(self.reads))
    }

    /// Outputs are undefined after each vertex, so all have to be written.
    pub(super) fn emit(&self) -> String {
        let mut text = String::new();
        for output in &self.module.outputs {
            let (to, from) = (passed(GS, output), passed(super::HELD, output));
            line(&mut text, format_args!("    {to} = {from};"));
        }
        if self.passes_eye {
            text.push_str("    bf_Eye = bf_targetEye;\n");
        }
        text.push_str(match self.module.is_direct3d_position {
            true => TO_OPENGL,
            false => "    gl_Position = bf_position;\n",
        });
        // Adreno can fail to link when the layer write and EmitVertex are
        // wrapped in a helper. Keep them inline at every emission.
        if self.options.multiview {
            text.push_str("    gl_Layer = bf_targetEye;\n");
        }
        text.push_str("    EmitVertex();\n");
        text
    }
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::Unsupported(what.into())
}
