//! Geometry shaders, and the stages before them.

use super::*;
use crate::sm5::OutputTopology;

fn declare(declaration: Declaration) -> Instruction {
    Instruction::Declaration(declaration)
}

fn float4(name: &str, number: u32) -> SignatureElement {
    SignatureElement {
        component: ComponentType::Float,
        mask: ComponentMask::ALL,
        ..element(name, SignatureSemantic::None, number, 0)
    }
}

fn shader(
    stage: Stage,
    [inputs, outputs]: [Vec<SignatureElement>; 2],
    mut code: Vec<Instruction>,
) -> Vec<u8> {
    code.push(operation(Opcode::Ret, vec![]));
    let program = Program {
        stage,
        major: 5,
        minor: 0,
        instructions: code,
    };
    let encode = |elements| {
        let layout = SignatureLayout::Basic;
        Signature { layout, elements }.encode().unwrap()
    };
    let (inputs, outputs) = (encode(inputs), encode(outputs));
    let chunk = |tag: &[u8; 4], data| Chunk { tag: *tag, data };
    dxbc::build(&[
        chunk(b"ISGN", &inputs),
        chunk(b"OSGN", &outputs),
        chunk(b"SHEX", &program.encode().unwrap()),
    ])
    .unwrap()
}

/// Component X of an input that has a place for each vertex, as it is declared
/// for three vertices or read from the first.
fn vertex_input(file: RegisterFile, vertex: u32, number: u32, components: Components) -> Operand {
    let indices = vec![Index::Immediate(vertex), Index::Immediate(number)];
    register(file, indices, components)
}

fn declare_input(file: RegisterFile, number: u32, components: Components) -> Instruction {
    declare(Declaration::Input {
        interpolation: None,
        register: vertex_input(file, 3, number, components),
        system: None,
    })
}

fn declare_output(operand: Operand, system: Option<SystemName>) -> Instruction {
    declare(Declaration::Output {
        register: operand,
        system: system.map(|name| SystemValue {
            system: System::Interpreted,
            name,
        }),
    })
}

/// What a geometry shader declares to turn triangles into at most `vertices`
/// others, each with one float4.
fn triangles(vertices: u32) -> Vec<Instruction> {
    let all = Components::Mask(ComponentMask::ALL);
    vec![
        declare_buffer(0, 1),
        declare_input(RegisterFile::Input, 0, all),
        declare(Declaration::GsInputPrimitive(InputPrimitive::Triangle)),
        declare(Declaration::GsOutputTopology(OutputTopology::TriangleStrip)),
        declare_output(output(0), None),
        declare(Declaration::GsMaxOutputVertices(vertices)),
    ]
}

/// Adds `code` to what [`triangles`] declares.
fn geometry(vertices: u32, code: Vec<Instruction>) -> Vec<u8> {
    let signatures = [vec![float4("DATA", 0)], vec![float4("DATA", 0)]];
    let code = [triangles(vertices), code].concat();
    shader(Stage::Geometry, signatures, code)
}

fn simple(opcode: Opcode) -> Instruction {
    operation(opcode, vec![])
}

/// `mov o0.xyzw, cb0[0].x`, where that is the eye.
fn show_eye() -> Instruction {
    operation(Opcode::Mov, vec![output(0), eye_index(0)])
}

fn input() -> StereoInput {
    StereoInput {
        eye_register: 1,
        geometry: true,
        eye_buffer: Some(0),
        ..Default::default()
    }
}

/// Emits one vertex.
pub(super) fn example() -> Vec<u8> {
    geometry(3, vec![show_eye(), simple(Opcode::Emit)])
}

fn has_features(container: &[u8]) -> bool {
    let chunks = dxbc::chunks(container).unwrap();
    chunks.iter().any(|chunk| &chunk.tag == b"SFI0")
}

#[test]
fn a_geometry_shader_writes_the_slice_before_every_emit() {
    let code = vec![
        simple(Opcode::Loop),
        show_eye(),
        simple(Opcode::Emit),
        simple(Opcode::Endloop),
        show_eye(),
        simple(Opcode::Emitthencut),
    ];
    let output = instance(&geometry(3, code), &input()).unwrap();
    let expected = [
        "dcl_input v[3][0].xyzw",
        "dcl_inputprimitive triangle",
        "dcl_outputtopology trianglestrip",
        "dcl_output o0.xyzw",
        // Direct3D gives an output to the stream declared before it.
        "dcl_output_siv o1.x, rendertarget_array_index",
        "dcl_maxout 3",
        "dcl_input v[3][1].x",
        "dcl_temps 1",
        "mov r0.x, v[0][1].x",
        "loop",
        "mov o0.xyzw, r0.x",
        "mov o1.x, r0.x",
        "emit",
        "endloop",
        "mov o0.xyzw, r0.x",
        "mov o1.x, r0.x",
        "emit_then_cut",
        "ret",
    ];
    check(&output, &expected);
    // That flag is for the other stages.
    assert!(!has_features(&output.container));
    let chunks = dxbc::chunks(&output.container).unwrap();
    let last = |tag: &[u8; 4]| {
        let chunk = chunks.iter().find(|chunk| &chunk.tag == tag).unwrap();
        let signature = Signature::decode(*tag, chunk.data).unwrap();
        signature.elements.last().unwrap().clone()
    };
    assert_eq!(last(b"ISGN").name, EYE_SEMANTIC);
    let slice = SignatureSemantic::RenderTargetArrayIndex;
    assert_eq!(last(b"OSGN").system, slice);
    assert!(writes_slice(&output.container).unwrap());
}

#[test]
fn the_eye_comes_before_inputs_without_a_register() {
    // Game Porting Toolkit crashes if it follows the primitive's number.
    let primitive = SignatureElement {
        register: None,
        system: SignatureSemantic::PrimitiveId,
        ..x("SV_PrimitiveID", 0)
    };
    let signatures = [vec![float4("DATA", 0), primitive], vec![float4("DATA", 0)]];
    let code = [triangles(3), vec![show_eye(), simple(Opcode::Emit)]].concat();
    let output = instance(&shader(Stage::Geometry, signatures, code), &input()).unwrap();
    let chunks = dxbc::chunks(&output.container).unwrap();
    let inputs = chunks.iter().find(|chunk| &chunk.tag == b"ISGN").unwrap();
    let inputs = Signature::decode(*b"ISGN", inputs.data).unwrap();
    let names: Vec<_> = inputs.elements.iter().map(|item| &item.name[..]).collect();
    assert_eq!(names, ["DATA", EYE_SEMANTIC, "SV_PrimitiveID"]);
}

#[test]
fn stages_before_a_geometry_shader_only_pass_the_eye_on() {
    for stage in [Stage::Vertex, Stage::Domain] {
        let input = StereoInput {
            tessellated: stage == Stage::Domain,
            ..input()
        };
        let program = container(stage, vec![declare_buffer(0, 1), show_eye()]);
        let output = instance(&program, &input).unwrap();
        let text = text(&output.container);
        assert!(text.contains("dcl_output o1.x"), "{text}");
        assert!(text.contains("mov o1.x, r0.x"), "{text}");
        assert!(!text.contains("rendertarget_array_index"), "{text}");
        assert!(!writes_slice(&output.container).unwrap());
        assert!(!has_features(&output.container));
    }
}

#[test]
fn refuses_geometry_shaders_it_cannot_make_instanced() {
    let stream = |number| {
        let indices = vec![Index::Immediate(number)];
        let register = register(RegisterFile::Stream, indices, Components::None);
        declare(Declaration::Stream(register))
    };
    let slice = declare_output(
        write(RegisterFile::Output, 1, Component::X),
        Some(SystemName::RenderTargetArrayIndex),
    );
    // Direct3D allows 1024 values in all, and each vertex gets a fifth one.
    let most = 1024 / 5;
    let emit = |more: Vec<Instruction>| [more, vec![show_eye(), simple(Opcode::Emit)]].concat();
    assert!(instance(&geometry(most, emit(vec![stream(0)])), &input()).is_ok());
    for (vertices, more, reason) in [
        (most + 1, vec![], "too many output values"),
        (3, vec![stream(0), stream(1)], "several output streams"),
        (
            3,
            vec![declare(Declaration::GsInstances(2))],
            "geometry shader instances",
        ),
        (3, vec![slice], "already uses render target slices"),
    ] {
        match instance(&geometry(vertices, emit(more)), &input()) {
            Err(Error::Unsupported(why)) => assert!(why.contains(reason), "{why}"),
            other => panic!("{reason}: {other:?}"),
        }
    }
}

// Back to single-pass

fn x(name: &str, number: u32) -> SignatureElement {
    element(name, SignatureSemantic::None, number, 0b0001)
}

/// The instance id that Unity passes on, from the first vertex.
fn instance_id(file: RegisterFile) -> Operand {
    vertex_input(file, 0, 1, Components::Select(Component::X))
}

fn temp(component: Component) -> Operand {
    write(RegisterFile::Temp, 0, component)
}

/// A geometry shader as Unity makes them for instanced stereo: the instance id
/// is in `v[3][1].x`, the vertex shader's eye in `v[3][2].x`, and the slice in
/// `o1.y`, next to the instance id.
fn by_unity(code: Vec<Instruction>) -> Vec<u8> {
    let slice = SignatureElement {
        mask: mask(Component::Y),
        ..element(
            "SV_RenderTargetArrayIndex",
            SignatureSemantic::RenderTargetArrayIndex,
            1,
            0b1101,
        )
    };
    let signatures = [
        vec![
            float4("DATA", 0),
            x("SV_InstanceID", 1),
            x("BLENDINDICES", 2),
        ],
        vec![float4("DATA", 0), x("SV_InstanceID", 1), slice],
    ];
    let mut declarations = triangles(3);
    // The eye comes from the instance id alone.
    declarations.remove(0);
    let at = declarations.len() - 1;
    let y = write(RegisterFile::Output, 1, Component::Y);
    declarations.splice(
        at..at,
        [
            declare_output(write(RegisterFile::Output, 1, Component::X), None),
            declare_output(y, Some(SystemName::RenderTargetArrayIndex)),
        ],
    );
    declarations.insert(
        1,
        declare_input(RegisterFile::Input, 1, Components::Mask(mask(Component::X))),
    );
    declarations.insert(
        2,
        declare_input(RegisterFile::Input, 2, Components::Mask(mask(Component::X))),
    );
    declarations.insert(3, declare(Declaration::Temps(1)));
    shader(Stage::Geometry, signatures, [declarations, code].concat())
}

#[test]
fn takes_unitys_eye_out_of_a_geometry_shader() {
    let id = || instance_id(RegisterFile::Input);
    let r0 = |component| read(RegisterFile::Temp, 0, component);
    let code = vec![
        operation(Opcode::And, vec![temp(Component::X), scalar(1), id()]),
        operation(
            Opcode::Bfi,
            vec![temp(Component::Y), scalar(1), scalar(2), id(), scalar(0)],
        ),
        operation(Opcode::Ushr, vec![temp(Component::Z), id(), scalar(1)]),
        operation(
            Opcode::Mov,
            vec![
                output(0),
                swizzle(RegisterFile::Temp, vec![Index::Immediate(0)]),
            ],
        ),
        operation(
            Opcode::Mov,
            vec![write(RegisterFile::Output, 1, Component::X), id()],
        ),
        operation(
            Opcode::Mov,
            vec![
                write(RegisterFile::Output, 1, Component::Y),
                r0(Component::X),
            ],
        ),
        simple(Opcode::Emit),
    ];
    let sp = single_pass(&by_unity(code), &SinglePassInput::default()).unwrap();
    assert_eq!(sp.added_eye, Some(0));
    let text = text(&sp.container);
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|line| line.contains(" r0.x,"))
        .unwrap();
    let expected = [
        "mov r0.x, cb0[0].x",
        "ishl r0.y, cb0[0].x, l(2)",
        "mov r0.z, v[0][1].x",
        "mov o0.xyzw, r0.xyzw",
        // That is still the instance, without the eye.
        "mov o1.x, v[0][1].x",
        "emit",
        "ret",
    ];
    assert_eq!(lines[at..], expected);
    assert!(!text.contains("o1.y"), "{text}");
    assert!(!text.contains("rendertarget_array_index"), "{text}");
}

#[test]
fn rebuilds_unitys_instance_id_in_a_geometry_shader() {
    let id = instance_id(RegisterFile::Input);
    let code = vec![
        operation(Opcode::Iadd, vec![temp(Component::X), id, scalar(3)]),
        show_eye_from(Component::X),
        simple(Opcode::Emit),
    ];
    let sp = single_pass(&by_unity(code), &SinglePassInput::default()).unwrap();
    let text = text(&sp.container);
    assert!(text.contains("ishl r1.x, v[0][1].x, l(1)"), "{text}");
    assert!(text.contains("or r1.x, r1.x, cb0[0].x"), "{text}");
    assert!(text.contains("iadd r0.x, r1.x, l(3)"), "{text}");
}

fn show_eye_from(component: Component) -> Instruction {
    let source = read(RegisterFile::Temp, 0, component);
    operation(Opcode::Mov, vec![output(0), source])
}

#[test]
fn a_domain_shader_uses_the_eye_and_passes_the_instance_on() {
    let signature = || vec![float4("DATA", 0), x("SV_InstanceID", 1)];
    let file = RegisterFile::InputControlPoint;
    let one = Components::Mask(mask(Component::X));
    let pass_on = write(RegisterFile::Output, 1, Component::X);
    let code = vec![
        declare(Declaration::InputControlPoints(3)),
        declare_input(file, 1, one),
        declare_output(output(0), None),
        declare_output(pass_on.clone(), None),
        declare(Declaration::Temps(1)),
        operation(
            Opcode::And,
            vec![temp(Component::X), scalar(1), instance_id(file)],
        ),
        show_eye_from(Component::X),
        operation(Opcode::Mov, vec![pass_on, instance_id(file)]),
    ];
    let program = shader(Stage::Domain, [signature(), signature()], code);
    let sp = single_pass(&program, &SinglePassInput::default()).unwrap();
    assert_eq!(sp.added_eye, Some(0));
    let text = text(&sp.container);
    assert!(text.contains("mov r0.x, cb0[0].x"), "{text}");
    assert!(text.contains("mov o1.x, vicp[0][1].x"), "{text}");
}

#[test]
fn refuses_a_hull_control_point_phase_in_both_directions() {
    let signature = || vec![float4("DATA", 0), x("SV_InstanceID", 1)];
    // This phase reads its inputs from another register file than the others.
    let id = instance_id(RegisterFile::Input);
    let code = vec![
        simple(Opcode::HsControlPointPhase),
        declare(Declaration::Temps(1)),
        operation(Opcode::And, vec![temp(Component::X), id, scalar(1)]),
        show_eye_from(Component::X),
    ];
    let program = shader(Stage::Hull, [signature(), signature()], code);
    let back = single_pass(&program, &SinglePassInput::default()).map(|_| ());
    for result in [instance(&program, &input()).map(|_| ()), back] {
        match result {
            Err(Error::Unsupported(why)) => assert!(why.contains("control point phase"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn geometry_shaders_survive_a_round_trip() {
    let spi = instance(&example(), &input()).unwrap();
    let sp = single_pass(&spi.container, &SinglePassInput::default()).unwrap();
    assert_eq!(sp.added_eye, Some(0));
    let text = text(&sp.container);
    assert!(text.contains("mov r0.x, cb0[0].x"), "{text}");
    assert!(text.contains("mov o0.xyzw, r0.x"), "{text}");
    assert!(!text.contains("][1]"), "the eye is no input: {text}");
    assert!(!text.contains("o1"), "{text}");
    assert_eq!(text.matches("emit").count(), 1);
}

#[test]
fn refuses_a_slice_written_together_with_another_output() {
    let both = register(
        RegisterFile::Output,
        vec![Index::Immediate(1)],
        Components::Mask(ComponentMask::from_bits(0b0011)),
    );
    let source = swizzle(RegisterFile::Temp, vec![Index::Immediate(0)]);
    let code = vec![
        operation(Opcode::Mov, vec![both, source]),
        simple(Opcode::Emit),
    ];
    match single_pass(&by_unity(code), &SinglePassInput::default()) {
        Err(Error::Unsupported(why)) => assert!(why.contains("combined output write"), "{why}"),
        other => panic!("{other:?}"),
    }
}

// Which instance a program draws

/// A vertex shader that passes its instance id on, and with it the eye.
fn passes_instance() -> Vec<u8> {
    let id = SignatureElement {
        system: SignatureSemantic::InstanceId,
        ..x("SV_InstanceID", 1)
    };
    let declaration = Declaration::Input {
        interpolation: None,
        register: write(RegisterFile::Input, 1, Component::X),
        system: Some(SystemValue {
            system: System::Generated,
            name: SystemName::InstanceId,
        }),
    };
    let pass_on = write(RegisterFile::Output, 1, Component::X);
    let code = vec![
        declare(declaration),
        declare_output(output(0), None),
        declare_output(pass_on.clone(), None),
        declare(Declaration::Temps(1)),
        operation(
            Opcode::Iadd,
            vec![
                temp(Component::X),
                read(RegisterFile::Input, 1, Component::X),
                scalar(3),
            ],
        ),
        show_eye_from(Component::X),
        operation(
            Opcode::Mov,
            vec![pass_on, read(RegisterFile::Input, 1, Component::X)],
        ),
    ];
    let signatures = [
        vec![float4("DATA", 0), id],
        vec![float4("DATA", 0), x("SV_InstanceID", 1)],
    ];
    shader(Stage::Vertex, signatures, code)
}

/// A stage that adds 3 to the instance id of the stage before.
pub(super) fn uses_instance(stage: Stage) -> Vec<u8> {
    let file = match stage {
        Stage::Domain => RegisterFile::InputControlPoint,
        _ => RegisterFile::Input,
    };
    let (id, declaration) = if stage == Stage::Pixel {
        let register = write(file, 1, Component::X);
        let interpolation = Some(Interpolation::Constant);
        let system = None;
        let declaration = Declaration::Input {
            interpolation,
            register,
            system,
        };
        (read(file, 1, Component::X), declare(declaration))
    } else {
        let one = Components::Mask(mask(Component::X));
        (instance_id(file), declare_input(file, 1, one))
    };
    let mut code = vec![declaration];
    match stage {
        Stage::Domain => code.push(declare(Declaration::InputControlPoints(3))),
        Stage::Geometry => code.extend(triangles(3).split_off(2)),
        _ => {}
    }
    if stage != Stage::Geometry {
        code.push(declare_output(output(0), None));
    }
    code.extend([
        declare(Declaration::Temps(1)),
        operation(Opcode::Iadd, vec![temp(Component::X), id, scalar(3)]),
        show_eye_from(Component::X),
    ]);
    if stage == Stage::Geometry {
        code.push(simple(Opcode::Emit));
    }
    let signatures = [
        vec![float4("DATA", 0), x("SV_InstanceID", 1)],
        vec![float4("DATA", 0)],
    ];
    shader(stage, signatures, code)
}

#[test]
fn stages_get_the_whole_instance_id_as_unity_passes_it() {
    let input = StereoInput {
        eye_register: 2,
        ..Default::default()
    };
    let output = instance(&passes_instance(), &input).unwrap();
    let vertex = text(&output.container);
    assert!(vertex.contains("ushr r1.z, v1.x, l(1)"), "{vertex}");
    assert!(vertex.contains("iadd r0.x, r1.z, l(3)"), "{vertex}");
    assert!(vertex.contains("mov o1.x, v1.x"), "{vertex}");
    for (stage, id) in [
        (Stage::Pixel, "v1.x"),
        (Stage::Domain, "vicp[0][1].x"),
        (Stage::Geometry, "v[0][1].x"),
    ] {
        let input = StereoInput {
            geometry: stage == Stage::Geometry,
            ..input.clone()
        };
        let output = instance(&uses_instance(stage), &input).unwrap();
        let text = text(&output.container);
        let shift = format!("ushr r1.z, {id}, l(1)");
        assert!(text.contains(&shift), "{text}");
        assert!(text.contains("iadd r0.x, r1.z, l(3)"), "{text}");
        // A pixel shader that does not need the eye does not ask for it.
        let has_slice = text.contains("rendertarget_array_index");
        assert_eq!(has_slice, stage != Stage::Pixel, "{text}");
    }
}

#[test]
fn a_round_trip_keeps_the_instance() {
    for stage in [Stage::Pixel, Stage::Domain, Stage::Geometry] {
        let input = StereoInput {
            eye_register: 2,
            geometry: stage == Stage::Geometry,
            ..Default::default()
        };
        let spi = instance(&uses_instance(stage), &input).unwrap();
        let sp = single_pass(&spi.container, &SinglePassInput::default()).unwrap();
        let text = text(&sp.container);
        assert!(text.contains("iadd r0.x, r1.z, l(3)"), "{text}");
        // Halving it undid the doubling, so nothing puts the eye back in.
        assert!(text.contains("mov r1.z, v"), "{text}");
        assert!(!text.contains("ishl"), "{text}");
    }
}

/// Changes the code of a container.
fn edited(container: &[u8], edit: impl FnOnce(&mut Vec<Instruction>)) -> Vec<u8> {
    let chunks = dxbc::chunks(container).unwrap();
    let mut changed = decode_program(&chunks).unwrap();
    edit(&mut changed.instructions);
    let code = changed.encode().unwrap();
    let chunks: Vec<_> = chunks
        .iter()
        .map(|chunk| Chunk {
            tag: chunk.tag,
            data: if &chunk.tag == b"SHEX" {
                &code
            } else {
                chunk.data
            },
        })
        .collect();
    dxbc::build(&chunks).unwrap()
}

/// [`passes_instance`], but with `source` as the instance id of the next stage.
fn makes_up_instance(target: Operand, source: Operand) -> Vec<u8> {
    edited(&passes_instance(), |code| {
        for item in code {
            if let Instruction::Operation(operation) = item
                && operation.opcode == Opcode::Mov
                && operation.operands[1] == read(RegisterFile::Input, 1, Component::X)
            {
                operation.operands = vec![target.clone(), source.clone()];
            }
        }
    })
}

fn in_both_directions(program: &[u8]) -> [Result<Vec<u8>>; 2] {
    let input = StereoInput {
        eye_register: 2,
        ..Default::default()
    };
    [
        instance(program, &input).map(|output| output.container),
        single_pass(program, &SinglePassInput::default()).map(|output| output.container),
    ]
}

#[test]
fn refuses_an_instance_id_that_a_stage_makes_up() {
    let lane = || write(RegisterFile::Output, 1, Component::X);
    let sources = [read(RegisterFile::Temp, 0, Component::X), scalar(2)];
    for source in sources {
        for result in in_both_directions(&makes_up_instance(lane(), source)) {
            match result {
                Err(Error::Unsupported(why)) => assert!(why.contains("instance id"), "{why}"),
                other => panic!("{other:?}"),
            }
        }
    }
}

#[test]
fn single_pass_passes_on_a_copy_of_the_instance_id() {
    let copied = edited(&passes_instance(), |code| {
        let pass_on = write(RegisterFile::Output, 1, Component::X);
        let at = code
            .iter()
            .position(|item| {
                matches!(item, Instruction::Operation(operation)
                    if operation.opcode == Opcode::Mov && operation.operands[0] == pass_on)
            })
            .unwrap();
        code.splice(
            at..=at,
            [
                operation(
                    Opcode::Mov,
                    vec![
                        temp(Component::Y),
                        read(RegisterFile::Input, 1, Component::X),
                    ],
                ),
                operation(
                    Opcode::Mov,
                    vec![pass_on, read(RegisterFile::Temp, 0, Component::Y)],
                ),
            ],
        );
    });
    let output = single_pass(&copied, &SinglePassInput::default()).unwrap();
    let text = text(&output.container);
    let after = text.split("mov o1.x, r0.y").nth(1).unwrap();
    assert!(after.contains("mov o1.x, v1.x"), "{text}");
}

#[test]
fn a_shader_may_leave_the_instance_id_at_zero() {
    // `UNITY_INITIALIZE_OUTPUT` does that if the author does not pass it on.
    let both = register(
        RegisterFile::Output,
        vec![Index::Immediate(1)],
        Components::Mask(ComponentMask::from_bits(0b0011)),
    );
    let zeros = Operand {
        kind: OperandKind::Immediate4([0; 4]),
        ..swizzle(RegisterFile::Temp, vec![])
    };
    let lane = write(RegisterFile::Output, 1, Component::X);
    for (target, source, line) in [
        (lane, scalar(0), "mov o1.x, l(0)"),
        (both, zeros, "mov o1.xy, l(0, 0, 0, 0)"),
    ] {
        for result in in_both_directions(&makes_up_instance(target, source)) {
            let text = text(&result.unwrap());
            assert!(text.contains(line), "{text}");
        }
    }
}

fn index_range(file: RegisterFile, first: u32, components: Components, count: u32) -> Instruction {
    declare(Declaration::IndexRange {
        register: register(file, vec![Index::Immediate(first)], components),
        count,
    })
}

/// A pixel shader with the instance id in `v1.x` that also runs
/// `mov r0, v[r0.x + 2]` for these components.
fn picks_an_input(components: Components, range: Option<Instruction>) -> Vec<u8> {
    edited(&uses_instance(Stage::Pixel), |code| {
        let pick = register(RegisterFile::Input, vec![relative(2)], components);
        let target = match components {
            Components::Select(_) => temp(Component::Y),
            _ => register(
                RegisterFile::Temp,
                vec![Index::Immediate(0)],
                Components::Mask(ComponentMask::ALL),
            ),
        };
        let end = code.len() - 1;
        code.insert(end, operation(Opcode::Mov, vec![target, pick]));
        code.splice(1..1, range);
    })
}

#[test]
fn computed_indices_do_not_become_the_instance_id() {
    let all = Components::Mask(ComponentMask::ALL);
    for (components, line) in [
        (Components::Select(Component::X), "mov r0.y, v[r0.x + 2].x"),
        (
            Components::Swizzle(Component::ALL),
            "mov r0.xyzw, v[r0.x + 2].xyzw",
        ),
    ] {
        let range = index_range(RegisterFile::Input, 2, all, 4);
        for result in in_both_directions(&picks_an_input(components, Some(range))) {
            let text = text(&result.unwrap());
            assert!(text.contains(line), "{text}");
        }
    }
}

#[test]
fn refuses_computed_indices_that_may_reach_the_instance_id() {
    let all = Components::Mask(ComponentMask::ALL);
    let one = Components::Select(Component::X);
    for range in [Some(index_range(RegisterFile::Input, 1, all, 4)), None] {
        for result in in_both_directions(&picks_an_input(one, range)) {
            match result {
                Err(Error::Unsupported(why)) => assert!(why.contains("computed index"), "{why}"),
                other => panic!("{other:?}"),
            }
        }
    }
}

/// [`by_unity`], with this instead of the eye as the slice.
fn picks_slice(opcode: Opcode, sources: Vec<Operand>) -> Vec<u8> {
    let slice = write(RegisterFile::Output, 1, Component::Y);
    let code = vec![
        operation(opcode, [vec![slice], sources].concat()),
        simple(Opcode::Emit),
    ];
    by_unity(code)
}

#[test]
fn keeps_outputs_that_a_computed_index_picks() {
    let all = Components::Mask(ComponentMask::ALL);
    let program = edited(
        &picks_slice(Opcode::Mov, vec![read(RegisterFile::Temp, 0, Component::X)]),
        |code| {
            let pick = register(
                RegisterFile::Output,
                vec![relative(2)],
                Components::Mask(mask(Component::Y)),
            );
            let end = code.len() - 2;
            code.insert(end, operation(Opcode::Mov, vec![pick, scalar(5)]));
            code.insert(1, index_range(RegisterFile::Output, 2, all, 2));
        },
    );
    let sp = single_pass(&program, &SinglePassInput::default()).unwrap();
    let text = text(&sp.container);
    assert!(text.contains("mov o[r0.x + 2].y, l(5)"), "{text}");
}

#[test]
fn refuses_a_slice_that_is_not_the_eye() {
    let id = || instance_id(RegisterFile::Input);
    let other = vertex_input(RegisterFile::Input, 0, 0, Components::Select(Component::X));
    let run =
        |opcode, sources| single_pass(&picks_slice(opcode, sources), &SinglePassInput::default());
    for (opcode, sources) in [
        (Opcode::Mov, vec![scalar(1)]),
        (Opcode::Mov, vec![eye_index(3)]),
        (Opcode::Mov, vec![other]),
    ] {
        match run(opcode, sources) {
            Err(Error::Unsupported(why)) => assert!(why.contains("slice"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
    // Zero is the left eye.
    let from_vertex = vertex_input(RegisterFile::Input, 0, 2, Components::Select(Component::X));
    for (opcode, sources) in [
        (Opcode::Mov, vec![from_vertex]),
        (Opcode::And, vec![id(), scalar(1)]),
        (Opcode::Mov, vec![read(RegisterFile::Temp, 0, Component::X)]),
        (Opcode::Mov, vec![scalar(0)]),
    ] {
        let result = run(opcode, sources);
        assert!(result.is_ok(), "{result:?}");
    }
}

#[test]
fn tessellation_factors_are_not_the_eye() {
    // Each control point has the eye in `o1.x`, and the patch a factor.
    let signatures = [
        vec![float4("DATA", 0), x(EYE_SEMANTIC, 1)],
        vec![float4("DATA", 0), x(EYE_SEMANTIC, 1)],
    ];
    let factor = || write(RegisterFile::Output, 1, Component::X);
    let code = vec![
        simple(Opcode::HsForkPhase),
        declare_output(factor(), Some(SystemName::FinalTriVeq0EdgeTessFactor)),
        operation(Opcode::Mov, vec![factor(), scalar(5)]),
    ];
    let program = shader(Stage::Hull, signatures, code);
    let sp = single_pass(&program, &SinglePassInput::default()).unwrap();
    let text = text(&sp.container);
    assert!(text.contains("mov o1.x, l(5)"), "{text}");
    assert!(text.contains("dcl_output_siv o1.x"), "{text}");
}
