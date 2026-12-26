//! Quest multiview rendering for D3D11 geometry programs.
//! A passthrough vertex stage forwards the original attributes. Each geometry
//! invocation evaluates the original vertex math for its own eye and corners.

use super::*;
use crate::ir::Geometry;
use crate::sm5::{InputPrimitive, OutputTopology, Stage};

/// Link a vertex, geometry and fragment program into Unity's single GLES string.
/// Positions stay in source clip space between the vertex and geometry modules.
pub fn write_geometry(
    vertex: &Module,
    geometry: &Geometry,
    fragment: &Module,
    options: Options,
) -> Result<Linked> {
    link(vertex, None, geometry, fragment, options)
}

pub(super) fn link(
    vertex: &Module,
    tessellation: Option<&crate::ir::Tessellation>,
    geometry: &Geometry,
    fragment: &Module,
    options: Options,
) -> Result<Linked> {
    if vertex.stage != Stage::Vertex
        || geometry.module.stage != Stage::Geometry
        || fragment.stage != Stage::Pixel
    {
        return Err(Error::Unsupported("invalid geometry stage sequence".into()));
    }
    if !matches!(
        geometry.input,
        InputPrimitive::Triangle | InputPrimitive::Point
    ) || geometry.output != OutputTopology::TriangleStrip
        || !(1..=16).contains(&geometry.invocations)
        || geometry.max_vertices == 0
    {
        return Err(Error::Unsupported(
            "unsupported geometry topology or limits".into(),
        ));
    }
    // All stages share a program namespace. VS and GS declarations also
    // share a single compilation unit after the vertex math moves.
    let mut uniforms = std::collections::BTreeMap::new();
    let mut samplers = std::collections::BTreeMap::new();
    for stage in [vertex, &geometry.module, fragment]
        .into_iter()
        .chain(tessellation.into_iter().flat_map(|t| [&t.hull, &t.domain]))
    {
        for u in &stage.uniforms {
            if let Some(old) = uniforms.insert(uniform_name(u), u)
                && old != u
            {
                return Err(Error::Unsupported(format!(
                    "conflicting uniform {}",
                    u.name
                )));
            }
        }
        for t in &stage.textures {
            if let Some(old) = samplers.insert(&t.name, t)
                && old != t
            {
                return Err(Error::Unsupported(format!(
                    "conflicting sampler {}",
                    t.name
                )));
            }
        }
    }
    write_stages(
        vertex,
        tessellation,
        Some(geometry),
        fragment,
        Options {
            es31: true,
            ..options
        },
    )
}

pub(super) fn writer<'a>(
    producer: &Module,
    consumer: &'a Module,
    options: Options,
    patch_input: Option<&'static str>,
    patch_output: Option<&'static str>,
) -> Result<Writer<'a>> {
    let mut writer = Writer::new(consumer, options, &[]);
    writer.patch_input = patch_input;
    writer.patch_output = patch_output;
    for input in &consumer.inputs {
        let mut matches = producer
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.name == input.name && o.index == input.index);
        let mismatch = || {
            Error::Unsupported(format!(
                "{:?} input {}{}",
                consumer.stage, input.name, input.index
            ))
        };
        let (index, output) = matches.next().ok_or_else(mismatch)?;
        if matches.next().is_some()
            || input.ty.scalar != output.ty.scalar
            || input.ty.width > output.ty.width
        {
            return Err(mismatch());
        }
        let suffix = match input.ty.width {
            width if width == output.ty.width => "",
            1 => ".x",
            2 => ".xy",
            3 => ".xyz",
            _ => return Err(mismatch()),
        };
        writer.geometry_inputs.push((index, suffix));
    }
    writer.body()?;
    Ok(writer)
}

fn corner_vertex(
    vs: &mut String,
    gs: &mut String,
    vertex: &Writer,
    writer: &Writer,
    shared: &Shared,
    count: usize,
) {
    let mut signals: Vec<_> = vertex
        .module
        .inputs
        .iter()
        .enumerate()
        .map(|(i, v)| (format!("bf_input{i}"), attribute(v), v.ty))
        .collect();
    for (used, name, builtin) in [
        (vertex.vertex_id, "bf_vertexID", "gl_VertexID"),
        (vertex.instance_id, "bf_instanceID", "gl_InstanceID"),
        (
            shared.options.multiview,
            "bf_geometryEye",
            "int(gl_ViewID_OVR)",
        ),
    ] {
        if used {
            signals.push((name.into(), builtin.into(), Type::new(Scalar::Int, 1)));
        }
    }
    for (i, (name, _, ty)) in signals.iter().enumerate() {
        let flat = if ty.scalar == Scalar::Float {
            ""
        } else {
            "flat "
        };
        let ty = type_name(*ty);
        line(
            vs,
            format_args!("layout(location = {i}) {flat}out highp {ty} {name};"),
        );
        line(
            gs,
            format_args!("layout(location = {i}) {flat}in highp {ty} {name}[];"),
        );
    }
    vs.push_str("void main()\n{\n    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);\n");
    for (name, input, _) in signals {
        line(vs, format_args!("    {name} = {input};"));
    }
    vs.push_str("}\n");

    vertex.declarations(gs, shared, None);
    if writer.stereo && !vertex.stereo {
        declare_stereo(gs);
    }
    writer.declarations(gs, shared, Some(vertex.module));
    if writer.converts || vertex.converts {
        gs.push_str(TO_DIRECT3D);
    }
    gs.push_str("int bf_targetEye;\n");
    line(gs, format_args!("vec4 bf_cornerPosition[{count}];"));
    for (i, v) in vertex.module.outputs.iter().enumerate() {
        line(
            gs,
            format_args!("{} bf_cornerOut{i}[{count}];", type_name(v.ty)),
        );
    }
    gs.push_str("void bf_vertex(int bf_corner)\n{\n");
    vertex.locals(gs);
    gs.push_str(&vertex.body);
    gs.push_str("}\n");
}

pub(super) fn stages(
    vs: &mut String,
    gs: &mut String,
    geometry: &Geometry,
    writer: &Writer,
    upstream: &Writer,
    outputs: &[Varying],
    shared: &Shared,
) -> Result<()> {
    let (primitive, count) = match geometry.input {
        InputPrimitive::Triangle => ("triangles", 3),
        InputPrimitive::Point => ("points", 1),
        _ => return Err(Error::Unsupported("geometry input primitive".into())),
    };
    let multiview = shared.options.multiview;
    // OVR multiview already runs the pipeline for each view. Keep the source
    // invocation count and SV_GSInstanceID independent of the view index.
    let invocations = geometry.invocations;
    gs.push_str("\n#ifdef GEOMETRY\n");
    shared.header(gs, writer.module);
    if upstream.is_vertex() && writer.module.blocks.is_empty() && !upstream.module.blocks.is_empty()
    {
        gs.push_str(INSTANCING_SIZE);
    }
    line(
        gs,
        format_args!("layout({primitive}, invocations = {invocations}) in;"),
    );
    line(
        gs,
        format_args!(
            "layout(triangle_strip, max_vertices = {}) out;",
            geometry.max_vertices
        ),
    );
    if upstream.is_vertex() {
        corner_vertex(vs, gs, upstream, writer, shared, count);
    } else {
        tessellation::domain_inputs(gs, upstream.module, multiview);
        writer.declarations(gs, shared, None);
        if writer.converts {
            gs.push_str(TO_DIRECT3D);
        }
        gs.push_str("int bf_targetEye;\n");
    }
    // EmitVertex invalidates real GLSL outputs. DXBC keeps its registers
    // across emits, including components that are only written once.
    gs.push_str("vec4 bf_position;\n");
    for (i, v) in outputs.iter().enumerate() {
        shared.varying(gs, "out", i, v);
        line(gs, format_args!("{} bf_output{i};", type_name(v.ty)));
    }
    shared.eye(gs, "out");
    gs.push_str("void bf_emit()\n{\n");
    for (i, v) in outputs.iter().enumerate() {
        line(gs, format_args!("    {} = bf_output{i};", passed(v)));
    }
    if shared.passes_eye {
        gs.push_str("    bf_Eye = bf_targetEye;\n");
    }
    if writer.module.is_direct3d_position {
        gs.push_str("    gl_Position = vec4(bf_position.x, -bf_position.y, bf_position.w - 2.0 * bf_position.z, bf_position.w);\n");
    } else {
        gs.push_str("    gl_Position = bf_position;\n");
    }
    // A mono target has no layer selector. OVR multiview supplies its own.
    // Adreno can reject the entire mono program even for a constant layer 0.
    gs.push_str("    EmitVertex();\n}\n");
    gs.push_str("void main()\n{\n");
    writer.locals(gs);
    // Read gl_ViewID_OVR in the vertex stage where it is available. All
    // corners of this primitive share the same view, including point input.
    let eye = match (multiview, upstream.is_vertex()) {
        (false, _) => "0",
        (true, true) => "bf_geometryEye[0]",
        (true, false) => "bf_domainEye[0]",
    };
    line(gs, format_args!("    bf_targetEye = {eye};"));
    if upstream.is_vertex() {
        for corner in 0..count {
            line(gs, format_args!("    bf_vertex({corner});"));
        }
    }
    gs.push_str(&writer.body);
    gs.push_str("}\n#endif\n");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR: Type = Type::new(Scalar::Float, 4);

    fn module(stage: Stage) -> Module {
        let uv = Varying {
            name: "TEXCOORD".into(),
            index: 0,
            ty: FOUR,
            flat: false,
            centroid: false,
        };
        Module {
            stage,
            inputs: vec![uv.clone()],
            outputs: vec![uv],
            uniforms: vec![Uniform {
                name: "_Tint".into(),
                scalar: Scalar::Float,
                columns: 4,
                is_matrix: false,
                array_size: 0,
            }],
            textures: vec![Texture {
                name: "_Surface".into(),
                shape: TextureShape::D2,
                shadow: false,
            }],
            blocks: vec![],
            buffers: vec![],
            immediates: vec![],
            indexable: vec![],
            body: vec![],
            uses_clip_space: true,
            is_direct3d_position: stage != Stage::Pixel,
        }
    }

    fn assign(place: Place, source: Place) -> Statement {
        Statement::Assign {
            place,
            components: vec![0, 1, 2, 3],
            value: Expr::read(source, FOUR),
        }
    }

    fn stages() -> (Module, Geometry, Module) {
        let int = |place| Expr::read(place, Type::new(Scalar::Int, 1));
        let mut vertex = module(Stage::Vertex);
        vertex.body = vec![
            Statement::Let(0, int(Place::VertexId)),
            Statement::Let(1, int(Place::InstanceId)),
            Statement::Let(2, int(Place::Eye)),
            assign(Place::Position, Place::Input(0)),
            assign(Place::Output(0), Place::Input(0)),
            Statement::Return,
        ];
        let mut gs = module(Stage::Geometry);
        gs.body = vec![
            Statement::Let(0, int(Place::PrimitiveId)),
            Statement::Let(1, int(Place::GsInstanceId)),
            assign(
                Place::Position,
                Place::GeometryInput {
                    input: None,
                    corner: Box::new(Expr::int(0)),
                },
            ),
            assign(
                Place::Output(0),
                Place::GeometryInput {
                    input: Some(0),
                    corner: Box::new(int(Place::Scratch(1))),
                },
            ),
            Statement::Emit,
            Statement::Emit,
            Statement::Emit,
            Statement::Cut,
            Statement::Return,
        ];
        let mut fragment = module(Stage::Pixel);
        fragment.body = vec![
            Statement::Let(0, int(Place::Eye)),
            assign(Place::Output(0), Place::Input(0)),
        ];
        let geometry = Geometry {
            module: gs,
            input: InputPrimitive::Triangle,
            output: OutputTopology::TriangleStrip,
            max_vertices: 3,
            invocations: 2,
        };
        (vertex, geometry, fragment)
    }

    #[test]
    fn geometry_preserves_ids_raw_positions_and_emit_boundaries() {
        let (vertex, geometry, fragment) = stages();
        let linked = write_geometry(
            &vertex,
            &geometry,
            &fragment,
            Options {
                es31: false,
                multiview: true,
            },
        )
        .unwrap();
        assert_eq!(linked.geometry_uniforms, geometry.module.uniforms);
        assert_eq!(linked.textures.len(), 1);
        let source = linked.source;
        assert_eq!(source.matches("#version 310 es").count(), 3);
        assert!(source.contains("layout(num_views = 2) in;"));
        assert!(source.contains("bf_vertexID = gl_VertexID;"));
        assert!(source.contains("bf_instanceID = gl_InstanceID;"));
        let (before_gs, gs) = source.split_once("#ifdef GEOMETRY").unwrap();
        assert!(before_gs.contains("layout(location = 3) flat out highp int bf_geometryEye;"));
        assert!(before_gs.contains("bf_geometryEye = int(gl_ViewID_OVR);"));
        assert!(gs.contains("layout(location = 3) flat in highp int bf_geometryEye[];"));
        assert_eq!(gs.matches("sampler2D _Surface;").count(), 1);
        assert_eq!(gs.matches("vec4 _Tint;").count(), 1);
        assert!(gs.contains("layout(triangles, invocations = 2) in;"));
        assert!(gs.contains("int bf_s1 = gl_InvocationID;"));
        assert!(gs.contains("gl_PrimitiveIDIn"));
        assert!(gs.contains("bf_targetEye = bf_geometryEye[0];"));
        assert!(gs.contains("bf_Eye = bf_targetEye;"));
        assert!(gs.contains("bf_cornerPosition[bf_corner] = bf_input0[bf_corner];"));
        assert!(gs.contains("bf_output0 = bf_cornerOut0[bf_s1];"));
        assert_eq!(gs.matches("bf_position.w - 2.0").count(), 1);
        assert!(!gs.contains("gl_Layer"));
        assert!(gs.contains("    EmitVertex();"));
        assert_eq!(gs.matches("bf_emit();").count(), 3);
        assert_eq!(gs.matches("EndPrimitive();").count(), 1);
        assert!(gs.contains("bf_vertex(2);"));
        assert!(!gs.contains("gl_ViewID_OVR"));
    }

    #[test]
    fn multiview_point_geometry_selects_one_eye_without_a_fragment_eye_input() {
        let (mut vertex, mut geometry, mut fragment) = stages();
        vertex.body = vec![
            assign(Place::Position, Place::Input(0)),
            assign(Place::Output(0), Place::Input(0)),
            Statement::Return,
        ];
        geometry.input = InputPrimitive::Point;
        geometry.invocations = 1;
        fragment.body.remove(0);
        let options = Options {
            es31: true,
            multiview: true,
        };
        let source = write_geometry(&vertex, &geometry, &fragment, options)
            .unwrap()
            .source;
        assert!(source.contains("layout(points, invocations = 1) in;"));
        assert!(source.contains("layout(location = 1) flat out highp int bf_geometryEye;"));
        assert!(source.contains("layout(location = 1) flat in highp int bf_geometryEye[];"));
        assert!(source.contains("bf_targetEye = bf_geometryEye[0];"));
        assert!(!source.contains("bf_Eye"));
        assert!(!source.contains("gl_Layer"));
    }

    #[test]
    fn mono_point_geometry_preserves_invocations_and_rejects_bad_links() {
        let (vertex, mut geometry, mut fragment) = stages();
        geometry.input = InputPrimitive::Point;
        geometry.invocations = 1;
        let options = Options {
            es31: true,
            multiview: false,
        };
        let result = write_geometry(&vertex, &geometry, &fragment, options).unwrap();
        assert!(
            result
                .source
                .contains("layout(points, invocations = 1) in;")
        );
        assert!(result.source.contains("bf_targetEye = 0;"));
        assert!(!result.source.contains("bf_geometryEye"));
        assert!(!result.source.contains("gl_ViewID_OVR"));
        assert!(!result.source.contains("gl_Layer"));
        assert!(!result.source.contains("bf_vertex(1);"));
        geometry.invocations = 17;
        assert!(write_geometry(&vertex, &geometry, &fragment, options).is_err());
        geometry.invocations = 1;
        geometry.module.inputs.clear();
        assert!(write_geometry(&vertex, &geometry, &fragment, options).is_err());
        geometry.module.inputs = vertex.outputs.clone();
        fragment.inputs.clear();
        fragment.textures.first_mut().unwrap().shape = TextureShape::Cube;
        assert!(write_geometry(&vertex, &geometry, &fragment, options).is_err());
    }

    #[test]
    fn tessellation_preserves_integer_interpolation_without_flattening_floats() {
        let mut domain = module(Stage::Domain);
        for scalar in [Scalar::Uint, Scalar::Int] {
            let mut field = domain.outputs[0].clone();
            field.ty = Type::new(scalar, 1);
            domain.outputs.push(field);
        }
        let mut source = String::new();
        tessellation::domain_inputs(&mut source, &domain, false);
        assert!(source.contains("layout(location = 0) in highp vec4 bf_domain0[];"));
        assert!(source.contains("layout(location = 1) flat in highp uint bf_domain1[];"));
        assert!(source.contains("layout(location = 2) flat in highp int bf_domain2[];"));
    }

    #[test]
    fn tessellation_forwards_the_view_through_the_patch_to_geometry() {
        use crate::ir::Tessellation;
        use crate::sm5::{TessOutput, TessPartitioning};
        let (mut vertex, mut geometry, fragment) = stages();
        vertex.body = vec![
            assign(Place::Position, Place::Input(0)),
            assign(Place::Output(0), Place::Input(0)),
            Statement::Return,
        ];
        let mut hull = module(Stage::Hull);
        hull.outputs.clear();
        for i in 0..4 {
            hull.outputs.push(Varying {
                name: "FACTOR".into(),
                index: i,
                ty: Type::new(Scalar::Float, 1),
                flat: false,
                centroid: false,
            });
            hull.body.push(Statement::Assign {
                place: Place::Output(i as usize),
                components: vec![0],
                value: Expr::float(i as f32 + 1.0),
            });
        }
        hull.body.push(Statement::Return);
        let mut domain = module(Stage::Domain);
        let corner = |input| Place::GeometryInput {
            input,
            corner: Box::new(Expr::int(2)),
        };
        domain.body = vec![
            Statement::Let(0, Expr::read(Place::TessCoord, Type::new(Scalar::Float, 3))),
            assign(Place::Position, corner(None)),
            assign(Place::Output(0), corner(Some(0))),
            Statement::Return,
        ];
        let mut patch = Tessellation {
            hull,
            domain,
            partitioning: TessPartitioning::Integer,
            output: TessOutput::TriangleCw,
        };
        let options = Options {
            es31: false,
            multiview: true,
        };
        let result =
            write_tessellated_geometry(&vertex, &patch, &geometry, &fragment, options).unwrap();
        assert_eq!(result.hull_uniforms, patch.hull.uniforms);
        assert_eq!(result.domain_uniforms, patch.domain.uniforms);
        let source = result.source;
        assert_eq!(source.matches("#version 310 es").count(), 5);
        assert_eq!(
            source
                .matches("GL_EXT_tessellation_shader : require")
                .count(),
            2
        );
        assert!(source.contains("layout(vertices = 3) out;"));
        assert!(source.contains("bf_patch0[gl_InvocationID] = bf_control0[gl_InvocationID];"));
        assert!(source.contains("if (gl_InvocationID == 0)"));
        assert!(source.contains("gl_TessLevelOuter[2] = bf_factor2;"));
        assert!(source.contains("gl_TessLevelInner[0] = bf_factor3;"));
        assert!(source.contains("layout(triangles, equal_spacing, ccw) in;"));
        assert!(source.contains("vec3 bf_s0 = gl_TessCoord;"));
        assert!(source.contains("bf_domain0 = bf_patch0[2];"));
        assert!(source.contains("bf_output0 = bf_domain0[bf_s1];"));
        assert!(source.contains("bf_position = gl_in[0].gl_Position;"));
        assert!(source.contains("bf_controlEye = int(gl_ViewID_OVR);"));
        assert!(source.contains("bf_patchEye[gl_InvocationID] = bf_controlEye[gl_InvocationID];"));
        assert!(source.contains("bf_domainEye = bf_patchEye[0];"));
        assert!(source.contains("layout(location = 1) flat in highp int bf_domainEye[];"));
        assert!(source.contains("bf_targetEye = bf_domainEye[0];"));
        assert!(source.contains("layout(triangles, invocations = 2) in;"));
        assert!(!source.contains("gl_Layer"));
        let mono = write_tessellated_geometry(
            &vertex,
            &patch,
            &geometry,
            &fragment,
            Options {
                multiview: false,
                ..options
            },
        )
        .unwrap();
        assert!(!mono.source.contains("gl_ViewID_OVR"));
        assert!(!mono.source.contains("bf_controlEye"));
        assert!(!mono.source.contains("bf_patchEye"));
        assert!(!mono.source.contains("bf_domainEye"));
        assert!(mono.source.contains("bf_targetEye = 0;"));
        assert!(!mono.source.contains("gl_Layer"));
        assert_eq!(source.matches("bf_position.w - 2.0").count(), 1);
        assert!(!source.contains("bf_vertex("));
        geometry.input = InputPrimitive::Line;
        assert!(
            write_tessellated_geometry(&vertex, &patch, &geometry, &fragment, options).is_err()
        );
        geometry.input = InputPrimitive::Point;
        patch.partitioning = TessPartitioning::FractionalOdd;
        let camera = |eye| {
            Statement::Let(
                2,
                Expr::read(
                    Place::StereoPositionAt(Box::new(eye)),
                    Type::new(Scalar::Float, 3),
                ),
            )
        };
        patch.hull.body.insert(0, camera(Expr::int(0)));
        let result =
            write_tessellated_geometry(&vertex, &patch, &geometry, &fragment, options).unwrap();
        assert_eq!(result.blocks, vec![None]);
        assert!(
            result
                .source
                .contains("layout(triangles, fractional_odd_spacing, ccw, point_mode) in;")
        );
        assert!(
            result
                .source
                .contains("layout(points, invocations = 2) in;")
        );
        assert!(result.source.contains("unity_StereoWorldSpaceCameraPos[0]"));
        for eye in [
            Expr::int(2),
            Expr::read(Place::Scratch(0), Type::new(Scalar::Int, 1)),
        ] {
            let mut invalid = patch.clone();
            invalid.hull.body.insert(0, camera(eye));
            assert!(
                write_tessellated_geometry(&vertex, &invalid, &geometry, &fragment, options)
                    .is_err()
            );
        }
        geometry.input = InputPrimitive::Triangle;
        patch.domain.outputs.clear();
        assert!(
            write_tessellated_geometry(&vertex, &patch, &geometry, &fragment, options).is_err()
        );
    }
}
