//! Whether the text draws the right thing is checked by `cargo xtask render
//! quest`. These check what a compiler or a picture would not show.

use super::*;
use crate::ir::{Binary, Expr, Place, Scalar, Statement, Texture, TextureShape, Type, Uniform};

const FLOAT4: Type = Type::new(Scalar::Float, 4);

fn varying(name: &str, width: u8) -> Varying {
    Varying {
        name: name.into(),
        index: 0,
        ty: Type::new(Scalar::Float, width),
        flat: false,
        centroid: false,
    }
}

fn passed_on() -> Vec<Varying> {
    vec![varying("SV_POSITION", 4), varying("TEXCOORD", 4)]
}

fn assign(place: Place, value: Expr) -> Statement {
    Statement::Assign {
        place,
        components: vec![0, 1, 2, 3],
        value,
    }
}

fn read(place: Place) -> Expr {
    Expr::read(place, FLOAT4)
}

fn vertex_input(vertex: i32, input: usize) -> Expr {
    let vertex = Box::new(Expr::int(vertex));
    read(Place::VertexInput { vertex, input })
}

fn vertex() -> Module {
    Module {
        inputs: vec![varying("POSITION", 4)],
        outputs: passed_on(),
        body: vec![
            assign(Place::Output(0), read(Place::Input(0))),
            assign(Place::Output(1), read(Place::Input(0))),
            Statement::Return,
        ],
        ..Module::new(Stage::Vertex)
    }
}

/// A vertex program that projects its position for the eye being drawn.
fn eye_vertex() -> Module {
    let mut module = vertex();
    let eye = Expr::read(Place::Eye, Type::new(Scalar::Int, 1));
    let row = Box::new(Expr::binary(Binary::Multiply, eye, Expr::int(4)));
    let name = "unity_StereoMatrixVP";
    module.body[0] = assign(Place::Output(0), read(Place::StereoMatrix { name, row }));
    module
}

fn geometry() -> Module {
    let vertices = (0..3).flat_map(|vertex| {
        [
            assign(Place::Position, vertex_input(vertex, 0)),
            assign(Place::Output(0), vertex_input(vertex, 1)),
            Statement::Emit,
        ]
    });
    let end = [Statement::EndPrimitive, Statement::Return];
    Module {
        layout: Layout::Geometry {
            input: Primitive::Triangle,
            output: Topology::TriangleStrip,
            max_vertices: 3,
            invocations: 1,
        },
        inputs: passed_on(),
        outputs: vec![varying("TEXCOORD", 4)],
        body: vertices.chain(end).collect(),
        ..Module::new(Stage::Geometry)
    }
}

fn patch() -> (Module, Module) {
    let row = |row| Place::Patch(Box::new(Expr::int(row)));
    let factor = |number| Statement::Assign {
        place: row(number),
        components: vec![0],
        value: Expr::float(number as f32 + 2.0),
    };
    let hull = Module {
        layout: Layout::Hull {
            factors: [(0, 0), (1, 0), (2, 0), (3, 0)],
        },
        inputs: passed_on(),
        outputs: passed_on(),
        body: (0..4).map(factor).collect(),
        ..Module::new(Stage::Hull)
    };
    let domain = Module {
        layout: Layout::Domain {
            spacing: Spacing::FractionalOdd,
        },
        inputs: passed_on(),
        outputs: passed_on(),
        body: vec![
            assign(Place::Output(0), vertex_input(0, 0)),
            assign(Place::Output(1), vertex_input(2, 1)),
            Statement::Return,
        ],
        ..Module::new(Stage::Domain)
    };
    (hull, domain)
}

fn fragment() -> Module {
    Module {
        inputs: vec![varying("TEXCOORD", 4)],
        outputs: vec![varying("SV_TARGET", 4)],
        body: vec![
            assign(Place::Output(0), read(Place::Input(0))),
            Statement::Return,
        ],
        ..Module::new(Stage::Pixel)
    }
}

fn plain() -> Pipeline {
    Pipeline {
        vertex: vertex(),
        patch: None,
        geometry: geometry(),
    }
}

fn tessellated() -> Pipeline {
    Pipeline {
        patch: Some(patch()),
        ..plain()
    }
}

fn both_eyes(pipeline: &Pipeline) -> String {
    let linked = write_pipeline(pipeline, &fragment(), true).unwrap();
    linked.source
}

fn refusal(pipeline: &Pipeline) -> String {
    match write_pipeline(pipeline, &fragment(), true) {
        Err(Error::Unsupported(what)) => what,
        other => panic!("not refused: {other:?}"),
    }
}

/// The text of one stage.
fn section<'a>(source: &'a str, stage: &str) -> &'a str {
    let start = format!("#ifdef {stage}\n");
    let (_, rest) = source.split_once(&start).unwrap();
    // Extensions have their own `#ifdef`, but no empty line before its end.
    rest.split_once("\n\n#endif\n").unwrap().0
}

/// The statements of `main`.
fn main_of<'a>(source: &'a str, stage: &str) -> &'a str {
    let (_, main) = section(source, stage)
        .split_once("void main()\n{\n")
        .unwrap();
    main
}

#[test]
fn each_stage_has_a_section_and_a_version() {
    let source = both_eyes(&tessellated());
    for (stage, version) in [
        ("VERTEX", 310),
        ("FRAGMENT", 310),
        ("HULL", 310),
        ("DOMAIN", 310),
        ("GEOMETRY", 320),
    ] {
        let start = format!("#version {version} es\n");
        assert!(section(&source, stage).starts_with(&start), "{source}");
    }
    let source = both_eyes(&plain());
    assert!(!source.contains("#ifdef HULL"), "{source}");
    assert!(!source.contains("#ifdef DOMAIN"), "{source}");
}

#[test]
fn the_geometry_stage_runs_once_for_each_eye() {
    let source = both_eyes(&plain());
    let geometry = section(&source, "GEOMETRY");
    assert!(geometry.contains("layout(triangles, invocations = 2) in;\n"));
    assert!(geometry.contains("layout(triangle_strip, max_vertices = 3) out;\n"));
    let main = main_of(&source, "GEOMETRY");
    // Some drivers cannot read this later on.
    assert!(
        main.starts_with("    bf_targetEye = gl_InvocationID & 1;\n"),
        "{main}"
    );
    assert_eq!(source.matches("gl_InvocationID").count(), 1);
    // The layer is forgotten with every vertex.
    let parts: Vec<&str> = main.split("    EmitVertex();\n").collect();
    let [vertices @ .., end] = parts.as_slice() else {
        panic!("{main}");
    };
    assert_eq!(vertices.len(), 3);
    for vertex in vertices {
        assert!(vertex.ends_with("    gl_Layer = bf_targetEye;\n"));
        assert_eq!(vertex.matches("gl_Layer").count(), 1);
        assert_eq!(
            vertex.matches("    gl_Position = bf_position;\n").count(),
            1
        );
    }
    assert!(!end.contains("gl_Layer"), "{end}");
    assert!(end.starts_with("    EndPrimitive();\n"), "{end}");
}

#[test]
fn one_eye_needs_neither_layers_nor_extensions() {
    let source = write_pipeline(&plain(), &fragment(), false).unwrap().source;
    assert!(source.contains("layout(triangles) in;\n"), "{source}");
    assert!(section(&source, "GEOMETRY").contains("int bf_targetEye;"));
    for word in [
        "gl_Layer",
        "invocations",
        "multiview",
        "num_views",
        "bf_view",
    ] {
        assert!(!source.contains(word), "{word}: {source}");
    }
}

fn points(pipeline: &mut Pipeline, invocations: u32) {
    pipeline.geometry.layout = Layout::Geometry {
        input: Primitive::Point,
        output: Topology::TriangleStrip,
        max_vertices: 3,
        invocations,
    };
    let int = |place| Expr::read(place, Type::new(Scalar::Int, 1));
    // The colour is set just once and must survive all three emissions.
    pipeline.geometry.body = vec![
        Statement::Let(0, int(Place::PrimitiveId)),
        Statement::Let(1, int(Place::GsInstanceId)),
        Statement::Let(2, int(Place::Eye)),
        assign(Place::Output(0), vertex_input(0, 1)),
        assign(Place::Position, vertex_input(0, 0)),
        Statement::Emit,
        Statement::Emit,
        Statement::Emit,
        Statement::EndPrimitive,
        Statement::Return,
    ];
}

#[test]
fn stereo_preserves_authored_geometry_ids_and_persistent_outputs() {
    for mut pipeline in [plain(), tessellated()] {
        points(&mut pipeline, 2);
        let source = both_eyes(&pipeline);
        let gs = section(&source, "GEOMETRY");
        assert!(gs.contains("layout(points, invocations = 4) in;"));
        assert!(gs.contains("int bf_s0 = gl_PrimitiveIDIn;"));
        assert!(gs.contains("int bf_s1 = (gl_InvocationID >> 1);"));
        assert!(gs.contains("int bf_s2 = bf_targetEye;"));
        assert_eq!(gs.matches("bf_out_TEXCOORD0 = ").count(), 1);
        assert_eq!(gs.matches("gs_TEXCOORD0 = bf_out_TEXCOORD0;").count(), 3);
        assert_eq!(
            gs.matches("gl_Layer = bf_targetEye;\n    EmitVertex();")
                .count(),
            3
        );
        assert!(!source.contains("bf_Eye"));
        let mono = write_pipeline(&pipeline, &fragment(), false)
            .unwrap()
            .source;
        let gs = section(&mono, "GEOMETRY");
        assert!(gs.contains("layout(points, invocations = 2) in;"));
        assert!(gs.contains("int bf_s1 = gl_InvocationID;"));
        assert_eq!(gs.matches("gs_TEXCOORD0 = bf_out_TEXCOORD0;").count(), 3);
        assert!(!gs.contains("gl_Layer"));
        points(&mut pipeline, 16);
        assert!(both_eyes(&pipeline).contains("layout(points, invocations = 32) in;"));
        for bad in [0, 17, u32::MAX] {
            points(&mut pipeline, bad);
            assert_eq!(refusal(&pipeline), "geometry invocation count");
        }
    }
}

#[test]
fn tessellation_for_points_uses_one_shared_camera_for_lod() {
    let camera = |eye| {
        Statement::Let(
            0,
            Expr::read(
                Place::StereoPositionAt(Box::new(eye)),
                Type::new(Scalar::Float, 3),
            ),
        )
    };
    for fixed in [0, 1] {
        let mut pipeline = tessellated();
        points(&mut pipeline, 1);
        pipeline
            .patch
            .as_mut()
            .unwrap()
            .0
            .body
            .push(camera(Expr::int(fixed)));
        let linked = write_pipeline(&pipeline, &fragment(), true).unwrap();
        assert_eq!(linked.blocks, [None]);
        assert!(
            section(&linked.source, "HULL")
                .contains(&format!("unity_StereoWorldSpaceCameraPos[{fixed}]"))
        );
        assert!(
            section(&linked.source, "DOMAIN")
                .contains("layout(triangles, fractional_odd_spacing, ccw, point_mode) in;")
        );
        assert!(
            section(&linked.source, "GEOMETRY").contains("layout(points, invocations = 2) in;")
        );
    }
    for eye in [
        Expr::int(2),
        Expr::read(Place::Scratch(0), Type::new(Scalar::Int, 1)),
    ] {
        let mut pipeline = tessellated();
        pipeline.patch.as_mut().unwrap().0.body.push(camera(eye));
        assert_eq!(refusal(&pipeline), "tessellation that depends on the eye");
    }
    let mut pipeline = tessellated();
    if let Layout::Geometry { input, .. } = &mut pipeline.geometry.layout {
        *input = Primitive::Line;
    }
    assert_eq!(
        refusal(&pipeline),
        "geometry input after triangular tessellation"
    );
}

#[test]
fn packed_arrays_are_shared_across_patch_and_geometry_stages() {
    let mut pipeline = tessellated();
    let array = Uniform {
        name: "_Data".into(),
        scalar: Scalar::Float,
        columns: 4,
        array_size: 1025,
        is_matrix: false,
    };
    for module in pipeline.modules() {
        module.uniforms.push(array.clone());
    }
    let linked = write_pipeline(&pipeline, &fragment(), true).unwrap();
    assert_eq!(linked.array_blocks.len(), 1);
    assert_eq!(linked.array_blocks[0].members, [array]);
    assert!(linked.vertex_uniforms.is_empty());
    assert_eq!(linked.other_uniforms.len(), 3);
    assert!(linked.other_uniforms.iter().all(Vec::is_empty));
    assert_eq!(
        linked
            .source
            .matches("UNITY_UNIFORM vec4 _Data[1025];")
            .count(),
        4
    );
    assert!(!section(&linked.source, "FRAGMENT").contains("bf_UniformArrays"));
    pipeline.geometry.uniforms[0].columns = 1;
    assert_eq!(refusal(&pipeline), "conflicting uniform _Data");
}

#[test]
fn tessellation_preserves_integer_interpolation() {
    let mut pipeline = tessellated();
    for (scalar, ty) in [(Scalar::Int, "int"), (Scalar::Uint, "uint")] {
        let name = ty.to_ascii_uppercase();
        let field = Varying {
            ty: Type::new(scalar, 1),
            ..varying(&name, 1)
        };
        pipeline
            .patch
            .as_mut()
            .unwrap()
            .1
            .outputs
            .push(field.clone());
        pipeline.geometry.inputs.push(field);
        let source = both_eyes(&pipeline);
        assert!(section(&source, "DOMAIN").contains(&format!("flat out highp {ty} ds_{name}0;")));
        assert!(
            section(&source, "GEOMETRY").contains(&format!("flat in highp {ty} ds_{name}0[];"))
        );
        assert!(
            section(&source, "GEOMETRY")
                .contains("layout(location = 0) in highp vec4 ds_SV_POSITION0[];")
        );
    }
}

#[test]
fn only_the_vertex_stage_declares_views_even_with_tessellation() {
    let views = "#extension GL_OVR_multiview2 : require\n";
    for pipeline in [plain(), tessellated()] {
        let source = both_eyes(&pipeline);
        let vertex = section(&source, "VERTEX");
        assert!(vertex.contains(views) && vertex.contains("layout(num_views = 2) in;\n"));
        assert_eq!(source.matches("multiview").count(), 1);
        assert_eq!(source.matches("num_views").count(), 1);
        // The eye comes from the geometry stage in any case.
        assert!(!source.contains("gl_ViewID_OVR"));
        let mono = write_pipeline(&pipeline, &fragment(), false)
            .unwrap()
            .source;
        assert!(!mono.contains("num_views") && !mono.contains("multiview"));
    }
}

#[test]
fn stages_are_linked_by_name_and_location() {
    let source = both_eyes(&tessellated());
    let has = |stage, text: &str| {
        assert!(section(&source, stage).contains(text), "{text}: {source}");
    };
    for (location, name) in ["SV_POSITION0", "TEXCOORD0"].iter().enumerate() {
        let at = format!("layout(location = {location}) ");
        has("VERTEX", &format!("{at}out highp vec4 vs_{name};"));
        has("HULL", &format!("{at}in highp vec4 vs_{name}[];"));
        has("HULL", &format!("{at}out highp vec4 hs_{name}[];"));
        has("DOMAIN", &format!("{at}in highp vec4 hs_{name}[];"));
        has("DOMAIN", &format!("{at}out highp vec4 ds_{name};"));
        has("GEOMETRY", &format!("{at}in highp vec4 ds_{name}[];"));
    }
    has(
        "GEOMETRY",
        "layout(location = 0) out highp vec4 gs_TEXCOORD0;",
    );
    has(
        "FRAGMENT",
        "layout(location = 0) in highp vec4 gs_TEXCOORD0;",
    );
    has("FRAGMENT", "SV_Target0 = gs_TEXCOORD0;");
    assert!(both_eyes(&plain()).contains("in highp vec4 vs_TEXCOORD0[];"));
}

#[test]
fn a_hull_stage_passes_its_vertices_and_divides_the_patch() {
    let source = both_eyes(&tessellated());
    let hull = section(&source, "HULL");
    assert!(hull.contains("layout(vertices = 3) out;\n"), "{hull}");
    let main = main_of(&source, "HULL");
    let (copies, factors) = main
        .split_once("    if (gl_InvocationID == 0) {\n")
        .unwrap();
    for name in ["SV_POSITION0", "TEXCOORD0"] {
        let copy = format!("    hs_{name}[gl_InvocationID] = vs_{name}[gl_InvocationID];\n");
        assert!(copies.contains(&copy), "{copies}");
    }
    for level in [
        "gl_TessLevelOuter[0] = bf_patch[0].x;",
        "gl_TessLevelOuter[1] = bf_patch[1].x;",
        "gl_TessLevelOuter[2] = bf_patch[2].x;",
        "gl_TessLevelInner[0] = bf_patch[3].x;",
    ] {
        assert!(factors.contains(level), "{factors}");
    }
    // Direct3D's clockwise is OpenGL's counter-clockwise.
    let layout = "layout(triangles, fractional_odd_spacing, ccw) in;\n";
    assert!(section(&source, "DOMAIN").contains(layout), "{source}");
}

#[test]
fn a_vertex_stage_works_out_both_eyes_where_they_differ() {
    let pipeline = Pipeline {
        vertex: eye_vertex(),
        ..plain()
    };
    let source = both_eyes(&pipeline);
    let vertex = section(&source, "VERTEX");
    for text in [
        "layout(location = 0) out highp vec4 vs_left_SV_POSITION0;",
        "layout(location = 1) out highp vec4 vs_TEXCOORD0;",
        "layout(location = 2) out highp vec4 vs_right_SV_POSITION0;",
        "bf_out_SV_POSITION0 = hlslcc_mtx4x4unity_StereoMatrixVP[(bf_view * 4)];",
    ] {
        assert!(vertex.contains(text), "{text}: {vertex}");
    }
    assert_eq!(
        main_of(&source, "VERTEX").trim_end(),
        "    bf_view = 0;\n    bf_run();\n    vs_left_SV_POSITION0 = bf_out_SV_POSITION0;\n    \
         bf_view = 1;\n    bf_run();\n    vs_right_SV_POSITION0 = bf_out_SV_POSITION0;\n}"
    );
    let pick =
        "bf_position = (bf_targetEye == 0 ? vs_left_SV_POSITION0[2] : vs_right_SV_POSITION0[2]);";
    assert!(section(&source, "GEOMETRY").contains(pick), "{source}");
    // A program that is the same for both eyes runs once.
    let source = both_eyes(&plain());
    assert!(
        !source.contains("bf_run") && !source.contains("vs_left"),
        "{source}"
    );
}

#[test]
fn what_runs_before_the_eye_is_known_cannot_depend_on_it() {
    let refused = "tessellation that depends on the eye";
    let pipeline = Pipeline {
        vertex: eye_vertex(),
        ..tessellated()
    };
    assert_eq!(refusal(&pipeline), refused);
    let mut pipeline = tessellated();
    let camera = Expr::read(Place::StereoPosition, Type::new(Scalar::Float, 3));
    if let Some((hull, _)) = &mut pipeline.patch {
        hull.body.push(Statement::Let(0, camera));
    }
    assert_eq!(refusal(&pipeline), refused);
}

#[test]
fn every_vertex_is_converted_to_the_clip_space_of_opengl() {
    let mut pipeline = plain();
    pipeline.geometry.is_direct3d_position = true;
    let source = both_eyes(&pipeline);
    let convert = "    gl_Position = vec4(bf_position.x, -bf_position.y, \
                   bf_position.w - 2.0 * bf_position.z, bf_position.w);\n    \
                   gl_Layer = bf_targetEye;\n    EmitVertex();\n";
    let main = main_of(&source, "GEOMETRY");
    assert_eq!(main.matches(convert).count(), 3, "{main}");
    assert_eq!(source.matches("gl_Position").count(), 3, "{source}");
}

#[test]
fn a_pixel_stage_gets_the_eye_with_every_vertex() {
    let mut pixel = fragment();
    let eye = Expr::read(Place::Eye, Type::new(Scalar::Int, 1));
    let value = eye.convert(Scalar::Float).splat(4);
    pixel.body[0] = assign(Place::Output(0), value);
    let source = write_pipeline(&plain(), &pixel, true).unwrap().source;
    let main = main_of(&source, "GEOMETRY");
    assert_eq!(
        main.matches("    bf_Eye = bf_targetEye;\n").count(),
        3,
        "{main}"
    );
    let out = "layout(location = 1) flat out highp int bf_Eye;\n";
    assert!(section(&source, "GEOMETRY").contains(out), "{source}");
    let input = "layout(location = 1) flat in highp int bf_Eye;\n";
    assert!(section(&source, "FRAGMENT").contains(input), "{source}");
}

#[test]
fn values_that_only_one_stage_knows() {
    let mut pipeline = plain();
    // The geometry stage reads a colour that nothing writes.
    pipeline.geometry.inputs[1].name = "COLOR".into();
    let source = both_eyes(&pipeline);
    let geometry = section(&source, "GEOMETRY");
    assert!(
        geometry.contains("bf_out_TEXCOORD0 = vec4(0.0);"),
        "{geometry}"
    );
    assert!(!geometry.contains("COLOR"), "{geometry}");

    // It reads less than there is.
    let mut pipeline = plain();
    pipeline.geometry.inputs[1].ty.width = 2;
    pipeline.geometry.outputs[0].ty.width = 2;
    let narrow = Type::new(Scalar::Float, 2);
    for statement in &mut pipeline.geometry.body {
        if let Statement::Assign {
            place: Place::Output(0),
            components,
            value,
        } = statement
        {
            components.truncate(2);
            value.ty = narrow;
        }
    }
    let mut pixel = fragment();
    pixel.inputs[0].ty = narrow;
    pixel.body[0] = assign(
        Place::Output(0),
        Expr::read(Place::Input(0), narrow).swizzle(&[0, 1, 0, 1]),
    );
    let source = write_pipeline(&pipeline, &pixel, true).unwrap().source;
    assert!(
        source.contains("bf_out_TEXCOORD0 = vs_TEXCOORD0[1].xy;"),
        "{source}"
    );

    // It reads more than there is.
    let mut pipeline = plain();
    pipeline.vertex.outputs[1].ty.width = 2;
    assert_eq!(refusal(&pipeline), "stages disagree about TEXCOORD");
}

#[test]
fn more_than_opengl_es_guarantees_is_refused() {
    let with_vertices = |count, outputs| {
        let mut pipeline = plain();
        if let Layout::Geometry { max_vertices, .. } = &mut pipeline.geometry.layout {
            *max_vertices = count;
        }
        let more = (1..outputs).map(|index| Varying {
            index,
            ..varying("TEXCOORD", 4)
        });
        pipeline.geometry.outputs.extend(more);
        write_pipeline(&pipeline, &fragment(), true)
    };
    // Each vertex has a position and a layer as well.
    assert!(with_vertices(113, 1).is_ok());
    for (vertices, outputs) in [(114, 1), (257, 1), (1, 17)] {
        let result = with_vertices(vertices, outputs);
        let refused = matches!(result, Err(Error::Unsupported(_)));
        assert!(refused, "{vertices} vertices with {outputs} values");
    }
    // Doubling a value counts as well.
    let mut pipeline = Pipeline {
        vertex: eye_vertex(),
        ..plain()
    };
    let more = (1..16).map(|index| Varying {
        index,
        ..varying("TEXCOORD", 4)
    });
    pipeline.vertex.outputs.extend(more.take(14));
    let refused = matches!(
        write_pipeline(&pipeline, &fragment(), true),
        Err(Error::Unsupported(_))
    );
    assert!(refused);
}

#[test]
fn every_stage_lists_what_it_needs() {
    let uniform = |name: &str| Uniform {
        name: name.into(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: false,
        array_size: 0,
    };
    let texture = |name: &str| Texture {
        name: name.into(),
        shape: TextureShape::D2,
        shadow: false,
    };
    let mut pipeline = tessellated();
    pipeline.geometry.uniforms.push(uniform("_Height"));
    pipeline.geometry.textures.push(texture("_Wind"));
    if let Some((hull, _)) = &mut pipeline.patch {
        hull.uniforms.push(uniform("_Factor"));
    }
    let mut pixel = fragment();
    pixel.textures.push(texture("_MainTex"));
    let linked = write_pipeline(&pipeline, &pixel, true).unwrap();
    let names = |uniforms: &Vec<Uniform>| -> Vec<String> {
        uniforms
            .iter()
            .map(|uniform| uniform.name.clone())
            .collect()
    };
    let others: Vec<_> = linked.other_uniforms.iter().map(names).collect();
    let none: Vec<String> = Vec::new();
    assert_eq!(
        others,
        [vec!["_Factor".into()], none, vec!["_Height".into()]]
    );
    let textures: Vec<_> = linked.textures.iter().map(|item| &item.name).collect();
    assert_eq!(textures, ["_MainTex", "_Wind"]);
    let wind = "UNITY_LOCATION(1) uniform highp sampler2D _Wind;\n";
    assert!(section(&linked.source, "GEOMETRY").contains(wind));
}
