//! Passes with a geometry shader, whose stages stay apart.

use super::*;
use crate::sm5::{InputPrimitive, OutputTopology, TessPartitioning};

const X: ComponentMask = ComponentMask::from_bits(1);
const XY: ComponentMask = ComponentMask::from_bits(3);
const ZW: ComponentMask = ComponentMask::from_bits(12);

fn element(
    name: &str,
    index: u32,
    system: SignatureSemantic,
    register: Option<u32>,
    mask: ComponentMask,
) -> SignatureElement {
    let is_float = !matches!(system, SignatureSemantic::PrimitiveId);
    SignatureElement {
        name: name.into(),
        index,
        system,
        component: if is_float {
            ComponentType::Float
        } else {
            ComponentType::Uint
        },
        register,
        mask,
        usage: mask,
        stream: 0,
        precision: MinPrecision::Default,
    }
}

fn position() -> SignatureElement {
    let system = SignatureSemantic::Position;
    element("SV_Position", 0, system, Some(0), ComponentMask::ALL)
}

fn texcoord(index: u32, register: u32, mask: ComponentMask) -> SignatureElement {
    let system = SignatureSemantic::None;
    element("TEXCOORD", index, system, Some(register), mask)
}

/// What the stages pass on, unless a test needs something else.
fn plain() -> Vec<SignatureElement> {
    vec![position(), texcoord(0, 1, ComponentMask::ALL)]
}

fn container(
    stage: Stage,
    inputs: Vec<SignatureElement>,
    outputs: Vec<SignatureElement>,
    instructions: Vec<Instruction>,
) -> Vec<u8> {
    let encode = |layout, elements| Signature { layout, elements }.encode().unwrap();
    let (layout, tag) = match stage {
        Stage::Geometry => (SignatureLayout::Stream, *b"OSG5"),
        _ => (SignatureLayout::Basic, *b"OSGN"),
    };
    let program = Program {
        stage,
        major: 5,
        minor: 0,
        instructions,
    };
    dxbc::build(&[
        Chunk {
            tag: *b"ISGN",
            data: &encode(SignatureLayout::Basic, inputs),
        },
        Chunk {
            tag,
            data: &encode(layout, outputs),
        },
        Chunk {
            tag: *b"SHEX",
            data: &program.encode().unwrap(),
        },
    ])
    .unwrap()
}

fn declare(declaration: Declaration) -> Instruction {
    Instruction::Declaration(declaration)
}

fn stream(number: u32) -> Operand {
    operand(RegisterFile::Stream, &[number], Components::None)
}

fn geometry_with(
    inputs: Vec<SignatureElement>,
    outputs: Vec<SignatureElement>,
    code: Vec<Instruction>,
) -> Vec<u8> {
    let mut instructions = vec![
        declare(Declaration::GsInputPrimitive(InputPrimitive::Triangle)),
        declare(Declaration::Stream(stream(0))),
        declare(Declaration::GsOutputTopology(OutputTopology::TriangleStrip)),
        declare(Declaration::Output {
            register: to(RegisterFile::Output, 0),
            system: Some(SystemValue {
                system: System::Interpreted,
                name: SystemName::Position,
            }),
        }),
        declare(Declaration::GsMaxOutputVertices(3)),
    ];
    instructions.extend(code);
    instructions.push(operation(Opcode::Ret, vec![]));
    container(Stage::Geometry, inputs, outputs, instructions)
}

fn geometry(code: Vec<Instruction>) -> Vec<u8> {
    geometry_with(plain(), plain(), code)
}

fn emit() -> Instruction {
    operation(Opcode::EmitStream, vec![stream(0)])
}

/// Passes a triangle on as it is.
fn passthrough() -> Vec<Instruction> {
    let copy = |vertex, register| {
        let from = all(RegisterFile::Input, &[vertex, register]);
        operation(Opcode::Mov, vec![to(RegisterFile::Output, register), from])
    };
    let mut code: Vec<_> = (0..3)
        .flat_map(|vertex| [copy(vertex, 0), copy(vertex, 1), emit()])
        .collect();
    code.push(operation(Opcode::CutStream, vec![stream(0)]));
    code
}

fn input(container: &[u8]) -> StageInput<'_> {
    StageInput {
        container,
        ..StageInput::default()
    }
}

/// A vertex program that passes its input on and does nothing else.
fn simple_vertex(outputs: Vec<SignatureElement>) -> Vec<u8> {
    let from = || all(RegisterFile::Input, &[0]);
    let copy = |register| {
        operation(
            Opcode::Mov,
            vec![to(RegisterFile::Output, register), from()],
        )
    };
    let attribute = element(
        "POSITION",
        0,
        SignatureSemantic::None,
        Some(0),
        ComponentMask::ALL,
    );
    let code = vec![copy(0), copy(1), operation(Opcode::Ret, vec![])];
    container(Stage::Vertex, vec![attribute], outputs, code)
}

fn pipeline(geometry: &[u8]) -> bundle_fairy_core::Result<Pipeline> {
    lower_pipeline(&input(&simple_vertex(plain())), None, &input(geometry))
}

fn refusal<T: std::fmt::Debug>(result: bundle_fairy_core::Result<T>) -> String {
    match result {
        Err(Error::Unsupported(what)) => what,
        other => panic!("not refused: {other:?}"),
    }
}

/// The vertex and input of each read of another stage's output.
fn vertex_reads(module: &mut Module) -> Vec<(Expr, usize)> {
    let mut found = Vec::new();
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::VertexInput { vertex, input }) = &expr.kind {
                found.push((vertex.as_ref().clone(), *input));
            }
        });
    }
    found
}

#[test]
fn a_geometry_program_reads_vertices_and_emits_them() {
    let mut pipeline = pipeline(&geometry(passthrough())).unwrap();
    let names: Vec<_> = pipeline.vertex.outputs.iter().map(|o| &o.name).collect();
    assert_eq!(names, ["SV_POSITION", "TEXCOORD"]);
    let module = &mut pipeline.geometry;
    assert_eq!(
        module.layout,
        Layout::Geometry {
            input: Primitive::Triangle,
            output: Topology::TriangleStrip,
            max_vertices: 3,
        }
    );
    let count = |wanted: Statement| module.body.iter().filter(|s| **s == wanted).count();
    assert_eq!(count(Statement::Emit), 3);
    assert_eq!(count(Statement::EndPrimitive), 1);
    // The position is the pass's own only where the last stage writes it.
    assert_eq!(module.outputs.len(), 1);
    let expected: Vec<_> = (0..3)
        .flat_map(|vertex| [(Expr::int(vertex), 0), (Expr::int(vertex), 1)])
        .collect();
    assert_eq!(vertex_reads(module), expected);
}

#[test]
fn a_program_that_emits_and_cuts_at_once_does_both() {
    let copy = operation(
        Opcode::Mov,
        vec![
            to(RegisterFile::Output, 0),
            all(RegisterFile::Input, &[0, 0]),
        ],
    );
    for both in [
        operation(Opcode::EmitthencutStream, vec![stream(0)]),
        operation(Opcode::Emitthencut, vec![]),
    ] {
        let module = pipeline(&geometry(vec![copy.clone(), both]))
            .unwrap()
            .geometry;
        let end = [Statement::Emit, Statement::EndPrimitive, Statement::Return];
        assert!(module.body.ends_with(&end), "{:?}", module.body);
    }
}

#[test]
fn a_computed_vertex_stays_computed() {
    let mut from = all(RegisterFile::Input, &[0, 1]);
    if let OperandKind::Register { indices, .. } = &mut from.kind {
        indices[0] = Index::Relative {
            base: Box::new(one(RegisterFile::Temp, &[0], Component::X)),
            offset: Some(1),
        };
    }
    let primitive = element("SV_PrimitiveID", 0, SignatureSemantic::PrimitiveId, None, X);
    let mut inputs = plain();
    inputs.push(primitive);
    let id = operand(RegisterFile::InputPrimitiveId, &[], Components::Scalar);
    let number = operand(RegisterFile::Temp, &[0], Components::Mask(X));
    let code = vec![
        operation(Opcode::Mov, vec![number, id]),
        operation(Opcode::Mov, vec![to(RegisterFile::Output, 1), from]),
        emit(),
    ];
    let mut module = pipeline(&geometry_with(inputs, plain(), code))
        .unwrap()
        .geometry;
    // The number of the primitive is not something the vertex stage passes on.
    assert_eq!(module.inputs.len(), 2);
    let Some(Statement::Assign { value, .. }) = module.body.first() else {
        panic!("{:?}", module.body);
    };
    let reads_id = |expr: &Expr| expr.kind == ExprKind::Read(Place::PrimitiveId);
    assert!(reads_id(value), "{value:?}");
    let reads = vertex_reads(&mut module);
    let [(vertex, 1)] = reads.as_slice() else {
        panic!("{reads:?}");
    };
    // An index is an integer, wherever it was kept.
    let place = Place::Temp {
        register: 0,
        int: true,
    };
    let read = Expr::read(place, Type::new(Scalar::Int, 4)).swizzle(&[0]);
    assert_eq!(*vertex, Expr::binary(Binary::Add, read, Expr::int(1)));
}

#[test]
fn values_that_share_a_register_stay_apart() {
    let shared = || vec![position(), texcoord(0, 1, XY), texcoord(1, 1, ZW)];
    let code = vec![
        operation(
            Opcode::Mov,
            vec![
                to(RegisterFile::Output, 1),
                all(RegisterFile::Input, &[2, 1]),
            ],
        ),
        emit(),
    ];
    let geometry = geometry_with(shared(), shared(), code);
    let vertex = simple_vertex(shared());
    let mut module = lower_pipeline(&input(&vertex), None, &input(&geometry))
        .unwrap()
        .geometry;
    let two = Expr::int(2);
    let reads: Vec<_> = vertex_reads(&mut module).into_iter().collect();
    assert!(
        reads.contains(&(two.clone(), 1)) && reads.contains(&(two, 2)),
        "{reads:?}"
    );
}

#[test]
fn what_cannot_be_drawn_for_both_eyes_is_refused() {
    let with = |extra: Declaration| {
        let mut code = vec![declare(extra)];
        code.extend(passthrough());
        refusal(pipeline(&geometry(code)))
    };
    assert_eq!(
        with(Declaration::Stream(stream(1))),
        "several output streams"
    );
    assert_eq!(
        with(Declaration::GsInstances(2)),
        "geometry shader instances"
    );
    let system = SignatureSemantic::RenderTargetArrayIndex;
    let mut outputs = plain();
    outputs.push(element("SV_RenderTargetArrayIndex", 0, system, Some(2), X));
    let picks = geometry_with(plain(), outputs, passthrough());
    assert_eq!(refusal(pipeline(&picks)), "output RTINDEX");
    let other_stream = vec![operation(Opcode::EmitStream, vec![stream(1)])];
    let refused = refusal(pipeline(&geometry(other_stream)));
    assert_eq!(refused, "several output streams");
}

#[test]
fn other_primitives_are_refused() {
    let declared = |declaration| {
        let code = vec![declare(declaration)];
        refusal(pipeline(&geometry(code)))
    };
    let patch = Declaration::GsInputPrimitive(InputPrimitive::Patch(4));
    assert_eq!(declared(patch), "a geometry shader that reads patches");
    let list = Declaration::GsOutputTopology(OutputTopology::TriangleList);
    assert_eq!(declared(list), "trianglelist geometry shader output");
}

fn hull(phases: Vec<Instruction>) -> Vec<u8> {
    let mut code = vec![
        operation(Opcode::HsDecls, vec![]),
        declare(Declaration::InputControlPoints(3)),
        declare(Declaration::OutputControlPoints(3)),
        declare(Declaration::TessDomain(TessDomain::Tri)),
        declare(Declaration::TessPartitioning(
            TessPartitioning::FractionalOdd,
        )),
        declare(Declaration::TessOutput(TessOutput::TriangleCw)),
    ];
    code.extend(phases);
    container(Stage::Hull, plain(), plain(), code)
}

fn factor(register: u32, name: SystemName) -> Instruction {
    declare(Declaration::Output {
        register: operand(RegisterFile::Output, &[register], Components::Mask(X)),
        system: Some(SystemValue {
            system: System::Interpreted,
            name,
        }),
    })
}

/// Three instances of a phase write the edges, and another writes the inside.
fn phases() -> Vec<Instruction> {
    let relative = Operand {
        kind: OperandKind::Register {
            file: RegisterFile::Output,
            indices: vec![Index::Relative {
                base: Box::new(one(RegisterFile::Temp, &[0], Component::X)),
                offset: None,
            }],
        },
        ..operand(RegisterFile::Output, &[], Components::Mask(X))
    };
    let instance = operand(RegisterFile::ForkInstanceId, &[], Components::Scalar);
    let corner = || one(RegisterFile::InputControlPoint, &[1, 1], Component::X);
    let temp = operand(RegisterFile::Temp, &[0], Components::Mask(X));
    let inside = operand(RegisterFile::Output, &[3], Components::Mask(X));
    vec![
        operation(Opcode::HsForkPhase, vec![]),
        declare(Declaration::HsForkInstances(3)),
        factor(0, SystemName::FinalTriUeq0EdgeTessFactor),
        factor(1, SystemName::FinalTriVeq0EdgeTessFactor),
        factor(2, SystemName::FinalTriWeq0EdgeTessFactor),
        operation(Opcode::Mov, vec![temp, instance]),
        operation(Opcode::Mov, vec![relative, corner()]),
        operation(Opcode::Ret, vec![]),
        operation(Opcode::HsForkPhase, vec![]),
        factor(3, SystemName::FinalTriInsideTessFactor),
        operation(Opcode::Mov, vec![inside, corner()]),
        operation(Opcode::Ret, vec![]),
    ]
}

fn domain(code: Vec<Instruction>) -> Vec<u8> {
    let mut instructions = vec![
        declare(Declaration::InputControlPoints(3)),
        declare(Declaration::TessDomain(TessDomain::Tri)),
    ];
    instructions.extend(code);
    instructions.push(operation(Opcode::Ret, vec![]));
    container(Stage::Domain, plain(), plain(), instructions)
}

fn tessellated(hull: &[u8], domain: &[u8]) -> bundle_fairy_core::Result<Pipeline> {
    lower_pipeline(
        &input(&simple_vertex(plain())),
        Some((&input(hull), &input(domain))),
        &input(&geometry(passthrough())),
    )
}

#[test]
fn each_instance_of_a_hull_phase_writes_its_factor() {
    let (mut hull, domain) = tessellated(&hull(phases()), &domain(Vec::new()))
        .unwrap()
        .patch
        .unwrap();
    let factors = [(0, 0), (1, 0), (2, 0), (3, 0)];
    assert_eq!(hull.layout, Layout::Hull { factors });
    let spacing = Spacing::FractionalOdd;
    assert_eq!(domain.layout, Layout::Domain { spacing });
    assert_eq!(hull.inputs, hull.outputs);
    let instances: Vec<_> = hull
        .body
        .iter()
        .filter_map(|statement| match statement {
            Statement::Assign {
                place: Place::Temp { .. },
                value,
                ..
            } => Some(value.clone().bits(Scalar::Int)),
            _ => None,
        })
        .collect();
    assert_eq!(instances, [Expr::int(0), Expr::int(1), Expr::int(2)]);
    let rows = hull.body.iter().filter(|statement| {
        let place = match statement {
            Statement::Assign { place, .. } => place,
            _ => return false,
        };
        matches!(place, Place::Patch(_))
    });
    assert_eq!(rows.count(), 4);
    assert_eq!(vertex_reads(&mut hull), vec![(Expr::int(1), 1); 4]);
    // A phase ends, but the stage goes on.
    assert!(!hull.body.contains(&Statement::Return));
}

#[test]
fn hull_programs_that_do_more_are_refused() {
    let good = domain(Vec::new());
    let mut control = vec![operation(Opcode::HsControlPointPhase, vec![])];
    control.extend(phases());
    let refused = refusal(tessellated(&hull(control), &good));
    assert_eq!(refused, "a hull program that changes control points");
    // Without the last phase nothing says how to divide the inside.
    let refused = refusal(tessellated(&hull(phases()[..8].to_vec()), &good));
    assert_eq!(refused, "a hull program without all tessellation factors");
    let mut data = phases();
    data.insert(
        9,
        declare(Declaration::Output {
            register: to(RegisterFile::Output, 4),
            system: None,
        }),
    );
    let refused = refusal(tessellated(&hull(data), &good));
    assert_eq!(refused, "hull patch data");
    let mut early = phases();
    let test = one(RegisterFile::InputControlPoint, &[0, 1], Component::X);
    early.insert(10, operation(Opcode::Retc, vec![test]));
    let refused = refusal(tessellated(&hull(early), &good));
    assert_eq!(refused, "a hull phase that returns early");
}

#[test]
fn a_geometry_program_has_to_take_what_tessellation_makes() {
    let run = |primitive| {
        let mut code = vec![declare(Declaration::GsInputPrimitive(primitive))];
        code.extend(passthrough());
        let (hull, domain) = (hull(phases()), domain(Vec::new()));
        lower_pipeline(
            &input(&simple_vertex(plain())),
            Some((&input(&hull), &input(&domain))),
            &input(&geometry(code)),
        )
    };
    assert!(run(InputPrimitive::Triangle).is_ok());
    for other in [InputPrimitive::Point, InputPrimitive::Line] {
        assert_eq!(
            refusal(run(other)),
            "a geometry shader that does not take the triangles of its tessellation"
        );
    }
}

#[test]
fn a_domain_program_reads_its_point_in_the_triangle() {
    let code = vec![operation(
        Opcode::Mul,
        vec![
            to(RegisterFile::Output, 1),
            all(RegisterFile::InputControlPoint, &[2, 1]),
            one(RegisterFile::InputDomainPoint, &[], Component::Z),
        ],
    )];
    let pipeline = tessellated(&hull(phases()), &domain(code)).unwrap();
    let (_, mut domain) = pipeline.patch.unwrap();
    assert_eq!(vertex_reads(&mut domain), [(Expr::int(2), 1)]);
    let point = Expr::read(Place::DomainPoint, Type::new(Scalar::Float, 3));
    let Some(Statement::Assign { value, .. }) = domain.body.first() else {
        panic!("{:?}", domain.body);
    };
    let ExprKind::Binary(Binary::Multiply, _, weight) = &value.kind else {
        panic!("{value:?}");
    };
    assert_eq!(**weight, point.swizzle(&[2; 4]));
    let patch = vec![operation(
        Opcode::Mov,
        vec![
            to(RegisterFile::Output, 1),
            all(RegisterFile::InputPatchConstant, &[0]),
        ],
    )];
    let refused = refusal(tessellated(&hull(phases()), &super::stages::domain(patch)));
    assert_eq!(refused, "reading vpc operands");
}

/// The vertex stage of a pass, for the eye that multiview draws. The program
/// starts by projecting a position.
fn eye_vertex(code: Vec<Instruction>) -> Module {
    let bytes = vertex(code);
    let geometry = geometry(passthrough());
    let mut module = lower_pipeline(&described(&bytes), None, &input(&geometry))
        .unwrap()
        .vertex;
    multiview(&mut module, &NAMES, |_| false).unwrap();
    module
}

#[test]
fn only_what_depends_on_the_eye_is_worked_out_twice() {
    let world = || all(RegisterFile::Input, &[0]);
    let (temp, output) = (RegisterFile::Temp, RegisterFile::Output);
    let export = || operation(Opcode::Mov, vec![to(output, 1), all(temp, &[0])]);
    let module = eye_vertex(vec![operation(Opcode::Mov, vec![to(output, 1), world()])]);
    assert!(reads_eye(&module));
    assert_eq!(eye_outputs(&module), [true, false]);
    // `r0` held the position, but no longer does.
    let module = eye_vertex(vec![
        operation(Opcode::Mov, vec![to(temp, 0), world()]),
        export(),
    ]);
    assert_eq!(eye_outputs(&module), [true, false]);
    assert_eq!(eye_outputs(&eye_vertex(vec![export()])), [true, true]);
    // One component is enough.
    let part = operand(temp, &[0], Components::Mask(XY));
    let module = eye_vertex(vec![operation(Opcode::Mov, vec![part, world()]), export()]);
    assert_eq!(eye_outputs(&module), [true, true]);
}

#[test]
fn a_choice_by_eye_makes_the_result_depend_on_it() {
    let world = || all(RegisterFile::Input, &[0]);
    let (temp, output) = (RegisterFile::Temp, RegisterFile::Output);
    let copy = || operation(Opcode::Mov, vec![to(output, 1), world()]);
    let by = |file| one(file, &[0], Component::X);
    let end = || operation(Opcode::Endif, vec![]);
    let branch = |test| vec![copy(), operation(Opcode::If, vec![test]), copy(), end()];
    assert_eq!(eye_outputs(&eye_vertex(branch(by(temp)))), [true, true]);
    let same = eye_vertex(branch(by(RegisterFile::Input)));
    assert_eq!(eye_outputs(&same), [true, false]);
    // What one side of a branch leaves alone keeps its old value.
    let module = eye_vertex(vec![
        operation(Opcode::If, vec![by(RegisterFile::Input)]),
        operation(Opcode::Mov, vec![to(temp, 0), world()]),
        end(),
        operation(Opcode::Mov, vec![to(output, 1), all(temp, &[0])]),
    ]);
    assert_eq!(eye_outputs(&module), [true, true]);
    // The rest of the program only runs for one eye.
    let module = eye_vertex(vec![operation(Opcode::Retc, vec![by(temp)]), copy()]);
    assert_eq!(eye_outputs(&module), [true, true]);
    // Loops are not followed.
    let module = eye_vertex(vec![
        operation(Opcode::Loop, vec![]),
        operation(Opcode::Break, vec![]),
        operation(Opcode::Endloop, vec![]),
        copy(),
    ]);
    assert_eq!(eye_outputs(&module), [true, true]);
}

#[test]
fn a_program_that_is_the_same_for_both_eyes_is_run_once() {
    let bytes = simple_vertex(plain());
    let geometry = geometry(passthrough());
    let module = lower_pipeline(&input(&bytes), None, &input(&geometry)).unwrap();
    assert!(!reads_eye(&module.vertex));
    assert_eq!(eye_outputs(&module.vertex), [false, false]);
}

#[test]
fn stages_never_panic_on_damaged_input() {
    let good = [
        simple_vertex(plain()),
        hull(phases()),
        domain(Vec::new()),
        geometry(passthrough()),
    ];
    for damaged in 0..good.len() {
        for index in 0..good[damaged].len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut stages = good.clone();
                stages[damaged][index] ^= flip;
                let [vertex, hull, domain, geometry] = stages.each_ref().map(|s| input(s));
                let _ = lower_pipeline(&vertex, Some((&hull, &domain)), &geometry);
            }
        }
    }
}
