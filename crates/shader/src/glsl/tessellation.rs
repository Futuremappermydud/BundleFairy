//! A pass-through triangle control patch, followed by the original domain
//! program. The geometry shader receives the evaluated vertices, not the
//! source mesh corners used by the three-stage geometry path.

use super::*;
use crate::ir::{Geometry, Tessellation};
use crate::sm5::{InputPrimitive, Stage, TessOutput, TessPartitioning};

pub(super) const VERTEX_OUT: &str = "bf_control";
const HULL_OUT: &str = "bf_patch";
const DOMAIN_OUT: &str = "bf_domain";

/// Link the five stages of a triangular tessellated geometry pass.
pub fn write_tessellated_geometry(
    vertex: &Module,
    tessellation: &Tessellation,
    geometry: &Geometry,
    fragment: &Module,
    options: Options,
) -> Result<Linked> {
    if tessellation.hull.stage != Stage::Hull
        || tessellation.domain.stage != Stage::Domain
        || tessellation.hull.outputs.len() != 4
        || tessellation
            .hull
            .outputs
            .iter()
            .any(|v| v.ty != Type::new(Scalar::Float, 1))
        || tessellation.output != TessOutput::TriangleCw
    {
        return Err(Error::Unsupported(
            "tessellation patch layout or topology".into(),
        ));
    }
    geometry::link(vertex, Some(tessellation), geometry, fragment, options)
}

pub(super) struct Writers<'a> {
    pub hull: Writer<'a>,
    pub domain: Writer<'a>,
    spacing: &'static str,
}

impl<'a> Writers<'a> {
    pub fn new(vertex: &Writer, tessellation: &'a Tessellation, options: Options) -> Result<Self> {
        let hull = geometry::writer(
            vertex.module,
            &tessellation.hull,
            options,
            Some(VERTEX_OUT),
            Some("bf_factor"),
            None,
        )?;
        // The hull's four scalar outputs are patch constants. Its separate
        // control-point outputs exactly preserve the original vertex payload.
        let domain = geometry::writer(
            vertex.module,
            &tessellation.domain,
            options,
            Some(HULL_OUT),
            Some(DOMAIN_OUT),
            None,
        )?;
        // Both eyes share these patch results. Only the geometry stage and
        // its downstream fragment program can depend on a particular eye.
        if [vertex, &hull, &domain].iter().any(|w| w.eye) {
            return Err(Error::Unsupported(
                "view-dependent tessellation patch".into(),
            ));
        }
        let spacing = match tessellation.partitioning {
            TessPartitioning::Integer => "equal_spacing",
            TessPartitioning::FractionalOdd => "fractional_odd_spacing",
            _ => return Err(Error::Unsupported("tessellation partitioning".into())),
        };
        Ok(Self {
            hull,
            domain,
            spacing,
        })
    }

    pub fn stages(
        &self,
        vs: &mut String,
        out: &mut String,
        vertex: &Writer,
        input: InputPrimitive,
        shared: &Shared,
    ) {
        // Positions stay in the source coordinate system until GS EmitVertex.
        interface(vs, vertex.module, "out", VERTEX_OUT, "");
        program(vs, vertex, shared, "main");

        out.push_str("\n#ifdef HULL\n");
        shared.header(out, self.hull.module);
        out.push_str("layout(vertices = 3) out;\n");
        interface(out, vertex.module, "in", VERTEX_OUT, "[]");
        interface(out, vertex.module, "out", HULL_OUT, "[]");
        out.push_str("float bf_factor0, bf_factor1, bf_factor2, bf_factor3;\n");
        program(out, &self.hull, shared, "bf_levels");
        out.push_str("void main()\n{\n    gl_out[gl_InvocationID].gl_Position = gl_in[gl_InvocationID].gl_Position;\n");
        for i in 0..vertex.module.outputs.len() {
            line(
                out,
                format_args!(
                    "    {HULL_OUT}{i}[gl_InvocationID] = {VERTEX_OUT}{i}[gl_InvocationID];"
                ),
            );
        }
        // Only invocation zero owns the patch levels. Run the original
        // control flow in a helper so its returns cannot skip the final copy.
        out.push_str("    if (gl_InvocationID == 0) {\n        bf_levels();\n");
        for i in 0..3 {
            line(
                out,
                format_args!("        gl_TessLevelOuter[{i}] = bf_factor{i};"),
            );
        }
        out.push_str("        gl_TessLevelInner[0] = bf_factor3;\n    }\n}\n#endif\n");

        out.push_str("\n#ifdef DOMAIN\n");
        shared.header(out, self.domain.module);
        // The D3D clockwise layout corresponds to GLES counterclockwise
        // after the final clip-space Y reflection.
        // A point-consuming GS needs one invocation per evaluated
        // vertex, even when the original hull declares triangle winding.
        let mode = if input == InputPrimitive::Point {
            ", point_mode"
        } else {
            ""
        };
        line(
            out,
            format_args!("layout(triangles, {}, ccw{mode}) in;", self.spacing),
        );
        interface(out, vertex.module, "in", HULL_OUT, "[]");
        interface(out, self.domain.module, "out", DOMAIN_OUT, "");
        program(out, &self.domain, shared, "main");
        out.push_str("#endif\n");
    }
}

fn program(out: &mut String, writer: &Writer, shared: &Shared, name: &str) {
    writer.declarations(out, shared, None);
    if writer.converts {
        out.push_str(TO_DIRECT3D);
    }
    line(out, format_args!("void {name}()\n{{"));
    writer.locals(out);
    out.push_str(&writer.body);
    out.push_str("}\n");
}

fn interface(out: &mut String, producer: &Module, direction: &str, prefix: &str, array: &str) {
    for (i, v) in producer.outputs.iter().enumerate() {
        let ty = type_name(v.ty);
        // Use the same explicit interpolation on both sides of every
        // integer patch interface, including instance IDs on Adreno.
        let flat = if v.ty.scalar == Scalar::Float {
            ""
        } else {
            "flat "
        };
        line(
            out,
            format_args!("layout(location = {i}) {flat}{direction} highp {ty} {prefix}{i}{array};"),
        );
    }
}

pub(super) fn domain_inputs(out: &mut String, domain: &Module) {
    interface(out, domain, "in", DOMAIN_OUT, "[]");
}
