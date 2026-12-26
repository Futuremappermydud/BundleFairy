use super::*;
use crate::sm5::{InputPrimitive, OutputTopology};
use Instruction::Declaration as Declare;
use RegisterFile::{Input, Output, Temp};

fn io(name: &str, register: u32) -> SignatureElement {
    SignatureElement {
        name: name.into(),
        index: 0,
        system: if name == "SV_POSITION" {
            SignatureSemantic::Position
        } else {
            SignatureSemantic::None
        },
        component: ComponentType::Float,
        register: Some(register),
        mask: ComponentMask::ALL,
        usage: ComponentMask::NONE,
        stream: 0,
        precision: MinPrecision::Default,
    }
}

fn shader(
    stage: Stage,
    inputs: Vec<SignatureElement>,
    outputs: Vec<SignatureElement>,
    instructions: Vec<Instruction>,
) -> Vec<u8> {
    let stream = instructions
        .iter()
        .any(|i| matches!(i, Declare(Declaration::Stream(_))));
    let code = Program {
        stage,
        major: if stream { 5 } else { 4 },
        minor: 0,
        instructions,
    };
    let sig = |elements, layout| Signature { elements, layout }.encode().unwrap();
    dxbc::build(&[
        Chunk {
            tag: *b"ISGN",
            data: &sig(inputs, SignatureLayout::Basic),
        },
        Chunk {
            tag: if stream { *b"OSG5" } else { *b"OSGN" },
            data: &sig(
                outputs,
                if stream {
                    SignatureLayout::Stream
                } else {
                    SignatureLayout::Basic
                },
            ),
        },
        Chunk {
            tag: if stream { *b"SHEX" } else { *b"SHDR" },
            data: &code.encode().unwrap(),
        },
    ])
    .unwrap()
}

fn stage(container: &[u8]) -> StageInput<'_> {
    StageInput {
        container,
        ..StageInput::default()
    }
}

fn geometry(primitive: InputPrimitive, body: Vec<Instruction>) -> Vec<u8> {
    let mut instructions = vec![
        Declare(Declaration::GsInputPrimitive(primitive)),
        Declare(Declaration::GsOutputTopology(OutputTopology::TriangleStrip)),
        Declare(Declaration::GsMaxOutputVertices(3)),
    ];
    instructions.extend(body);
    instructions.push(operation(Opcode::Ret, vec![]));
    shader(
        Stage::Geometry,
        vec![io("TEXCOORD", 0), io("SV_POSITION", 1)],
        vec![io("SV_POSITION", 0)],
        instructions,
    )
}

#[test]
fn relative_corner_is_an_integer_and_emit_stays_inside_the_loop() {
    let mut corner = all(Input, &[0, 1]);
    let OperandKind::Register { indices, .. } = &mut corner.kind else {
        unreachable!()
    };
    indices[0] = Index::Relative {
        base: Box::new(one(Temp, &[0], Component::X)),
        offset: Some(0),
    };
    let code = geometry(
        InputPrimitive::Triangle,
        vec![
            operation(Opcode::Mov, vec![to(Temp, 0), all(Input, &[2, 0])]),
            operation(Opcode::Loop, vec![]),
            operation(Opcode::Mov, vec![to(Output, 0), corner]),
            operation(Opcode::Emit, vec![]),
            operation(Opcode::Break, vec![]),
            operation(Opcode::Endloop, vec![]),
            operation(Opcode::Cut, vec![]),
        ],
    );
    let mut gs = lower_geometry(&stage(&code)).unwrap();
    assert_eq!((gs.max_vertices, gs.invocations), (3, 1));
    let mut relative = false;
    let mut fixed = false;
    for statement in &mut gs.module.body {
        statement.walk_mut(&mut |expr| match &expr.kind {
            ExprKind::Read(Place::GeometryInput {
                input: Some(0),
                corner,
            }) => {
                fixed |= **corner == Expr::int(2);
            }
            ExprKind::Read(Place::Temp {
                register: 0,
                int: true,
            }) => relative = true,
            _ => {}
        });
    }
    assert!(relative && fixed);
    assert!(matches!(
        gs.module.body.as_slice(),
        [
            ..,
            Statement::Loop,
            Statement::Assign {
                place: Place::Position,
                value: Expr {
                    kind: ExprKind::Read(Place::GeometryInput { input: None, .. }),
                    ..
                },
                ..
            },
            Statement::Emit,
            Statement::Break,
            Statement::EndLoop,
            Statement::Cut,
            Statement::Return,
        ]
    ));
}

fn stream(index: u32) -> Operand {
    operand(RegisterFile::Stream, &[index], Components::None)
}

#[test]
fn stream_zero_preserves_primitive_and_instance_ids_and_strip_boundaries() {
    let code = geometry(
        InputPrimitive::Point,
        vec![
            Declare(Declaration::Stream(stream(0))),
            Declare(Declaration::GsInstances(2)),
            operation(
                Opcode::Iadd,
                vec![
                    to(Temp, 0),
                    operand(RegisterFile::InputPrimitiveId, &[], Components::Scalar),
                    operand(RegisterFile::GsInstanceId, &[], Components::Scalar),
                ],
            ),
            operation(Opcode::Mov, vec![to(Output, 0), all(Input, &[0, 1])]),
            operation(Opcode::EmitStream, vec![stream(0)]),
            operation(Opcode::EmitthencutStream, vec![stream(0)]),
            operation(Opcode::CutStream, vec![stream(0)]),
        ],
    );
    let mut gs = lower_geometry(&stage(&code)).unwrap();
    assert_eq!((gs.input, gs.invocations), (InputPrimitive::Point, 2));
    let (mut primitive, mut instance) = (false, false);
    for statement in &mut gs.module.body {
        statement.walk_mut(&mut |expr| {
            primitive |= matches!(expr.kind, ExprKind::Read(Place::PrimitiveId));
            instance |= matches!(expr.kind, ExprKind::Read(Place::GsInstanceId));
        });
    }
    assert!(primitive && instance);
    assert!(gs.module.body.ends_with(&[
        Statement::Emit,
        Statement::Emit,
        Statement::Cut,
        Statement::Cut,
        Statement::Return,
    ]));
}

#[test]
fn rejects_unrepresentable_geometry_and_invalid_corner_indices() {
    for body in [
        vec![Declare(Declaration::Stream(stream(1)))],
        vec![
            Declare(Declaration::Stream(stream(0))),
            operation(Opcode::EmitStream, vec![stream(1)]),
        ],
        vec![operation(Opcode::CutStream, vec![stream(0)])],
        vec![Declare(Declaration::GsInstances(17))],
        vec![Declare(Declaration::GsMaxOutputVertices(2))],
        vec![operation(
            Opcode::Mov,
            vec![to(Output, 0), all(Input, &[1, 1])],
        )],
    ] {
        assert!(lower_geometry(&stage(&geometry(InputPrimitive::Point, body))).is_err());
    }
    assert!(lower_geometry(&stage(&geometry(InputPrimitive::LineAdjacency, vec![]))).is_err());
}

#[test]
fn link_checks_each_signature_and_lanes_written_by_the_producer() {
    let mut packed = io("TEXCOORD", 1);
    packed.mask = ComponentMask::from_bits(12);
    let mut read = packed.clone();
    read.usage = packed.mask;
    let vs = |output| shader(Stage::Vertex, vec![], vec![output], vec![]);
    let fs = |input| shader(Stage::Pixel, vec![input], vec![], vec![]);
    let gs = shader(
        Stage::Geometry,
        vec![read.clone()],
        vec![packed.clone()],
        vec![],
    );
    let link = |v: &[u8], f: &[u8]| check_geometry_link(&stage(v), &stage(&gs), &stage(f));
    assert!(link(&vs(packed.clone()), &fs(read.clone())).is_ok());
    assert!(link(&vs(io("COLOR", 1)), &fs(read.clone())).is_err());
    assert!(link(&vs(packed.clone()), &fs(io("TEXCOORD", 1))).is_err());
    packed.usage = ComponentMask::from_bits(8);
    assert!(link(&vs(packed), &fs(read)).is_err());
}
