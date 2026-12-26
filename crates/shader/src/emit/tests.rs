use crate::{
    dxbc::{self, Signature, SignatureSemantic},
    ir::{
        Binary, Block, BufferLayout, Comparison, Expr, ExprKind, Function, MemberLayout, Module,
        Place, Sample, SampleMode, Scalar, Statement, Texture, TextureShape, Type, Unary, Uniform,
        Varying,
    },
    sm5::{
        Declaration, Index, Instruction, Opcode, Operand, OperandKind, Operation, Program,
        RegisterFile, Stage,
    },
};

use super::{EmittedStage, Options, SharedBuffer, Stereo, emit};

fn module(stage: Stage) -> Module {
    Module {
        stage,
        inputs: Vec::new(),
        outputs: Vec::new(),
        uniforms: Vec::new(),
        blocks: Vec::new(),
        textures: Vec::new(),
        buffers: Vec::new(),
        immediates: Vec::new(),
        indexable: Vec::new(),
        body: Vec::new(),
        uses_clip_space: false,
        is_direct3d_position: false,
    }
}

fn varying(name: &str, index: u32, width: u8) -> Varying {
    Varying {
        name: name.into(),
        index,
        ty: Type::new(Scalar::Float, width),
        flat: false,
        centroid: false,
    }
}

fn program(stage: &EmittedStage) -> Program {
    let chunks = dxbc::chunks(&stage.container).unwrap();
    assert_eq!(
        dxbc::stored_checksum(&stage.container).unwrap(),
        dxbc::checksum(&stage.container).unwrap()
    );
    assert!(chunks.iter().all(|chunk| chunk.tag != *b"RDEF"));
    let chunk = chunks
        .iter()
        .find(|chunk| matches!(&chunk.tag, b"SHDR" | b"SHEX"))
        .unwrap();
    Program::decode(chunk.data).unwrap()
}

fn signature(stage: &EmittedStage, tag: [u8; 4]) -> Signature {
    let chunks = dxbc::chunks(&stage.container).unwrap();
    let chunk = chunks.iter().find(|chunk| chunk.tag == tag).unwrap();
    Signature::decode(tag, chunk.data).unwrap()
}

fn instruction(expr: Expr) -> Vec<Opcode> {
    let vertex = module(Stage::Vertex);
    let mut pixel = module(Stage::Pixel);
    pixel.body.push(Statement::Let(0, expr));
    let output = emit(&vertex, &pixel, &Options::default()).unwrap();
    program(&output.pixel)
        .instructions
        .into_iter()
        .filter_map(|instruction| match instruction {
            Instruction::Operation(operation) => Some(operation.opcode),
            _ => None,
        })
        .collect()
}

#[test]
fn decodes_each_arithmetic_and_comparison() {
    for (operator, expected) in [
        (Binary::Add, Opcode::Add),
        (Binary::Subtract, Opcode::Add),
        (Binary::Multiply, Opcode::Mul),
        (Binary::Divide, Opcode::Div),
        (Binary::Remainder, Opcode::RoundNi),
    ] {
        assert!(
            instruction(Expr::binary(operator, Expr::float(2.0), Expr::float(3.0)))
                .contains(&expected)
        );
    }
    for (operator, signed, unsigned) in [
        (Binary::Add, Opcode::Iadd, Opcode::Iadd),
        (Binary::Subtract, Opcode::Ineg, Opcode::Ineg),
        (Binary::Multiply, Opcode::Imul, Opcode::Imul),
        (Binary::Divide, Opcode::Udiv, Opcode::Udiv),
        (Binary::Remainder, Opcode::Udiv, Opcode::Udiv),
        (Binary::And, Opcode::And, Opcode::And),
        (Binary::Or, Opcode::Or, Opcode::Or),
        (Binary::Xor, Opcode::Xor, Opcode::Xor),
        (Binary::ShiftLeft, Opcode::Ishl, Opcode::Ishl),
        (Binary::ShiftRight, Opcode::Ishr, Opcode::Ushr),
    ] {
        for (scalar, expected) in [(Scalar::Int, signed), (Scalar::Uint, unsigned)] {
            let expr = Expr::binary(
                operator,
                Expr::int(-7).bits(scalar),
                Expr::int(3).bits(scalar),
            );
            assert!(instruction(expr).contains(&expected));
        }
    }
    for (comparison, float, signed, unsigned) in [
        (Comparison::Equal, Opcode::Eq, Opcode::Ieq, Opcode::Ieq),
        (Comparison::NotEqual, Opcode::Ne, Opcode::Ine, Opcode::Ine),
        (Comparison::Less, Opcode::Lt, Opcode::Ilt, Opcode::Ult),
        (
            Comparison::GreaterEqual,
            Opcode::Ge,
            Opcode::Ige,
            Opcode::Uge,
        ),
    ] {
        for (scalar, expected) in [
            (Scalar::Float, float),
            (Scalar::Int, signed),
            (Scalar::Uint, unsigned),
        ] {
            let a = Expr::int(4).bits(scalar);
            let b = Expr::int(5).bits(scalar);
            let test = Expr::new(
                Scalar::Int,
                1,
                ExprKind::Compare(comparison, Box::new(a.clone()), Box::new(b.clone())),
            );
            let expr = Expr::new(
                scalar,
                1,
                ExprKind::Select(Box::new(test), Box::new(a), Box::new(b)),
            );
            let opcodes = instruction(expr);
            assert!(opcodes.contains(&expected) && opcodes.contains(&Opcode::Movc));
        }
    }
    for (source, dest, opcode) in [
        (Scalar::Float, Scalar::Int, Opcode::Ftoi),
        (Scalar::Float, Scalar::Uint, Opcode::Ftou),
        (Scalar::Int, Scalar::Float, Opcode::Itof),
        (Scalar::Uint, Scalar::Float, Opcode::Utof),
        (Scalar::Int, Scalar::Uint, Opcode::Mov),
    ] {
        assert!(instruction(Expr::int(4).bits(source).convert(dest)).contains(&opcode));
    }
    let not = Expr::new(
        Scalar::Int,
        1,
        ExprKind::Unary(Unary::Not, Box::new(Expr::int(4))),
    );
    assert!(instruction(not).contains(&Opcode::Not));
    assert!(instruction(Expr::int(4).negate()).contains(&Opcode::Ineg));
}

#[test]
fn decodes_every_function() {
    for (function, opcode) in [
        (Function::Abs, Opcode::Mov),
        (Function::Ceil, Opcode::RoundPi),
        (Function::Cos, Opcode::Sincos),
        (Function::DerivativeX, Opcode::DerivRtx),
        (Function::DerivativeY, Opcode::DerivRty),
        (Function::Exp2, Opcode::Exp),
        (Function::Floor, Opcode::RoundNi),
        (Function::Fract, Opcode::Frc),
        (Function::InverseSqrt, Opcode::Rsq),
        (Function::Log2, Opcode::Log),
        (Function::RoundEven, Opcode::RoundNe),
        (Function::Sin, Opcode::Sincos),
        (Function::Sqrt, Opcode::Sqrt),
        (Function::Truncate, Opcode::RoundZ),
        (Function::ToDirect3d, Opcode::Add),
    ] {
        assert!(
            instruction(Expr::call(function, vec![Expr::float(0.25).splat(4)])).contains(&opcode)
        );
    }
    for (width, opcode) in [
        (1, Opcode::Mul),
        (2, Opcode::Dp2),
        (3, Opcode::Dp3),
        (4, Opcode::Dp4),
    ] {
        let value = Expr::float(2.0).splat(width);
        assert!(
            instruction(Expr::call(Function::Dot, vec![value.clone(), value])).contains(&opcode)
        );
    }
    for (function, opcode) in [(Function::Min, Opcode::Min), (Function::Max, Opcode::Max)] {
        assert!(
            instruction(Expr::call(
                function,
                vec![Expr::float(-1.0), Expr::float(1.0)]
            ))
            .contains(&opcode)
        );
    }
}

#[test]
fn links_semantics_and_declares_system_inputs_and_outputs() {
    let mut vertex = module(Stage::Vertex);
    vertex.inputs.push(varying("POSITION", 0, 3));
    vertex.outputs = vec![varying("TEXCOORD", 1, 4), varying("COLOR", 0, 3)];
    vertex.body = vec![
        Statement::Let(0, Expr::read(Place::VertexId, Type::new(Scalar::Uint, 1))),
        Statement::Let(1, Expr::read(Place::InstanceId, Type::new(Scalar::Uint, 1))),
    ];
    let mut pixel = module(Stage::Pixel);
    pixel.inputs = vec![varying("COLOR", 0, 3), varying("TEXCOORD", 1, 2)];
    pixel.inputs[0].flat = true;
    pixel.inputs[1].centroid = true;
    pixel.outputs.push(varying("SV_TARGET", 2, 4));
    pixel.body = vec![
        Statement::Let(0, Expr::read(Place::FragCoord, Type::new(Scalar::Float, 4))),
        Statement::Let(
            1,
            Expr::read(Place::GlFragCoord, Type::new(Scalar::Float, 4)),
        ),
        Statement::If(Expr::read(Place::FrontFacing, Type::new(Scalar::Int, 1))),
        Statement::Assign {
            place: Place::FragDepth,
            components: vec![0],
            value: Expr::float(0.5),
        },
        Statement::Else,
        Statement::Discard,
        Statement::EndIf,
    ];
    let emitted = emit(&vertex, &pixel, &Options::default()).unwrap();
    let vs = signature(&emitted.vertex, *b"ISGN");
    assert_eq!(
        vs.elements
            .iter()
            .map(|item| item.system)
            .collect::<Vec<_>>(),
        [
            SignatureSemantic::None,
            SignatureSemantic::VertexId,
            SignatureSemantic::InstanceId
        ]
    );
    assert_eq!(emitted.vertex.inputs, vertex.inputs);
    let vs = signature(&emitted.vertex, *b"OSGN");
    let ps = signature(&emitted.pixel, *b"ISGN");
    for (v, p) in vs.elements.iter().zip(&ps.elements) {
        assert_eq!(
            (&v.name, v.index, v.register),
            (&p.name, p.index, p.register)
        );
    }
    assert_eq!(
        ps.elements.last().unwrap().system,
        SignatureSemantic::IsFrontFace
    );
    let ps = signature(&emitted.pixel, *b"OSGN");
    assert_eq!(ps.elements[0].register, Some(2));
    assert_eq!(ps.elements[1].system, SignatureSemantic::Depth);
    assert_eq!(ps.elements[1].register, None);
    assert_eq!(emitted.pixel.buffers[0].members[0].name, "_ScreenParams");
    pixel.inputs.push(varying("NORMAL", 0, 3));
    assert!(emit(&vertex, &pixel, &Options::default()).is_err());
}

#[test]
fn decodes_control_flow_and_reuses_short_lived_temporaries() {
    let vertex = module(Stage::Vertex);
    let mut pixel = module(Stage::Pixel);
    pixel.body.extend([
        Statement::Loop,
        Statement::Switch(Expr::int(1)),
        Statement::Case(1),
        Statement::If(Expr::int(1)),
        Statement::Break,
        Statement::Else,
        Statement::Continue,
        Statement::EndIf,
        Statement::Default,
        Statement::Discard,
        Statement::Break,
        Statement::EndSwitch,
        Statement::Break,
        Statement::EndLoop,
    ]);
    for id in 0..5000 {
        let value = Expr::binary(Binary::Add, Expr::float(2.0), Expr::float(3.0));
        pixel.body.push(Statement::Let(id, value));
    }
    let output = emit(&vertex, &pixel, &Options::default()).unwrap();
    let bytecode = program(&output.pixel);
    let opcodes: Vec<_> = bytecode
        .instructions
        .iter()
        .filter_map(|instruction| {
            if let Instruction::Operation(operation) = instruction {
                Some(operation.opcode)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        opcodes[..13],
        [
            Opcode::Loop,
            Opcode::Switch,
            Opcode::Case,
            Opcode::If,
            Opcode::Break,
            Opcode::Else,
            Opcode::Continue,
            Opcode::Endif,
            Opcode::Default,
            Opcode::Discard,
            Opcode::Break,
            Opcode::Endswitch,
            Opcode::Break,
        ]
    );
    assert_eq!(opcodes.last(), Some(&Opcode::Ret));
    assert!(
        bytecode
            .instructions
            .contains(&Instruction::Declaration(Declaration::Temps(2)))
    );
    pixel.body.push(Statement::EndLoop);
    assert!(emit(&vertex, &pixel, &Options::default()).is_err());
    pixel.body = (0..4097)
        .map(|register| {
            Statement::Let(
                register,
                Expr::read(
                    Place::Temp {
                        register,
                        int: true,
                    },
                    Type::new(Scalar::Uint, 1),
                ),
            )
        })
        .collect();
    assert!(emit(&vertex, &pixel, &Options::default()).is_err());
}

#[test]
fn packs_uniforms_merges_register_types_and_indexes_buffers() {
    let vertex = module(Stage::Vertex);
    let mut pixel = module(Stage::Pixel);
    let uniform = |name: &str, columns, is_matrix, array_size| Uniform {
        name: name.into(),
        scalar: Scalar::Float,
        columns,
        is_matrix,
        array_size,
    };
    pixel.uniforms = vec![
        uniform("xyz", 3, false, 0),
        uniform("alpha", 1, false, 0),
        uniform("array", 2, false, 2),
        uniform("matrix", 4, true, 1),
        uniform("named", 2, false, 0),
    ];
    pixel.blocks = vec![Block {
        name: "Instances".into(),
        rows: 3,
    }];
    pixel.indexable = vec![(0, 2)];
    pixel.immediates = vec![[1, 2, 3, 4]];
    let temp = |int| Place::Temp {
        register: 1024,
        int,
    };
    let dynamic = || Expr::read(temp(true), Type::new(Scalar::Uint, 1));
    let array = || Place::Indexable {
        register: 0,
        row: Box::new(dynamic()),
    };
    pixel.body = vec![
        Statement::Assign {
            place: temp(true),
            components: vec![0],
            value: Expr::int(1),
        },
        Statement::Assign {
            place: temp(false),
            components: vec![2],
            value: Expr::float(3.0),
        },
        Statement::Assign {
            place: array(),
            components: vec![2],
            value: Expr::float(4.0),
        },
        Statement::Let(0, Expr::read(array(), Type::new(Scalar::Float, 4))),
        Statement::Let(
            1,
            Expr::read(
                Place::Immediates(Box::new(Expr::int(0))),
                Type::new(Scalar::Uint, 4),
            ),
        ),
        Statement::Let(
            2,
            Expr::read(
                Place::Uniform {
                    uniform: 2,
                    row: Some(Box::new(dynamic())),
                },
                Type::new(Scalar::Float, 2),
            ),
        ),
        Statement::Let(
            3,
            Expr::read(
                Place::Block {
                    block: 0,
                    row: Box::new(dynamic()),
                },
                Type::new(Scalar::Float, 4),
            ),
        ),
    ];
    let opts = Options {
        layouts: vec![SharedBuffer {
            layout: BufferLayout {
                slot: 0,
                name: "Known".into(),
                members: vec![MemberLayout {
                    name: "named".into(),
                    offset: 32,
                    scalar: Scalar::Float,
                    columns: 2,
                    is_matrix: false,
                    array_size: 0,
                }],
                element_rows: None,
            },
            size: 128,
        }],
        ..Options::default()
    };
    let stage = emit(&vertex, &pixel, &opts).unwrap().pixel;
    assert_eq!(
        stage
            .buffers
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["$Globals", "Known", "Instances"]
    );
    assert_eq!(stage.buffers[1].size, 128);
    assert_eq!(stage.buffers[1].members[0].offset, 32);
    assert_eq!(
        stage.buffers[0]
            .members
            .iter()
            .map(|item| item.offset)
            .collect::<Vec<_>>(),
        [0, 12, 16, 48]
    );
    assert_eq!(stage.buffers[0].size, 112);
    assert_eq!(stage.buffers[2].element_rows, Some(3));
    let mut camera_pixel = module(Stage::Pixel);
    camera_pixel.body.push(Statement::Let(
        0,
        Expr::read(Place::GlFragCoord, Type::new(Scalar::Float, 4)),
    ));
    let camera_opts = Options {
        layouts: vec![SharedBuffer {
            layout: BufferLayout {
                slot: 0,
                name: "UnityPerCamera".into(),
                members: Vec::new(),
                element_rows: None,
            },
            size: 128,
        }],
        ..Options::default()
    };
    assert!(emit(&vertex, &camera_pixel, &camera_opts).is_err());
    let body = program(&stage).instructions;
    assert!(body.contains(&Instruction::ImmediateConstantBuffer(
        pixel.immediates.clone()
    )));
    assert!(
        body.contains(&Instruction::Declaration(Declaration::IndexableTemp {
            register: 0,
            count: 2,
            components: 4
        }))
    );
    let moves: Vec<_> = body
        .iter()
        .filter_map(|item| match item {
            Instruction::Operation(op) if op.opcode == Opcode::Mov => Some(op),
            _ => None,
        })
        .collect();
    assert_eq!(moves[0].operands[0].kind, moves[1].operands[0].kind);
    assert!(moves.iter().flat_map(|op| &op.operands).any(|operand| matches!(&operand.kind,
        OperandKind::Register { file: RegisterFile::ConstantBuffer, indices }
        if matches!(indices.as_slice(), [Index::Immediate(0), Index::Relative { offset: Some(1), .. }]))));
    pixel.uniforms[2].array_size = 4097;
    assert!(emit(&vertex, &pixel, &opts).is_err());
}

#[test]
fn decodes_texture_modes_and_structured_loads() {
    let vertex = module(Stage::Vertex);
    for (mode, opcode) in [
        (SampleMode::Implicit, Opcode::Sample),
        (SampleMode::Bias(Expr::float(1.0)), Opcode::SampleB),
        (SampleMode::Level(Expr::float(1.0)), Opcode::SampleL),
        (
            SampleMode::Gradient(Expr::float(1.0).splat(2), Expr::float(2.0).splat(2)),
            Opcode::SampleD,
        ),
        (
            SampleMode::CompareLevelZero(Expr::float(0.5)),
            Opcode::SampleCLz,
        ),
        (SampleMode::Compare(Expr::float(0.5)), Opcode::SampleC),
        (SampleMode::Fetch(Expr::int(0)), Opcode::Ld),
    ] {
        let mut pixel = module(Stage::Pixel);
        let shadow = matches!(
            mode,
            SampleMode::Compare(_) | SampleMode::CompareLevelZero(_)
        );
        let coordinates = if matches!(mode, SampleMode::Fetch(_)) {
            Expr::int(0)
        } else {
            Expr::float(0.0)
        }
        .splat(3);
        pixel.textures.push(Texture {
            name: "test".into(),
            shape: TextureShape::D2Array,
            shadow,
        });
        pixel.buffers.push((0, "words".into()));
        let index = Expr::binary(Binary::Multiply, Expr::int(2), Expr::int(8));
        pixel.body = vec![
            Statement::Let(
                0,
                Expr::new(
                    Scalar::Float,
                    if shadow { 1 } else { 4 },
                    ExprKind::Sample(Box::new(Sample {
                        texture: 0,
                        coordinates,
                        mode,
                        offset: Some([1, -1, 0]),
                    })),
                ),
            ),
            Statement::Let(
                1,
                Expr::new(
                    Scalar::Int,
                    4,
                    ExprKind::TextureSize {
                        texture: 0,
                        level: Box::new(Expr::int(0)),
                    },
                ),
            ),
            Statement::Let(
                2,
                Expr::read(
                    Place::Word {
                        buffer: 0,
                        index: Box::new(index),
                    },
                    Type::new(Scalar::Uint, 1),
                ),
            ),
        ];
        let stage = emit(&vertex, &pixel, &Options::default()).unwrap().pixel;
        assert_eq!(stage.textures[0].register, 1);
        assert_eq!(
            stage.textures[0].sampler,
            (opcode != Opcode::Ld).then_some(0)
        );
        let bytecode = program(&stage);
        assert_eq!(bytecode.major, 5);
        let ops: Vec<_> = bytecode
            .instructions
            .iter()
            .filter_map(|item| match item {
                Instruction::Operation(op) => Some(op),
                _ => None,
            })
            .collect();
        assert_eq!(
            ops.iter().find(|op| op.opcode == opcode).unwrap().offsets,
            Some([1, -1, 0])
        );
        assert!(ops.iter().any(|op| op.opcode == Opcode::Resinfo));
        assert_eq!(
            ops.iter()
                .find(|op| op.opcode == Opcode::LdStructured)
                .unwrap()
                .shape
                .unwrap()
                .stride,
            32
        );
    }
}

#[test]
fn matches_the_two_unity_stereo_interfaces() {
    let mut vertex = module(Stage::Vertex);
    let mut pixel = module(Stage::Pixel);
    let eye = Expr::read(Place::Eye, Type::new(Scalar::Int, 1));
    vertex.body = vec![
        Statement::Let(0, Expr::read(Place::InstanceId, Type::new(Scalar::Uint, 1))),
        Statement::Let(
            1,
            Expr::read(
                Place::StereoMatrix {
                    name: "unity_StereoMatrixVP",
                    row: Box::new(Expr::binary(Binary::Multiply, eye.clone(), Expr::int(4))),
                },
                Type::new(Scalar::Float, 4),
            ),
        ),
    ];
    pixel.textures.push(Texture {
        name: "Screen".into(),
        shape: TextureShape::D2Array,
        shadow: false,
    });
    pixel.body.push(Statement::Let(
        0,
        Expr::new(
            Scalar::Float,
            4,
            ExprKind::Sample(Box::new(Sample {
                texture: 0,
                coordinates: Expr::vector(vec![
                    Expr::float(0.5).splat(2),
                    eye.convert(Scalar::Float),
                ]),
                mode: SampleMode::Implicit,
                offset: None,
            })),
        ),
    ));
    assert!(emit(&vertex, &pixel, &Options::default()).is_err());
    for stereo in [Stereo::Instanced, Stereo::SinglePass] {
        let emitted = emit(
            &vertex,
            &pixel,
            &Options {
                stereo,
                screen_textures: vec!["Screen".into()],
                ..Options::default()
            },
        )
        .unwrap();
        let vs = signature(&emitted.vertex, *b"OSGN");
        let ps = signature(&emitted.pixel, *b"ISGN");
        let chunks = dxbc::chunks(&emitted.vertex.container).unwrap();
        let feature = chunks.iter().find(|chunk| chunk.tag == *b"SFI0");
        let globals = emitted
            .vertex
            .buffers
            .iter()
            .find(|buffer| buffer.name == "UnityStereoGlobals")
            .unwrap();
        assert_eq!(globals.size, 1088);
        assert_eq!(globals.members[0].offset, 24 * 16);
        let vertex = program(&emitted.vertex);
        let pixel = program(&emitted.pixel);
        assert_eq!(vertex.major, 4);
        if stereo == Stereo::Instanced {
            assert_eq!(feature.unwrap().data, 0x2000_u64.to_le_bytes());
            assert_eq!(vs.elements[1].register, ps.elements[0].register);
            assert_eq!(
                ps.elements[0].system,
                SignatureSemantic::RenderTargetArrayIndex
            );
            for opcode in [Opcode::And, Opcode::Ushr] {
                assert!(
                    vertex.instructions.iter().any(
                        |item| matches!(item, Instruction::Operation(op) if op.opcode == opcode)
                    )
                );
            }
            assert_eq!(
                emitted.pixel.textures[0].texture.shape,
                TextureShape::D2Array
            );
        } else {
            assert!(feature.is_none());
            assert!(ps.elements.is_empty());
            assert_eq!(emitted.pixel.textures[0].texture.shape, TextureShape::D2);
            assert!(
                emitted
                    .pixel
                    .buffers
                    .iter()
                    .any(|buffer| buffer.name == "UnityStereoEyeIndex")
            );
            assert!(pixel.instructions.iter().any(
                |item| matches!(item, Instruction::Operation(op) if op.opcode == Opcode::Mad)
            ));
        }
    }
}

#[test]
fn folds_modifiers_into_immediates() {
    let mut instruction = Instruction::Operation(Operation::new(
        Opcode::Add,
        vec![
            Operand {
                negate: true,
                ..super::float(1.5)
            },
            Operand {
                absolute: true,
                ..super::float(-2.0)
            },
        ],
    ));
    super::fold_modifiers(&mut instruction);
    let Instruction::Operation(operation) = instruction else {
        panic!("not an operation");
    };
    assert_eq!(operation.operands, [super::float(-1.5), super::float(2.0)]);
}

#[test]
fn materializes_float_modifiers_before_bitwise_and_sample_ops() {
    let mut vertex = module(Stage::Vertex);
    vertex.outputs.push(varying("TEXCOORD", 0, 2));
    let mut pixel = module(Stage::Pixel);
    pixel.inputs.push(varying("TEXCOORD", 0, 2));
    pixel.textures.push(Texture {
        name: "tex".into(),
        shape: TextureShape::D2,
        shadow: false,
    });
    let uv = Expr::read(Place::Input(0), Type::new(Scalar::Float, 2));
    let x = Expr::new(
        Scalar::Float,
        1,
        ExprKind::Swizzle(Box::new(uv.clone()), vec![0]),
    );
    pixel.body = vec![
        Statement::Let(
            0,
            Expr::binary(Binary::Add, x.negate().bits(Scalar::Int), Expr::int(1)),
        ),
        Statement::Let(
            1,
            Expr::new(
                Scalar::Float,
                4,
                ExprKind::Sample(Box::new(Sample {
                    texture: 0,
                    coordinates: uv.negate(),
                    mode: SampleMode::Implicit,
                    offset: None,
                })),
            ),
        ),
    ];
    let emitted = emit(&vertex, &pixel, &Options::default()).unwrap();
    let ops: Vec<_> = program(&emitted.pixel)
        .instructions
        .into_iter()
        .filter_map(|item| match item {
            Instruction::Operation(op) => Some(op),
            _ => None,
        })
        .collect();
    let iadd_index = ops.iter().position(|op| op.opcode == Opcode::Iadd).unwrap();
    let iadd = &ops[iadd_index];
    assert!(iadd.operands.iter().all(|op| !op.negate && !op.absolute));
    assert!(ops[..iadd_index].iter().any(|op| {
        op.opcode == Opcode::Mov && op.operands.iter().any(|operand| operand.negate)
    }));

    let sample_index = ops
        .iter()
        .position(|op| op.opcode == Opcode::Sample)
        .unwrap();
    let sample = &ops[sample_index];
    assert!(sample.operands.iter().all(|op| !op.negate && !op.absolute));
    assert!(ops[iadd_index + 1..sample_index].iter().any(|op| {
        op.opcode == Opcode::Mov && op.operands.iter().any(|operand| operand.negate)
    }));
}

#[test]
fn reserves_render_target_array_index_before_front_face() {
    let mut vertex = module(Stage::Vertex);
    vertex.outputs.push(varying("TEXCOORD", 0, 2));
    let mut pixel = module(Stage::Pixel);
    pixel.inputs.push(varying("TEXCOORD", 0, 2));
    pixel.body.push(Statement::Let(
        0,
        Expr::read(Place::FrontFacing, Type::new(Scalar::Int, 1)),
    ));
    let emitted = emit(
        &vertex,
        &pixel,
        &Options {
            stereo: Stereo::Instanced,
            ..Options::default()
        },
    )
    .unwrap();
    let vs = signature(&emitted.vertex, *b"OSGN");
    let ps = signature(&emitted.pixel, *b"ISGN");
    let slice = vs
        .elements
        .iter()
        .find(|item| item.system == SignatureSemantic::RenderTargetArrayIndex)
        .unwrap()
        .register
        .unwrap();
    let front_face = ps
        .elements
        .iter()
        .find(|item| item.system == SignatureSemantic::IsFrontFace)
        .unwrap()
        .register
        .unwrap();
    assert_eq!(front_face, slice + 1);
}

#[test]
fn enforces_shader_model_signature_register_limits() {
    let make_vertex = |count: u32| {
        let mut vertex = module(Stage::Vertex);
        for index in 0..count {
            vertex.outputs.push(varying("TEXCOORD", index, 4));
        }
        vertex
    };
    let pixel = module(Stage::Pixel);
    let sm4 = Options {
        shader_model_5: false,
        ..Options::default()
    };
    let sm5 = Options {
        shader_model_5: true,
        ..Options::default()
    };
    assert!(emit(&make_vertex(15), &pixel, &sm4).is_ok());
    assert!(matches!(
        emit(&make_vertex(16), &pixel, &sm4),
        Err(bundle_fairy_core::Error::Unsupported(_))
    ));
    assert!(emit(&make_vertex(31), &pixel, &sm5).is_ok());
    assert!(matches!(
        emit(&make_vertex(32), &pixel, &sm5),
        Err(bundle_fairy_core::Error::Unsupported(_))
    ));
}
