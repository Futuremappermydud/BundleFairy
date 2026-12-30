//! Lowering is tested from bytecode, and the passes through the GLSL they lead
//! to. That the images are right is checked by `cargo xtask render quest`.

use bundle_fairy_core::Error;

use super::*;

mod stages;

use crate::{
    dxbc::{
        self, Chunk, ComponentType, Signature, SignatureElement, SignatureLayout, SignatureSemantic,
    },
    glsl::{self, Options},
    sm5::{
        Component, ComponentMask, Components, Declaration, Dimension, Index, Instruction,
        MinPrecision, Opcode, Operand, OperandKind, Operation, Program, RegisterFile, ReturnType,
        System, SystemName, SystemValue, TessDomain, TessOutput,
    },
};

const FLOAT4: Type = Type::new(Scalar::Float, 4);
const NAMES: CameraNames = CameraNames {
    matrices: &[("unity_MatrixVP", "unity_StereoMatrixVP")],
    position: "_WorldSpaceCameraPos",
    eye: "unity_StereoEyeIndex",
};
const MULTIVIEW: Options = Options {
    es31: false,
    multiview: true,
};

fn operand(file: RegisterFile, indices: &[u32], components: Components) -> Operand {
    Operand {
        kind: OperandKind::Register {
            file,
            indices: indices.iter().copied().map(Index::Immediate).collect(),
        },
        components,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    }
}

fn all(file: RegisterFile, indices: &[u32]) -> Operand {
    operand(file, indices, Components::Swizzle(Component::ALL))
}

fn one(file: RegisterFile, indices: &[u32], component: Component) -> Operand {
    operand(file, indices, Components::Swizzle([component; 4]))
}

fn to(file: RegisterFile, number: u32) -> Operand {
    operand(file, &[number], Components::Mask(ComponentMask::ALL))
}

fn operation(opcode: Opcode, operands: Vec<Operand>) -> Instruction {
    Instruction::Operation(Operation::new(opcode, operands))
}

fn signature(items: &[(&str, SignatureSemantic)]) -> Vec<u8> {
    let elements = items
        .iter()
        .zip(0..)
        .map(|((name, system), register)| SignatureElement {
            name: (*name).into(),
            index: 0,
            system: *system,
            component: ComponentType::Float,
            register: Some(register),
            mask: ComponentMask::ALL,
            usage: ComponentMask::ALL,
            stream: 0,
            precision: MinPrecision::Default,
        });
    Signature {
        layout: SignatureLayout::Basic,
        elements: elements.collect(),
    }
    .encode()
    .unwrap()
}

#[test]
fn tessellation_uses_the_vertex_value_at_each_corner() {
    use RegisterFile::{
        Input, InputControlPoint, InputDomainPoint, InputPatchConstant, Output, Temp,
    };
    let shader = |stage, inputs, outputs, instructions| {
        let program = Program {
            stage,
            major: 5,
            minor: 0,
            instructions,
        }
        .encode()
        .unwrap();
        dxbc::build(&[
            Chunk {
                tag: *b"ISGN",
                data: &signature(inputs),
            },
            Chunk {
                tag: *b"OSGN",
                data: &signature(outputs),
            },
            Chunk {
                tag: *b"SHEX",
                data: &program,
            },
        ])
        .unwrap()
    };
    let control = &[("TEXCOORD", SignatureSemantic::None)];
    let position = &[("SV_POSITION", SignatureSemantic::Position)];
    let vertex = shader(
        Stage::Vertex,
        &[("POSITION", SignatureSemantic::None)],
        control,
        vec![
            operation(
                Opcode::Add,
                vec![to(Output, 0), all(Input, &[0]), all(Input, &[0])],
            ),
            operation(Opcode::Ret, vec![]),
        ],
    );
    let hull = |phases: Vec<Instruction>| {
        let mut code = vec![
            Instruction::Declaration(Declaration::InputControlPoints(3)),
            Instruction::Declaration(Declaration::OutputControlPoints(3)),
            Instruction::Declaration(Declaration::TessDomain(TessDomain::Tri)),
            Instruction::Declaration(Declaration::TessOutput(TessOutput::TriangleCw)),
        ];
        code.extend(phases);
        shader(Stage::Hull, &[], &[], code)
    };
    let domain = |weight, final_value| {
        shader(
            Stage::Domain,
            control,
            position,
            vec![
                Instruction::Declaration(Declaration::InputControlPoints(3)),
                Instruction::Declaration(Declaration::TessDomain(TessDomain::Tri)),
                operation(
                    Opcode::Mul,
                    vec![
                        to(Temp, 0),
                        all(InputControlPoint, &[0, 0]),
                        one(InputDomainPoint, &[], Component::X),
                    ],
                ),
                operation(
                    Opcode::Mad,
                    vec![
                        to(Temp, 0),
                        all(InputControlPoint, &[1, 0]),
                        one(InputDomainPoint, &[], weight),
                        all(Temp, &[0]),
                    ],
                ),
                operation(
                    Opcode::Mad,
                    vec![
                        to(Temp, 0),
                        all(InputControlPoint, &[2, 0]),
                        one(InputDomainPoint, &[], Component::Z),
                        all(Temp, &[0]),
                    ],
                ),
                operation(Opcode::Mov, vec![to(Output, 0), final_value]),
                operation(Opcode::Ret, vec![]),
            ],
        )
    };
    let compose_with = |hull: &[u8], domain: &[u8]| {
        lower_tessellation(
            &StageInput {
                container: &vertex,
                ..StageInput::default()
            },
            &StageInput {
                container: hull,
                ..StageInput::default()
            },
            &StageInput {
                container: domain,
                ..StageInput::default()
            },
        )
    };
    // Data for the whole patch, written through a computed register.
    let from = |file| Operand {
        kind: OperandKind::Register {
            file,
            indices: vec![Index::Relative {
                base: Box::new(one(Temp, &[0], Component::X)),
                offset: Some(4),
            }],
        },
        ..all(file, &[])
    };
    let row = Operand {
        components: Components::Mask(ComponentMask::from_bits(1)),
        ..from(Output)
    };
    let instance = operand(RegisterFile::ForkInstanceId, &[], Components::Scalar);
    let phase = |code: Vec<Instruction>| {
        let mut phase = vec![
            operation(Opcode::HsForkPhase, vec![]),
            Instruction::Declaration(Declaration::HsForkInstances(17)),
            Instruction::Declaration(Declaration::Output {
                register: to(Output, 4),
                system: None,
            }),
            Instruction::Declaration(Declaration::IndexRange {
                register: to(Output, 4),
                count: 17,
            }),
            operation(Opcode::Mov, vec![to(Temp, 0), instance.clone()]),
            operation(Opcode::Mov, vec![row.clone(), all(Temp, &[0])]),
        ];
        phase.extend(code);
        phase.push(operation(Opcode::Ret, vec![]));
        hull(phase)
    };
    let with_data = phase(vec![]);
    let compose = |domain: &[u8]| compose_with(&with_data, domain);
    let plain = domain(Component::Y, all(Temp, &[0]));
    let module = compose(&plain).unwrap();
    // Nothing is left of that data.
    assert_eq!(module, compose_with(&hull(vec![]), &plain).unwrap());
    let [
        Statement::Assign {
            place: control,
            value:
                Expr {
                    kind: ExprKind::Binary(Binary::Add, ..),
                    ..
                },
            ..
        },
        Statement::Assign {
            place: interpolated,
            value:
                Expr {
                    kind: ExprKind::Read(read_control),
                    ..
                },
            ..
        },
        Statement::Assign {
            place: Place::Position,
            value:
                Expr {
                    kind: ExprKind::Read(read_interpolated),
                    ..
                },
            ..
        },
        Statement::Return,
    ] = module.body.as_slice()
    else {
        panic!("unexpected vertex composition: {:?}", module.body)
    };
    assert_eq!(control, read_control);
    assert_eq!(interpolated, read_interpolated);
    assert_ne!(control, interpolated);
    for domain in [
        domain(Component::X, all(Temp, &[0])),
        domain(Component::Y, all(InputPatchConstant, &[0])),
        domain(Component::Y, from(InputPatchConstant)),
        domain(
            Component::Y,
            Operand {
                kind: OperandKind::Register {
                    file: Temp,
                    indices: vec![Index::Relative {
                        base: Box::new(one(InputPatchConstant, &[4], Component::X)),
                        offset: None,
                    }],
                },
                ..all(Temp, &[])
            },
        ),
    ] {
        assert!(matches!(compose(&domain), Err(Error::Unsupported(_))));
    }
    for effect in [
        operation(Opcode::Sync, vec![]),
        operation(Opcode::Discard, vec![one(Temp, &[0], Component::X)]),
        operation(Opcode::HsControlPointPhase, vec![]),
        operation(
            Opcode::StoreRaw,
            vec![
                to(RegisterFile::UnorderedAccessView, 0),
                one(Temp, &[0], Component::X),
                all(Temp, &[0]),
            ],
        ),
    ] {
        let Err(Error::Unsupported(why)) = compose_with(&phase(vec![effect]), &plain) else {
            panic!("a hull phase with side effects");
        };
        assert_eq!(why, "hull control-point changes or side effects");
    }
}

/// A vertex program that multiplies a position by the matrix in rows 17 to 20
/// and leaves the result in `r0`, followed by `code`.
fn vertex(code: Vec<Instruction>) -> Vec<u8> {
    let (temp, buffer) = (RegisterFile::Temp, RegisterFile::ConstantBuffer);
    let input = |component| one(RegisterFile::Input, &[0], component);
    let mut instructions = vec![
        Instruction::Declaration(Declaration::Output {
            register: to(RegisterFile::Output, 0),
            system: Some(SystemValue {
                system: System::Interpreted,
                name: SystemName::Position,
            }),
        }),
        operation(
            Opcode::Mul,
            vec![to(temp, 0), input(Component::Y), all(buffer, &[0, 18])],
        ),
        operation(
            Opcode::Mad,
            vec![
                to(temp, 0),
                all(buffer, &[0, 17]),
                input(Component::X),
                all(temp, &[0]),
            ],
        ),
        operation(
            Opcode::Mad,
            vec![
                to(temp, 0),
                all(buffer, &[0, 19]),
                input(Component::Z),
                all(temp, &[0]),
            ],
        ),
        operation(
            Opcode::Add,
            vec![to(temp, 0), all(temp, &[0]), all(buffer, &[0, 20])],
        ),
        operation(
            Opcode::Mov,
            vec![to(RegisterFile::Output, 0), all(temp, &[0])],
        ),
    ];
    instructions.extend(code);
    instructions.push(operation(Opcode::Ret, vec![]));
    let program = Program {
        stage: Stage::Vertex,
        major: 4,
        minor: 0,
        instructions,
    };
    let chunk = |tag: &[u8; 4], data| Chunk { tag: *tag, data };
    dxbc::build(&[
        chunk(
            b"ISGN",
            &signature(&[("POSITION", SignatureSemantic::None)]),
        ),
        chunk(
            b"OSGN",
            &signature(&[
                ("SV_POSITION", SignatureSemantic::Position),
                ("TEXCOORD", SignatureSemantic::None),
            ]),
        ),
        chunk(b"SHDR", &program.encode().unwrap()),
    ])
    .unwrap()
}

fn frame(member: MemberLayout) -> BufferLayout {
    BufferLayout {
        slot: 0,
        name: "UnityPerFrame".into(),
        members: vec![member],
        element: None,
    }
}

fn lowered(container: &[u8]) -> bundle_fairy_core::Result<Module> {
    lower(&described(container))
}

/// Names the matrix that [`vertex`] multiplies by.
fn described(container: &[u8]) -> StageInput<'_> {
    StageInput {
        container,
        buffers: vec![frame(MemberLayout {
            name: "unity_MatrixVP".into(),
            offset: 17 * 16,
            scalar: Scalar::Float,
            columns: 4,
            is_matrix: true,
            array_size: 0,
        })],
        resources: Vec::new(),
        projections: &["unity_MatrixVP"],
    }
}

/// Copies `r0` to the second output. `component` picks what it repeats.
fn export(component: Component) -> Instruction {
    operation(
        Opcode::Mov,
        vec![
            to(RegisterFile::Output, 1),
            one(RegisterFile::Temp, &[0], component),
        ],
    )
}

fn fragment() -> Module {
    Module {
        inputs: vec![varying("TEXCOORD")],
        outputs: vec![varying("SV_TARGET")],
        body: vec![assign(Expr::read(Place::Input(0), FLOAT4))],
        ..Module::new(Stage::Pixel)
    }
}

fn varying(name: &str) -> Varying {
    Varying {
        name: name.into(),
        index: 0,
        ty: FLOAT4,
        flat: false,
        centroid: false,
    }
}

fn assign(value: Expr) -> Statement {
    Statement::Assign {
        place: Place::Output(0),
        components: vec![0, 1, 2, 3],
        value,
    }
}

fn for_quest(mut module: Module) -> Module {
    direct3d_clip_space(&mut module, &["unity_MatrixVP"], "_ProjectionParams");
    multiview(&mut module, &NAMES, |name| name == "_GrabTexture").unwrap();
    module
}

fn source(vertex: &Module, fragment: &Module) -> String {
    glsl::write(vertex, fragment, MULTIVIEW).unwrap().source
}

/// What a component of `value` is, if it is only made of whole numbers.
fn evaluate(value: &Expr, lets: &[(u32, Expr)], lane: usize) -> u32 {
    let evaluate = |value: &Expr| evaluate(value, lets, lane);
    match &value.kind {
        ExprKind::Bits(inner) => evaluate(inner),
        ExprKind::Literal(bits) => bits[lane],
        ExprKind::Read(Place::Scratch(id)) => {
            evaluate(&lets.iter().find(|item| item.0 == *id).unwrap().1)
        }
        ExprKind::Unary(Unary::Not, inner) => !evaluate(inner),
        ExprKind::Binary(operator, a, b) => {
            let (a, b) = (evaluate(a), evaluate(b));
            match operator {
                Binary::ShiftLeft => a << b,
                Binary::Subtract => a - b,
                Binary::And => a & b,
                Binary::Or => a | b,
                _ => panic!("{operator:?}"),
            }
        }
        _ => panic!("{value:?}"),
    }
}

#[test]
fn bitfield_insert_masks_each_component() {
    let imm = |bits| Operand {
        kind: OperandKind::Immediate4(bits),
        ..all(RegisterFile::Temp, &[0])
    };
    // The width and the offset only have five bits, and what goes past the last
    // bit is lost.
    let bfi = operation(
        Opcode::Bfi,
        vec![
            to(RegisterFile::Output, 1),
            imm([4, 32, 40, 31]),
            imm([8, 7, 60, 1]),
            imm([0x125, 0, 0xfe, 0x4000_0000]),
            imm([0xabcd, 0xdead_beef, 0x1234_5678, u32::MAX]),
        ],
    );
    let module = lowered(&vertex(vec![bfi])).unwrap();
    let mut lets = Vec::new();
    let mut result = None;
    for statement in &module.body {
        match statement {
            Statement::Let(id, value) => lets.push((*id, value.clone())),
            Statement::Assign {
                place: Place::Output(0),
                value,
                ..
            } => result = Some(value),
            _ => {}
        }
    }
    let values = [0, 1, 2, 3].map(|lane| evaluate(result.unwrap(), &lets, lane));
    assert_eq!(values, [0xa5cd, 0xdead_beef, 0xe234_5678, 0x8000_0001]);
    // GLSL ES 3.00 has no function for this.
    let source = source(&for_quest(module), &fragment());
    assert!(!source.contains("bitfieldInsert"), "{source}");
}

#[test]
fn logarithms_of_lowered_numbers_can_be_nan() {
    let lowered_log = |opcode, bias: f32, component, absolute| {
        let x = Components::Mask(ComponentMask::from_bits(1));
        let target = operand(RegisterFile::Temp, &[0], x);
        let mut sources = vec![target.clone(), one(RegisterFile::Temp, &[0], Component::Y)];
        if opcode == Opcode::Mad {
            sources.push(one(RegisterFile::Temp, &[0], Component::W));
        }
        sources.push(Operand {
            kind: OperandKind::Immediate(bias.to_bits()),
            components: Components::Scalar,
            ..target.clone()
        });
        let input = Operand {
            absolute,
            ..one(RegisterFile::Temp, &[0], component)
        };
        let code = vec![
            operation(opcode, sources),
            operation(Opcode::Log, vec![target, input]),
            export(Component::X),
        ];
        source(&for_quest(lowered(&vertex(code)).unwrap()), &fragment())
    };
    let nan = "< 0.0 ? uintBitsToFloat(2143289344u) : log2(";
    let x = Component::X;
    for opcode in [Opcode::Add, Opcode::Mad] {
        let source = lowered_log(opcode, -0.5, x, false);
        assert!(source.contains(nan), "{source}");
        for (bias, component, absolute) in [
            (0.5, x, false),
            (0.0, x, false),
            (-0.5, Component::Y, false),
            (-0.5, x, true),
        ] {
            let source = lowered_log(opcode, bias, component, absolute);
            assert!(!source.contains("uintBitsToFloat"), "{source}");
            assert!(source.contains("log2("), "{source}");
        }
    }
}

#[test]
fn values_between_stages_avoid_reserved_names() {
    let named = |name: &str, index| Varying {
        index,
        ..varying(name)
    };
    let items = [
        named("_COLOR", 0),
        named("__COLOR", 0),
        named("COLOR", 0),
        named("A__B", 0),
        named("A_B", 0),
        named("_A1", 2),
        named("_A", 12),
    ];
    let mut vertex = lowered(&vertex(vec![export(Component::X)])).unwrap();
    let mut fragment = fragment();
    for item in items {
        vertex.outputs.push(item.clone());
        fragment.inputs.push(item);
    }
    let source = source(&for_quest(vertex), &fragment);
    let names = |direction: &str| {
        let lines = source.lines().filter(|line| line.contains(direction));
        lines
            .filter_map(|line| line.split_whitespace().last())
            .filter(|name| name.starts_with("vs_"))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let outputs = names("out highp");
    assert_eq!(outputs.len(), 8, "{source}");
    assert!(outputs.iter().all(|name| !name.contains("__")), "{source}");
    assert!(outputs.contains("vs_A_B0;") && outputs.contains("vs_COLOR0;"));
    assert!(outputs.is_superset(&names("in highp")), "{source}");
    // Quest shaders can become PC ones again.
    let parsed = glsl::parse::parse(&source, &bundle_fairy_core::Limits::default()).unwrap();
    assert_eq!(parsed.vertex.outputs.len(), 8);
}

#[test]
fn the_largest_floats_are_written_as_bits() {
    let mut fragment = fragment();
    let bits = [f32::MAX, f32::MIN, 1.0, -1.5].map(f32::to_bits).to_vec();
    fragment.body = vec![assign(Expr::new(Scalar::Float, 4, ExprKind::Literal(bits)))];
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let source = source(&vertex, &fragment);
    let value = "vec4(uintBitsToFloat(2139095039u), uintBitsToFloat(4286578687u), 1.0, (-1.5))";
    assert!(source.contains(value), "{source}");
}

#[test]
fn reads_the_matrix_of_the_eye_being_drawn() {
    let module = lowered(&vertex(vec![export(Component::X)])).unwrap();
    assert!(!module.uses_clip_space);
    let module = for_quest(module);
    assert!(module.uniforms.is_empty());
    let source = source(&module, &fragment());
    assert!(source.contains("GL_OVR_multiview2"), "{source}");
    assert!(source.contains("unity_StereoMatrixVP["), "{source}");
    // The matrices are OpenGL's, and so is the position.
    assert!(!source.contains("bf_toDirect3d"), "{source}");
}

#[test]
fn programs_that_use_clip_space_get_that_of_direct3d() {
    for component in [Component::Y, Component::Z] {
        let module = lowered(&vertex(vec![export(component)])).unwrap();
        assert!(module.uses_clip_space, "{component:?}");
        let module = for_quest(module);
        assert!(module.is_direct3d_position);
        let source = source(&module, &fragment());
        assert!(source.contains("bf_toDirect3d("), "{source}");
    }
}

/// The end of `vertex`, which asks for all of a texture's size but uses only
/// `component`.
#[test]
fn asks_only_for_the_texture_size_that_is_read() {
    let sized = |component| {
        let (temp, output) = (RegisterFile::Temp, RegisterFile::Output);
        let zero = Operand {
            kind: OperandKind::Immediate(0),
            components: Components::Scalar,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        };
        let shape = Instruction::Declaration(Declaration::Resource {
            dimension: Dimension::Texture2d,
            samples: 0,
            register: operand(RegisterFile::Resource, &[0], Components::None),
            return_type: [ReturnType::Float; 4],
        });
        let container = vertex(vec![
            shape,
            operation(
                Opcode::Resinfo,
                vec![to(temp, 1), zero, all(RegisterFile::Resource, &[0])],
            ),
            operation(Opcode::Mov, vec![to(output, 1), one(temp, &[1], component)]),
        ]);
        lower(&StageInput {
            container: &container,
            buffers: vec![frame(MemberLayout {
                name: "unity_MatrixVP".into(),
                offset: 17 * 16,
                scalar: Scalar::Float,
                columns: 4,
                is_matrix: true,
                array_size: 0,
            })],
            resources: vec![(0, "_AudioTexture".into())],
            projections: &["unity_MatrixVP"],
        })
    };
    let vs = sized(Component::X).unwrap();
    let source = crate::hlsl::write(&vs, &fragment(), 65536).unwrap();
    assert!(source.contains("_AudioTexture.GetDimensions(mip, size.x, size.y, levels)"));
    sized(Component::Y).unwrap();
    let error = sized(Component::W).unwrap_err().to_string();
    assert!(error.contains("counting mip levels"), "{error}");
}

/// A pixel program that reads one value of an array for each eye.
fn single_pass(name: &str, columns: u8, is_matrix: bool, row: Option<Expr>) -> Module {
    let mut module = fragment();
    let uniform = |name: &str, scalar, columns, is_matrix, array_size| Uniform {
        name: name.into(),
        scalar,
        columns,
        is_matrix,
        array_size,
    };
    module.uniforms = vec![
        uniform("_Color", Scalar::Float, 4, false, 0),
        uniform("unity_StereoEyeIndex", Scalar::Int, 1, false, 0),
        uniform(name, Scalar::Float, columns, is_matrix, 2),
    ];
    let read = |uniform, row, ty| Expr::read(Place::Uniform { uniform, row }, ty);
    let eye = read(1, None, Type::new(Scalar::Int, 1));
    let row = Some(Box::new(row.unwrap_or(eye)));
    let value = read(2, row, Type::new(Scalar::Float, columns)).swizzle(&[0, 0, 0, 0]);
    let color = read(0, None, FLOAT4);
    module.body = vec![assign(Expr::binary(Binary::Add, value, color))];
    module
}

const SINGLE_PASS: (&str, &str) = ("unity_StereoWorldSpaceCameraPos", "unity_StereoScaleOffset");

#[test]
fn single_pass_programs_draw_one_eye() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let written = |mut module: Module, multiview| {
        from_single_pass(&mut module, &NAMES, SINGLE_PASS, multiview).unwrap();
        let options = Options {
            es31: false,
            multiview,
        };
        let source = glsl::write(&vertex, &module, options).unwrap().source;
        assert!(source.contains("_Color"), "{source}");
        let (_, body) = source.rsplit_once("void main()").unwrap();
        assert!(!body.contains("unity_StereoScaleOffset"), "{source}");
        source
    };
    let position = || single_pass("unity_StereoWorldSpaceCameraPos", 3, false, None);
    let source = written(position(), true);
    assert!(
        source.contains("unity_StereoWorldSpaceCameraPos[bf_Eye]"),
        "{source}"
    );
    let source = written(position(), false);
    assert!(source.contains("_WorldSpaceCameraPos.x"), "{source}");
    let matrix = || single_pass("unity_StereoMatrixVP", 4, true, None);
    let source = written(matrix(), true);
    assert!(
        source.contains("hlslcc_mtx4x4unity_StereoMatrixVP[bf_Eye]"),
        "{source}"
    );
    let source = written(matrix(), false);
    assert!(source.contains("hlslcc_mtx4x4unity_MatrixVP["), "{source}");
    // Each eye has its own image, so nothing moves into a half of it.
    for multiview in [false, true] {
        written(
            single_pass("unity_StereoScaleOffset", 4, false, None),
            multiview,
        );
    }
}

#[test]
fn refuses_single_pass_programs_that_need_both_eyes() {
    let refused = |mut module: Module| {
        let error = from_single_pass(&mut module, &NAMES, SINGLE_PASS, true);
        error.unwrap_err().to_string()
    };
    let other = single_pass("unity_StereoMatrixVP", 4, true, Some(Expr::int(4)));
    assert!(refused(other).contains("a given eye"));
    let unknown = single_pass("unity_StereoSomething", 4, false, None);
    assert!(refused(unknown).contains("unity_StereoSomething"));
    let mut window = fragment();
    window.body = vec![assign(Expr::read(Place::FragCoord, FLOAT4))];
    assert!(refused(window).contains("window coordinates"));
}

#[test]
fn flips_projection_parameters() {
    let mut module = fragment();
    module.uniforms.push(Uniform {
        name: "_ProjectionParams".into(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: false,
        array_size: 0,
    });
    let place = Place::Uniform {
        uniform: 0,
        row: None,
    };
    module.body = vec![assign(Expr::read(place, FLOAT4))];
    let module = for_quest(module);
    let Some(Statement::Assign { value, .. }) = module.body.first() else {
        panic!("no assignment");
    };
    let ExprKind::Binary(Binary::Multiply, _, factor) = &value.kind else {
        panic!("not multiplied: {value:?}");
    };
    let expected = [-1.0f32, 1.0, 1.0, 1.0].map(f32::to_bits).to_vec();
    assert_eq!(factor.kind, ExprKind::Literal(expected));
}

fn sampling(name: &str, shape: TextureShape, mode: SampleMode) -> Module {
    let shadow = matches!(mode, SampleMode::Compare(_));
    let width = if shape == TextureShape::Cube { 3 } else { 2 };
    let components: Vec<u8> = (0..width).collect();
    let mut module = fragment();
    module.textures.push(Texture {
        name: name.into(),
        shape,
        shadow,
    });
    let sample = Sample {
        texture: 0,
        coordinates: Expr::read(Place::Input(0), FLOAT4).swizzle(&components),
        mode,
        offset: None,
    };
    let result = if shadow { 1 } else { 4 };
    let sample = Expr::new(Scalar::Float, result, ExprKind::Sample(Box::new(sample)));
    module.body = vec![assign(if shadow { sample.splat(4) } else { sample })];
    module
}

#[test]
fn a_stage_has_no_more_textures_than_every_device_allows() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let options = Options {
        es31: false,
        multiview: false,
    };
    for (count, fits) in [(16, true), (17, false)] {
        let mut pixel = sampling("_Tex0", TextureShape::D2, SampleMode::Implicit);
        let first = pixel.textures[0].clone();
        pixel.textures.extend((1..count).map(|number| Texture {
            name: format!("_Tex{number}"),
            ..first.clone()
        }));
        let result = glsl::write(&vertex, &pixel, options);
        assert_eq!(result.is_ok(), fits, "{count} textures");
        if let Err(error) = result {
            assert!(
                error.to_string().contains("more than 16 textures"),
                "{error}"
            );
        }
    }
}

#[test]
fn only_point_light_shadows_are_reversed_in_the_shader() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let depth = || SampleMode::Compare(Expr::float(0.25));
    let cube = for_quest(sampling("_ShadowMapTexture", TextureShape::Cube, depth()));
    assert!(source(&vertex, &cube).contains("(1.0 - 0.25)"));
    let flat = for_quest(sampling("_ShadowMapTexture", TextureShape::D2, depth()));
    assert!(!source(&vertex, &flat).contains("1.0 - 0.25"));
}

#[test]
fn screen_textures_get_a_layer_for_each_eye() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let sample = |name| {
        let module = sampling(name, TextureShape::D2, SampleMode::Implicit);
        source(&vertex, &for_quest(module))
    };
    assert!(sample("_GrabTexture").contains("sampler2DArray _GrabTexture"));
    assert!(sample("_MainTex").contains("sampler2D _MainTex"));
}

#[test]
fn stages_must_agree() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let mut wrong = fragment();
    wrong.inputs[0].ty = Type::new(Scalar::Int, 4);
    let result = glsl::write(&vertex, &wrong, MULTIVIEW);
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
}

#[test]
fn camera_values_of_an_unexpected_shape_are_refused() {
    let mut module = fragment();
    module.uniforms.push(Uniform {
        name: "unity_MatrixVP".into(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: false,
        array_size: 0,
    });
    let result = multiview(&mut module, &NAMES, |_| false);
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
}

#[test]
fn never_panics_on_damaged_input() {
    let good = vertex(vec![export(Component::Y)]);
    for index in 0..good.len() {
        for flip in [0x01, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[index] ^= flip;
            // Names and types may no longer fit, but nothing may crash.
            if let Ok(module) = lowered(&bad) {
                let _ = glsl::write(&module, &fragment(), MULTIVIEW);
            }
        }
        let _ = lowered(&good[..index]);
    }
}

#[test]
fn loop_back_edges_hit_limit() {
    // 2500 temps * 4 components = 10,000 live keys; 2,001 continuec back-edges
    // exceed MAX_COPIED (20,000,000) once go_round charges self.copied.
    let temps = 2500u32;
    let continues = 2001usize;
    let mut instructions = Vec::with_capacity(temps as usize + continues + 3);
    for register in 0..temps {
        instructions.push(operation(
            Opcode::Mov,
            vec![
                to(RegisterFile::Temp, register),
                Operand {
                    kind: OperandKind::Immediate(1.0f32.to_bits()),
                    components: Components::Scalar,
                    negate: false,
                    absolute: false,
                    precision: MinPrecision::Default,
                },
            ],
        ));
    }
    instructions.push(operation(Opcode::Loop, vec![]));
    for _ in 0..continues {
        instructions.push(operation(
            Opcode::Continuec,
            vec![one(RegisterFile::Temp, &[0], Component::X)],
        ));
    }
    instructions.push(operation(Opcode::Endloop, vec![]));
    instructions.push(operation(Opcode::Ret, vec![]));
    let program = Program {
        stage: Stage::Pixel,
        major: 5,
        minor: 0,
        instructions,
    };
    let result = flow::analyze(
        &program,
        flow::Outside {
            clip_axis: &|_, _| None,
            position: None,
        },
    );
    assert!(matches!(result, Err(Error::LimitExceeded(_))), "{result:?}");
}

#[test]
fn fragment_varying_narrower_than_vertex_swizzles() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let mut frag = fragment();
    frag.inputs[0].ty = Type::new(Scalar::Float, 2);
    frag.textures.push(Texture {
        name: "_MainTex".into(),
        shape: TextureShape::D2,
        shadow: false,
    });
    let sample = Sample {
        texture: 0,
        coordinates: Expr::read(Place::Input(0), Type::new(Scalar::Float, 2)),
        mode: SampleMode::Implicit,
        offset: None,
    };
    frag.body = vec![assign(Expr::new(
        Scalar::Float,
        4,
        ExprKind::Sample(Box::new(sample)),
    ))];
    let glsl = source(&vertex, &frag);
    assert!(glsl.contains("in highp vec4 vs_TEXCOORD0;"), "{glsl}");
    assert!(
        glsl.contains("texture(_MainTex, vs_TEXCOORD0.xy)"),
        "{glsl}"
    );
}

#[test]
fn tessellation_uint_output_converts_bits_for_temp_storage() {
    use RegisterFile::{Input, InputControlPoint, InputDomainPoint, Output, Temp};
    let typed_signature = |items: &[(&str, SignatureSemantic, ComponentType)]| -> Vec<u8> {
        let elements = items
            .iter()
            .zip(0..)
            .map(|((name, system, component), register)| SignatureElement {
                name: (*name).into(),
                index: 0,
                system: *system,
                component: *component,
                register: Some(register),
                mask: ComponentMask::ALL,
                usage: ComponentMask::ALL,
                stream: 0,
                precision: MinPrecision::Default,
            });
        Signature {
            layout: SignatureLayout::Basic,
            elements: elements.collect(),
        }
        .encode()
        .unwrap()
    };
    let shader = |stage, inputs, outputs, instructions| {
        let program = Program {
            stage,
            major: 5,
            minor: 0,
            instructions,
        }
        .encode()
        .unwrap();
        dxbc::build(&[
            Chunk {
                tag: *b"ISGN",
                data: &typed_signature(inputs),
            },
            Chunk {
                tag: *b"OSGN",
                data: &typed_signature(outputs),
            },
            Chunk {
                tag: *b"SHEX",
                data: &program,
            },
        ])
        .unwrap()
    };
    let control = &[("TEXCOORD", SignatureSemantic::None, ComponentType::Uint)];
    let vertex_bytes = shader(
        Stage::Vertex,
        &[("POSITION", SignatureSemantic::None, ComponentType::Float)],
        control,
        vec![
            operation(Opcode::Ftou, vec![to(Output, 0), all(Input, &[0])]),
            operation(Opcode::Ret, vec![]),
        ],
    );
    let hull_bytes = shader(
        Stage::Hull,
        &[],
        &[],
        vec![
            Instruction::Declaration(Declaration::InputControlPoints(3)),
            Instruction::Declaration(Declaration::OutputControlPoints(3)),
            Instruction::Declaration(Declaration::TessDomain(TessDomain::Tri)),
            Instruction::Declaration(Declaration::TessOutput(TessOutput::TriangleCw)),
        ],
    );
    let domain_bytes = shader(
        Stage::Domain,
        control,
        &[
            (
                "SV_POSITION",
                SignatureSemantic::Position,
                ComponentType::Float,
            ),
            ("TEXCOORD", SignatureSemantic::None, ComponentType::Uint),
        ],
        vec![
            Instruction::Declaration(Declaration::InputControlPoints(3)),
            Instruction::Declaration(Declaration::TessDomain(TessDomain::Tri)),
            operation(
                Opcode::Mul,
                vec![
                    to(Temp, 0),
                    all(InputControlPoint, &[0, 0]),
                    one(InputDomainPoint, &[], Component::X),
                ],
            ),
            operation(
                Opcode::Mad,
                vec![
                    to(Temp, 0),
                    all(InputControlPoint, &[1, 0]),
                    one(InputDomainPoint, &[], Component::Y),
                    all(Temp, &[0]),
                ],
            ),
            operation(
                Opcode::Mad,
                vec![
                    to(Temp, 0),
                    all(InputControlPoint, &[2, 0]),
                    one(InputDomainPoint, &[], Component::Z),
                    all(Temp, &[0]),
                ],
            ),
            operation(Opcode::Utof, vec![to(Output, 0), all(Temp, &[0])]),
            operation(Opcode::Mov, vec![to(Output, 1), all(Temp, &[0])]),
            operation(Opcode::Ret, vec![]),
        ],
    );
    let vertex = lower_tessellation(
        &StageInput {
            container: &vertex_bytes,
            ..StageInput::default()
        },
        &StageInput {
            container: &hull_bytes,
            ..StageInput::default()
        },
        &StageInput {
            container: &domain_bytes,
            ..StageInput::default()
        },
    )
    .unwrap();
    let mut frag = fragment();
    frag.inputs[0].ty = Type::new(Scalar::Uint, 4);
    frag.inputs[0].flat = true;
    frag.body = vec![assign(
        Expr::read(Place::Input(0), Type::new(Scalar::Uint, 4)).convert(Scalar::Float),
    )];
    let glsl = source(&vertex, &frag);
    assert!(glsl.contains("ivec4 bf_i0;"), "{glsl}");
    assert!(
        glsl.contains("bf_i0 = ivec4(uvec4(in_POSITION0));"),
        "{glsl}"
    );
    assert!(glsl.contains("vs_TEXCOORD0 = uvec4("), "{glsl}");
    assert!(
        !glsl.contains("bf_i0 = uvec4("),
        "must not assign uvec4 directly to ivec4: {glsl}"
    );
}

#[test]
fn multiview_texture_size_on_promoted_screen_texture_swizzles_xy() {
    let vertex = for_quest(lowered(&vertex(vec![export(Component::X)])).unwrap());
    let mut frag = fragment();
    frag.textures.push(Texture {
        name: "_CameraDepthTexture".into(),
        shape: TextureShape::D2,
        shadow: false,
    });
    let size = Expr::new(
        Scalar::Int,
        2,
        ExprKind::TextureSize {
            texture: 0,
            level: Box::new(Expr::int(0)),
        },
    );
    frag.body = vec![Statement::Assign {
        place: Place::Output(0),
        components: vec![0, 1],
        value: size.convert(Scalar::Float),
    }];
    let changed = multiview(&mut frag, &NAMES, |name| name == "_CameraDepthTexture").unwrap();
    assert!(changed);
    let glsl = source(&vertex, &frag);
    assert!(
        glsl.contains("sampler2DArray _CameraDepthTexture"),
        "{glsl}"
    );
    assert!(
        glsl.contains("textureSize(_CameraDepthTexture, 0).xy"),
        "{glsl}"
    );
}

#[test]
fn hlsl_reconstructs_bitfield_insert() {
    let imm = |n| Operand {
        kind: OperandKind::Immediate(n),
        components: Components::Scalar,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    };
    let container = vertex(vec![
        operation(
            Opcode::Bfi,
            vec![
                to(RegisterFile::Temp, 0),
                imm(31),
                imm(1),
                all(RegisterFile::Temp, &[0]),
                imm(1),
            ],
        ),
        export(Component::X),
    ]);
    let vs = lowered(&container).unwrap();
    let source = crate::hlsl::write(&vs, &fragment(), 65536).unwrap();
    assert!(source.contains("<< uint4(31u"), "{source}");
    assert!(source.contains(" & (~s"));
    assert!(matches!(
        crate::hlsl::write(&vs, &fragment(), 16),
        Err(Error::LimitExceeded(_))
    ));
}
