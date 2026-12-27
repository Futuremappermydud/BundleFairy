use super::*;
use crate::sm5::{Declaration as D, Opcode as O, RegisterFile as R, TessPartitioning};
use Instruction::Declaration as Declare;

fn output(slot: u32) -> Operand {
    operand(
        R::Output,
        &[slot],
        Components::Mask(ComponentMask::from_bits(1)),
    )
}

fn hull() -> Vec<Instruction> {
    let factor = |slot, name| {
        Declare(D::Output {
            register: output(slot),
            system: Some(SystemValue {
                system: System::Interpreted,
                name,
            }),
        })
    };
    let mut edge = output(0);
    edge.kind = OperandKind::Register {
        file: R::Output,
        indices: vec![Index::Relative {
            base: Box::new(one(R::Temp, &[0], Component::X)),
            offset: Some(0),
        }],
    };
    let level = one(R::ConstantBuffer, &[0, 2], Component::Y);
    vec![
        operation(O::HsDecls, vec![]),
        Declare(D::InputControlPoints(3)),
        Declare(D::OutputControlPoints(3)),
        Declare(D::TessDomain(TessDomain::Tri)),
        Declare(D::TessPartitioning(TessPartitioning::Integer)),
        Declare(D::TessOutput(TessOutput::TriangleCw)),
        operation(O::HsForkPhase, vec![]),
        Declare(D::HsForkInstances(3)),
        Declare(D::Input {
            register: operand(R::ForkInstanceId, &[], Components::None),
            interpolation: None,
            system: None,
        }),
        factor(0, SystemName::FinalTriUeq0EdgeTessFactor),
        factor(1, SystemName::FinalTriVeq0EdgeTessFactor),
        factor(2, SystemName::FinalTriWeq0EdgeTessFactor),
        Declare(D::IndexRange {
            register: output(0),
            count: 3,
        }),
        operation(
            O::Mov,
            vec![
                operand(R::Temp, &[0], Components::Mask(ComponentMask::from_bits(1))),
                one(R::ForkInstanceId, &[], Component::X),
            ],
        ),
        operation(O::Mov, vec![edge, level.clone()]),
        operation(O::Ret, vec![]),
        operation(O::HsForkPhase, vec![]),
        factor(3, SystemName::FinalTriInsideTessFactor),
        operation(O::Mov, vec![output(3), level]),
        operation(O::Ret, vec![]),
    ]
}

fn domain() -> Vec<Instruction> {
    let point = |i| all(R::InputControlPoint, &[i, 0]);
    let coord = |c| one(R::InputDomainPoint, &[], c);
    vec![
        Declare(D::InputControlPoints(3)),
        Declare(D::TessDomain(TessDomain::Tri)),
        operation(O::Mul, vec![to(R::Temp, 0), point(0), coord(Component::X)]),
        operation(
            O::Mad,
            vec![
                to(R::Temp, 0),
                point(1),
                coord(Component::Y),
                all(R::Temp, &[0]),
            ],
        ),
        operation(
            O::Mad,
            vec![
                to(R::Output, 0),
                point(2),
                coord(Component::Z),
                all(R::Temp, &[0]),
            ],
        ),
        operation(O::Ret, vec![]),
    ]
}

fn stage(kind: Stage, instructions: Vec<Instruction>) -> Vec<u8> {
    let program = Program {
        stage: kind,
        major: 5,
        minor: 0,
        instructions,
    }
    .encode()
    .unwrap();
    let input = signature(&[("SV_POSITION", SignatureSemantic::Position)]);
    let mut result = Signature::decode(*b"ISGN", &input).unwrap();
    result.elements[0].usage = ComponentMask::NONE;
    let output = result.encode().unwrap();
    let input = if kind == Stage::Vertex {
        signature(&[("POSITION", SignatureSemantic::None)])
    } else {
        input
    };
    let mut patches = Vec::new();
    for index in 0..4 {
        let outer = index < 3;
        patches.push(SignatureElement {
            name: if outer {
                "SV_TessFactor"
            } else {
                "SV_InsideTessFactor"
            }
            .into(),
            index: if outer { index } else { 0 },
            system: if outer {
                SignatureSemantic::TriEdgeTessFactor
            } else {
                SignatureSemantic::TriInsideTessFactor
            },
            component: ComponentType::Float,
            register: Some(index),
            mask: ComponentMask::from_bits(1),
            usage: if kind == Stage::Hull {
                ComponentMask::from_bits(14)
            } else {
                ComponentMask::NONE
            },
            stream: 0,
            precision: MinPrecision::Default,
        });
    }
    let patch = Signature {
        layout: SignatureLayout::Basic,
        elements: patches,
    }
    .encode()
    .unwrap();
    let mut chunks = vec![
        Chunk {
            tag: *b"ISGN",
            data: &input,
        },
        Chunk {
            tag: *b"OSGN",
            data: &output,
        },
        Chunk {
            tag: *b"SHEX",
            data: &program,
        },
    ];
    if matches!(kind, Stage::Hull | Stage::Domain) {
        chunks.push(Chunk {
            tag: *b"PCSG",
            data: &patch,
        });
    }
    dxbc::build(&chunks).unwrap()
}

fn lower_patch(hs: Vec<Instruction>, ds: Vec<Instruction>) -> bundle_fairy_core::Result<Pipeline> {
    let input = |container| StageInput {
        container,
        ..Default::default()
    };
    let code = stage(Stage::Hull, hs);
    let mut header = input(&code);
    header.buffers.push(camera(false));
    header.buffers.push(BufferLayout {
        slot: 0,
        name: "Surface".into(),
        element_rows: None,
        members: vec![MemberLayout {
            name: "Density".into(),
            offset: 36,
            scalar: Scalar::Float,
            columns: 1,
            is_matrix: false,
            array_size: 0,
        }],
    });
    let geometry = stage(
        Stage::Geometry,
        vec![
            Declare(D::GsInputPrimitive(crate::sm5::InputPrimitive::Triangle)),
            Declare(D::GsOutputTopology(
                crate::sm5::OutputTopology::TriangleStrip,
            )),
            Declare(D::GsMaxOutputVertices(3)),
        ],
    );
    lower_pipeline(
        &input(&stage(Stage::Vertex, vec![])),
        Some((&header, &input(&stage(Stage::Domain, ds)))),
        &input(&geometry),
    )
}

fn camera(stereo: bool) -> BufferLayout {
    BufferLayout {
        slot: 1,
        name: if stereo {
            "UnityStereoGlobals"
        } else {
            "UnityPerCamera"
        }
        .into(),
        element_rows: None,
        members: vec![MemberLayout {
            name: if stereo {
                "unity_StereoWorldSpaceCameraPos"
            } else {
                NAMES.position
            }
            .into(),
            offset: if stereo { 1024 } else { 64 },
            scalar: Scalar::Float,
            columns: 3,
            is_matrix: false,
            array_size: if stereo { 2 } else { 0 },
        }],
    }
}

fn adaptive(row: u32, axis: Component) -> Vec<Instruction> {
    let x = |slot| {
        operand(
            R::Temp,
            &[slot],
            Components::Mask(ComponentMask::from_bits(1)),
        )
    };
    let mut point = one(R::InputControlPoint, &[0, 0], Component::X);
    let OperandKind::Register { indices, .. } = &mut point.kind else {
        unreachable!()
    };
    indices[0] = Index::Relative {
        base: Box::new(one(R::Temp, &[1], Component::X)),
        offset: Some(0),
    };
    let mut instructions = hull();
    let mut phase = 0;
    let mut code = Vec::new();
    for instruction in &mut instructions {
        match instruction {
            Declare(D::TessPartitioning(mode)) => *mode = TessPartitioning::FractionalOdd,
            Instruction::Operation(op) if op.opcode == O::HsForkPhase => {
                phase += 1;
                if phase == 2 {
                    op.opcode = O::HsJoinPhase;
                }
            }
            Instruction::Operation(op) if op.opcode == O::Mov => {
                if phase == 2 {
                    let level = |i| one(R::InputPatchConstant, &[i], Component::X);
                    code.push(operation(O::Add, vec![x(0), level(0), level(1)]));
                    *op = Operation::new(
                        O::Add,
                        vec![output(3), one(R::Temp, &[0], Component::X), level(2)],
                    );
                } else if op.operands[0].register() == Some((R::Temp, Some(0))) {
                    code.push(operation(
                        O::Mov,
                        vec![x(1), one(R::ForkInstanceId, &[], Component::X)],
                    ));
                    code.push(operation(
                        O::Add,
                        vec![x(2), point.clone(), one(R::ConstantBuffer, &[1, row], axis)],
                    ));
                } else {
                    op.operands[1] = one(R::Temp, &[2], Component::X);
                }
            }
            _ => {}
        }
        code.push(instruction.clone());
    }
    code
}

#[test]
fn adaptive_patch_requires_matching_stereo_math_and_a_proven_camera_index() {
    let mono = lower_patch(adaptive(4, Component::Y), domain()).unwrap();
    assert_eq!(
        mono.patch.as_ref().unwrap().1.layout,
        Layout::Domain {
            spacing: Spacing::FractionalOdd
        }
    );
    let mut candidate = mono.clone();
    assert!(multiview_hull(&mut candidate, None, &NAMES).is_err());
    assert_eq!(candidate, mono);
    for eye in [0, 1] {
        for axis in [Component::X, Component::Y] {
            let container = stage(Stage::Hull, adaptive(64 + eye, axis));
            let spi = StageInput {
                container: &container,
                buffers: vec![camera(true)],
                ..Default::default()
            };
            let mut candidate = mono.clone();
            let result = multiview_hull(&mut candidate, Some(&spi), &NAMES);
            if axis == Component::X {
                assert!(result.is_err());
                assert_eq!(candidate, mono);
                continue;
            }
            assert!(result.unwrap());
            let mut cameras = Vec::new();
            let mut levels = Vec::new();
            let hull = &mut candidate.patch.as_mut().unwrap().0;
            assert!(!reads_eye(hull));
            for statement in &mut hull.body {
                statement.walk_mut(&mut |expr| match &expr.kind {
                    ExprKind::Read(Place::StereoPositionAt(index)) => cameras.push(*index.clone()),
                    ExprKind::Read(Place::Patch(index)) => levels.push(*index.clone()),
                    _ => {}
                });
            }
            assert_eq!(cameras, vec![Expr::int(eye as i32); 3]);
            assert_eq!(levels, [Expr::int(0), Expr::int(1), Expr::int(2)]);
        }
    }
}

#[test]
fn keeps_patch_levels_and_barycentric_weights() {
    let mut tess = lower_patch(hull(), domain()).unwrap();
    assert!(!multiview_hull(&mut tess, None, &NAMES).unwrap());
    let (hull, domain) = tess.patch.as_mut().unwrap();
    assert_eq!(
        domain.layout,
        Layout::Domain {
            spacing: Spacing::Equal
        }
    );
    assert_eq!(hull.uniforms[0].name, "Density");
    let levels = hull.body.iter().filter(|statement| {
        matches!(
            statement,
            Statement::Assign {
                place: Place::Patch(_),
                value: Expr {
                    kind: ExprKind::Read(Place::Uniform {
                        uniform: 0,
                        row: None
                    }),
                    ..
                },
                ..
            }
        )
    });
    assert_eq!(levels.count(), 4);
    let mut coordinates = 0;
    let mut corners = Vec::new();
    for statement in &mut domain.body {
        statement.walk_mut(&mut |expr| match &expr.kind {
            ExprKind::Read(Place::DomainPoint) => coordinates += 1,
            ExprKind::Read(Place::VertexInput {
                input: 0,
                vertex: corner,
            }) => corners.push(*corner.clone()),
            _ => {}
        });
    }
    assert_eq!(coordinates, 3);
    assert_eq!(corners, [Expr::int(0), Expr::int(1), Expr::int(2)]);
}

#[test]
fn rejects_other_hull_phases_and_wrong_patch_sizes() {
    let mut control_points = hull();
    control_points.push(operation(O::HsControlPointPhase, vec![]));
    assert!(lower_patch(control_points, domain()).is_err());
    let mut wrong_index = domain();
    for instruction in &mut wrong_index {
        if let Instruction::Operation(op) = instruction
            && op.opcode == O::Mul
        {
            op.operands[1] = all(R::InputControlPoint, &[3, 0]);
        }
    }
    assert!(lower_patch(hull(), wrong_index).is_err());
    let mut wrong_size = domain();
    wrong_size[0] = Declare(D::InputControlPoints(4));
    assert!(lower_patch(hull(), wrong_size).is_err());
}
