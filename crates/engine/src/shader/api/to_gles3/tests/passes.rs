//! Passes with a geometry shader, from the D3D11 shader object to the one for
//! Quest. The programs only pass a triangle on.

use bundle_fairy_shader::{
    dxbc::{
        self, Chunk, ComponentType, Signature, SignatureElement, SignatureLayout, SignatureSemantic,
    },
    sm5::{
        Component, ComponentMask, Components, Declaration, Index, InputPrimitive, Instruction,
        MinPrecision, Opcode, Operand, OperandKind, Operation, OutputTopology, Program,
        RegisterFile, Stage, System, SystemName, SystemValue, TessDomain, TessOutput,
        TessPartitioning,
    },
};

use super::*;

/// What the vertex, hull, domain, geometry and pixel stages are in the mask.
const MASKS: [(&str, i64, i32); 5] = [
    ("progVertex", 2, 16),
    ("progHull", 16, 21),
    ("progDomain", 32, 22),
    ("progGeometry", 8, 20),
    ("progFragment", 4, 18),
];
const REQUIREMENTS: i64 = 0x31001;

fn operand(file: RegisterFile, indices: &[u32], components: Components) -> Operand {
    let indices = indices.iter().copied().map(Index::Immediate).collect();
    Operand {
        kind: OperandKind::Register { file, indices },
        components,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    }
}

fn from(file: RegisterFile, indices: &[u32]) -> Operand {
    operand(file, indices, Components::Swizzle(Component::ALL))
}

fn to(register: u32) -> Operand {
    let all = Components::Mask(ComponentMask::ALL);
    operand(RegisterFile::Output, &[register], all)
}

fn run(opcode: Opcode, operands: Vec<Operand>) -> Instruction {
    Instruction::Operation(Operation::new(opcode, operands))
}

fn position(system: SystemName) -> Option<SystemValue> {
    Some(SystemValue {
        system: System::Interpreted,
        name: system,
    })
}

/// A program whose inputs and outputs are all just a position.
fn program(stage: Stage) -> Vec<u8> {
    let declare = Instruction::Declaration;
    let stream = || operand(RegisterFile::Stream, &[0], Components::None);
    let is_attribute = stage == Stage::Vertex;
    let end = || run(Opcode::Ret, vec![]);
    let copy = |register: u32, from: Operand| run(Opcode::Mov, vec![to(register), from]);
    let instructions = match stage {
        Stage::Vertex | Stage::Pixel => vec![copy(0, from(RegisterFile::Input, &[0])), end()],
        Stage::Geometry => {
            let mut code = vec![
                declare(Declaration::GsInputPrimitive(InputPrimitive::Triangle)),
                declare(Declaration::Stream(stream())),
                declare(Declaration::GsOutputTopology(OutputTopology::TriangleStrip)),
                declare(Declaration::Output {
                    register: to(0),
                    system: position(SystemName::Position),
                }),
                declare(Declaration::GsMaxOutputVertices(3)),
            ];
            for vertex in 0..3 {
                code.push(copy(0, from(RegisterFile::Input, &[vertex, 0])));
                code.push(run(Opcode::EmitStream, vec![stream()]));
            }
            code.push(end());
            code
        }
        Stage::Hull => {
            let mut code = vec![
                run(Opcode::HsDecls, vec![]),
                declare(Declaration::InputControlPoints(3)),
                declare(Declaration::OutputControlPoints(3)),
                declare(Declaration::TessDomain(TessDomain::Tri)),
                declare(Declaration::TessPartitioning(TessPartitioning::Integer)),
                declare(Declaration::TessOutput(TessOutput::TriangleCw)),
                run(Opcode::HsForkPhase, vec![]),
            ];
            let factors = [
                SystemName::FinalTriUeq0EdgeTessFactor,
                SystemName::FinalTriVeq0EdgeTessFactor,
                SystemName::FinalTriWeq0EdgeTessFactor,
                SystemName::FinalTriInsideTessFactor,
            ];
            let x = Components::Mask(ComponentMask::from_bits(1));
            for (register, factor) in (0..).zip(factors) {
                code.push(declare(Declaration::Output {
                    register: operand(RegisterFile::Output, &[register], x),
                    system: position(factor),
                }));
            }
            for register in 0..4 {
                let factor = operand(RegisterFile::Output, &[register], x);
                let corner = from(RegisterFile::InputControlPoint, &[0, 0]);
                code.push(run(Opcode::Mov, vec![factor, corner]));
            }
            code.push(end());
            code
        }
        _ => {
            let corner = from(RegisterFile::InputControlPoint, &[0, 0]);
            vec![
                declare(Declaration::InputControlPoints(3)),
                declare(Declaration::TessDomain(TessDomain::Tri)),
                copy(0, corner),
                end(),
            ]
        }
    };
    let signature = |name: &str, system, layout| {
        let element = SignatureElement {
            name: name.into(),
            index: 0,
            system,
            component: ComponentType::Float,
            register: Some(0),
            mask: ComponentMask::ALL,
            usage: ComponentMask::ALL,
            stream: 0,
            precision: MinPrecision::Default,
        };
        let elements = vec![element];
        Signature { layout, elements }.encode().unwrap()
    };
    let place = SignatureSemantic::Position;
    let inputs = match is_attribute {
        true => signature("POSITION", SignatureSemantic::None, SignatureLayout::Basic),
        false => signature("SV_Position", place, SignatureLayout::Basic),
    };
    let (tag, outputs) = match stage {
        Stage::Geometry => {
            let layout = SignatureLayout::Stream;
            (*b"OSG5", signature("SV_Position", place, layout))
        }
        Stage::Pixel => {
            let target = SignatureSemantic::Target;
            let layout = SignatureLayout::Basic;
            (*b"OSGN", signature("SV_Target", target, layout))
        }
        _ => {
            let layout = SignatureLayout::Basic;
            (*b"OSGN", signature("SV_Position", place, layout))
        }
    };
    let code = Program {
        stage,
        major: 5,
        minor: 0,
        instructions,
    };
    dxbc::build(&[
        Chunk {
            tag: *b"ISGN",
            data: &inputs,
        },
        Chunk {
            tag,
            data: &outputs,
        },
        Chunk {
            tag: *b"SHEX",
            data: &code.encode().unwrap(),
        },
    ])
    .unwrap()
}

/// An entry of the compiled programs, as Unity 2019 or 2021 lays it out.
fn entry(is_player: bool, kind: i32, stage: Stage, words: &str) -> ShaderEntry {
    let version = if is_player { 202_012_090 } else { 201_806_140 };
    // Unity's own prefix, of which only the first byte matters here.
    let mut code = vec![1, 0, 0, 0, 0, 0];
    code.extend(program(stage));
    // Version, type, statistics and no keywords.
    let mut data: Vec<i32> = vec![version, kind, 0, 0, 0, 0, 0];
    if !is_player {
        data.push(0);
    }
    data.push(code.len() as i32);
    let mut data: Vec<u8> = data.into_iter().flat_map(i32::to_le_bytes).collect();
    data.extend(code);
    data.resize(data.len().next_multiple_of(4), 0);
    // The source map, one channel and, in the older layout, no metadata.
    let rest = [1, 1, 0, 0, 0, 0];
    let rest = &rest[..if is_player { 4 } else { 6 }];
    data.extend(rest.iter().flat_map(|value: &i32| value.to_le_bytes()));
    let mut program = ShaderProgram::parse(&data).unwrap();
    program.keywords = words.chars().map(String::from).collect();
    if let Some(local) = &mut program.local_keywords {
        local.clone_from(&program.keywords);
    }
    ShaderEntry::Program(program)
}

fn list(items: Vec<Value>) -> Value {
    Value::Array(items)
}

/// A shader with one pass, given as the keywords of each stage's variants.
/// Names and numbers of keywords are the letters `A` to `Z`.
fn shader(is_player: bool, stages: &[(Stage, &[&str])]) -> Value {
    let letters = ('A'..='Z').map(|letter| Value::String(letter.to_string().into()));
    let letters: Vec<_> = letters.collect();
    let (mut programs, mut mask) = (Vec::new(), 0);
    let mut pass = Vec::new();
    for ((field, bit, kind), stage) in MASKS.into_iter().zip([
        Stage::Vertex,
        Stage::Hull,
        Stage::Domain,
        Stage::Geometry,
        Stage::Pixel,
    ]) {
        let variants = stages.iter().find(|(known, _)| *known == stage);
        let variants = variants.map_or(&[][..], |(_, variants)| *variants);
        let (mut records, mut parameters) = (Vec::new(), Vec::new());
        for words in variants {
            mask |= bit;
            let index = programs.len() as u32;
            programs.push(entry(is_player, kind, stage, words));
            let words = words.bytes().map(|word| Value::U16((word - b'A').into()));
            let words = list(words.collect());
            let mut record = vec![
                ("m_BlobIndex", Value::U32(index)),
                ("m_GpuProgramType", Value::I8(kind as i8)),
                ("m_ShaderRequirements", Value::I64(REQUIREMENTS)),
            ];
            if is_player {
                record.push(("m_KeywordIndices", words));
                parameters.push(Value::U32(index + 1));
                programs.push(ShaderEntry::Parameters(ShaderParameters {
                    buffers: Vec::new(),
                    bindings: Vec::new(),
                }));
            } else {
                record.push(("m_GlobalKeywordIndices", words));
                record.push((LOCAL_KEYWORDS, list(vec![])));
                record.push(("m_ShaderHardwareTier", Value::I8(0)));
                record.push(("m_Channels", list(vec![])));
                for field in METADATA {
                    record.push((field, list(vec![])));
                }
            }
            records.push(fields(record));
        }
        let mut stage = vec![("m_SubPrograms", list(vec![]))];
        if is_player {
            let shared = fields(vec![
                ("m_NameIndex", Value::I32(0)),
                ("m_Index", Value::I32(0)),
            ]);
            let common = METADATA.map(|field| match field {
                "m_BufferParams" => (field, list(vec![shared.clone()])),
                _ => (field, list(vec![])),
            });
            let used = !records.is_empty();
            let group = |items| list(if used { vec![list(items)] } else { vec![] });
            stage.push(("m_PlayerSubPrograms", group(records)));
            stage.push(("m_ParameterBlobIndices", group(parameters)));
            stage.push(("m_CommonParameters", fields(common.into())));
        } else {
            stage = vec![("m_SubPrograms", list(records))];
        }
        pass.push((field, fields(stage)));
    }
    let names = letters.iter().cloned().zip((0..).map(Value::I32));
    pass.push(("m_NameIndices", Value::Map(names.collect())));
    pass.push(("m_ProgramMask", Value::U32(mask as u32)));
    pass.push(("m_Type", Value::I32(0)));
    pass.push(("m_State", fields(vec![])));
    let passes = fields(vec![("m_Passes", list(vec![fields(pass)]))]);
    let mut form = vec![("m_SubShaders", list(vec![passes]))];
    if is_player {
        form.push(("m_KeywordFlags", Value::Bytes(vec![0; letters.len()])));
        form.push(("m_KeywordNames", list(letters)));
    }
    let mut shader = fields(vec![
        ("m_ParsedForm", fields(form)),
        ("platforms", list(vec![Value::U32(D3D11 as u32)])),
        ("offsets", list(vec![Value::U32(0)])),
        ("compressedLengths", list(vec![Value::U32(0)])),
        ("decompressedLengths", list(vec![Value::U32(0)])),
        ("compressedBlob", Value::Bytes(vec![])),
    ]);
    let programs = ShaderPrograms {
        programs,
        segmented: false,
    };
    // Any blob will do to write another.
    let empty = ShaderPrograms {
        programs: Vec::new(),
        segmented: false,
    };
    let data = lz4_flex::block::compress(&ShaderPrograms::<ShaderEntry>::write(&empty).unwrap());
    *shader.field_mut("compressedLengths").unwrap() = list(vec![Value::U32(data.len() as u32)]);
    *shader.field_mut("decompressedLengths").unwrap() = list(vec![Value::U32(4)]);
    *shader.field_mut("compressedBlob").unwrap() = Value::Bytes(data);
    let limits = Limits::default();
    let mut blob = read_empty(&shader, &limits);
    blob.programs = programs;
    blob.write(&mut shader).unwrap();
    shader
}

/// The blob of a shader whose variants are not stored yet.
fn read_empty(shader: &Value, limits: &Limits) -> PlayerBlob {
    let form = fields(vec![("m_SubShaders", list(vec![]))]);
    let mut shader = shader.clone();
    *shader.field_mut("m_ParsedForm").unwrap() = form;
    Blob::read_player(&shader, D3D11, limits).unwrap()
}

const METADATA: [&str; 8] = [
    "m_VectorParams",
    "m_MatrixParams",
    "m_TextureParams",
    "m_BufferParams",
    "m_ConstantBuffers",
    "m_ConstantBufferBindings",
    "m_UAVParams",
    "m_Samplers",
];

const PLAIN: [(Stage, &[&str]); 3] = [
    (Stage::Vertex, &[""]),
    (Stage::Geometry, &[""]),
    (Stage::Pixel, &[""]),
];
const TESSELLATED: [(Stage, &[&str]); 5] = [
    (Stage::Vertex, &[""]),
    (Stage::Hull, &[""]),
    (Stage::Domain, &[""]),
    (Stage::Geometry, &[""]),
    (Stage::Pixel, &[""]),
];

/// One converted variant.
#[derive(Debug)]
struct Found {
    keywords: Vec<String>,
    program: ShaderProgram,
    requirements: i64,
    recorded_type: i64,
}

/// The mask of the only pass, and a stage's variants after converting.
fn converted(mut shader: Value, stage: &str) -> (i64, Vec<Found>) {
    let limits = Limits::default();
    convert_shader(&mut shader, &limits).unwrap();
    let blob = Blob::read_player(&shader, GLES3, &limits).unwrap();
    let form = shader.field("m_ParsedForm").unwrap();
    let pass = passes(form).unwrap()[0];
    let variants = stage_variants(pass, stage).unwrap();
    let found = variants.iter().map(|variant| Found {
        keywords: variant_keywords(form, pass, variant.record).unwrap(),
        program: blob.resolve(pass, stage, variant).unwrap(),
        requirements: integer(variant.record, "m_ShaderRequirements").unwrap(),
        recorded_type: integer(variant.record, "m_GpuProgramType").unwrap(),
    });
    let found = found.collect();
    (integer(pass, "m_ProgramMask").unwrap(), found)
}

fn refusal(mut shader: Value) -> String {
    match convert_shader(&mut shader, &Limits::default()) {
        Err(Error::Unsupported(what)) => what,
        other => panic!("not refused: {other:?}"),
    }
}

fn text(found: &Found) -> &str {
    std::str::from_utf8(&found.program.code).unwrap()
}

#[test]
fn a_shader_without_programs_says_so() {
    for is_player in [false, true] {
        for (stages, is_empty) in [(&PLAIN[..], false), (&[], true)] {
            let mut shader = shader(is_player, stages);
            let notes = convert_shader(&mut shader, &Limits::default()).unwrap();
            assert_eq!(notes.contains(NO_PROGRAMS), is_empty);
        }
    }
}

#[test]
fn a_geometry_program_goes_into_the_vertex_entry() {
    for is_player in [false, true] {
        let (mask, found) = converted(shader(is_player, &PLAIN), "progVertex");
        assert_eq!(mask, 2 | 4 | 8);
        // Unity 2019 has each variant once for each hardware tier.
        let tiers = if is_player { 1 } else { 3 };
        assert_eq!(found.len(), 2 * tiers);
        for one in &found {
            // OpenGL ES 3.1 with the Android extension pack.
            assert_eq!((one.program.kind, one.recorded_type), (2, 2));
            assert!(text(one).contains("#ifdef GEOMETRY"), "{}", text(one));
            let is_multiview = one.keywords == [MULTIVIEW];
            assert_eq!(text(one).contains("invocations = 2"), is_multiview);
            let added = if is_multiview {
                MULTIVIEW_REQUIREMENTS
            } else {
                0
            };
            assert_eq!(one.requirements, REQUIREMENTS | added);
        }
        let both = found.iter().filter(|one| !one.keywords.is_empty());
        assert_eq!(both.count(), tiers);
    }
}

#[test]
fn tessellation_stays_only_with_a_geometry_program() {
    for is_player in [false, true] {
        let (mask, found) = converted(shader(is_player, &TESSELLATED), "progVertex");
        assert_eq!(mask, 2 | 4 | 8 | 16 | 32);
        for one in found {
            for stage in ["HULL", "DOMAIN", "GEOMETRY"] {
                assert!(text(&one).contains(&format!("#ifdef {stage}")));
            }
            assert_eq!(
                one.requirements & PATCH_REQUIREMENTS,
                REQUIREMENTS & PATCH_REQUIREMENTS
            );
        }
    }
}

#[test]
fn geometry_shaders_are_rated_as_a_fallback() {
    // No headset has run one yet.
    for stages in [&PLAIN[..], &TESSELLATED[..]] {
        let notes = convert_shader(&mut shader(false, stages), &Limits::default()).unwrap();
        assert_eq!(fidelity(&notes), Fidelity::Fallback, "{notes:?}");
    }
    assert_eq!(fidelity(&BTreeSet::new()), Fidelity::Translated);
}

/// As pixel programs have in both.
#[test]
fn other_stages_are_empty_in_unity_2019_and_gone_in_unity_2021() {
    for stage in ["progHull", "progDomain", "progGeometry"] {
        let (_, found) = converted(shader(false, &TESSELLATED), stage);
        assert_eq!(found.len(), 6, "{stage}");
        for one in found {
            assert_eq!((one.program.kind, one.recorded_type), (2, 2));
            assert!(one.program.code.is_empty());
        }
        let (_, found) = converted(shader(true, &TESSELLATED), stage);
        assert!(found.is_empty(), "{stage}");
    }
    let (_, found) = converted(shader(false, &TESSELLATED), "progFragment");
    assert!(found.iter().all(|one| one.program.kind == 2));
}

/// They are translated once.
#[test]
fn variants_with_equal_programs_keep_their_own_keywords() {
    let stages: [(Stage, &[&str]); 2] = [(Stage::Vertex, &["", "A"]), (Stage::Pixel, &["", "B"])];
    for is_player in [false, true] {
        let (_, found) = converted(shader(is_player, &stages), "progVertex");
        let codes: BTreeSet<_> = found.iter().map(text).collect();
        assert_eq!(codes.len(), 2, "one with multiview and one without");
        let all: BTreeSet<_> = found.iter().map(|one| one.keywords.join(" ")).collect();
        assert_eq!(all.len(), 8);
        for mut one in found {
            assert_eq!(one.program.keywords, one.keywords);
            one.keywords.retain(|word| word != MULTIVIEW);
            assert!(
                one.program
                    .local_keywords
                    .is_none_or(|local| local == one.keywords)
            );
        }
    }
}

#[test]
fn the_geometry_variant_follows_the_other_two() {
    // Direct3D picks each stage's variant by itself. `B` is only in the pixel
    // stage and the geometry stage.
    let stages: [(Stage, &[&str]); 3] = [
        (Stage::Vertex, &["", "A"]),
        (Stage::Geometry, &["", "A", "B", "AB"]),
        (Stage::Pixel, &["", "B"]),
    ];
    let (_, found) = converted(shader(true, &stages), "progVertex");
    let mut words: Vec<_> = found
        .iter()
        .map(|one| one.keywords.join(" ").replace(MULTIVIEW, "+"))
        .collect();
    words.sort();
    assert_eq!(words, ["", "+", "A", "A +", "A B", "A B +", "B", "B +"]);
}

#[test]
fn keywords_that_only_geometry_programs_have_are_refused() {
    let only = "keywords that only geometry programs tell apart";
    for (geometry, refused) in [
        (&["", "C"][..], true),
        // Nothing uses `A` alone, although every keyword is known.
        (&["", "A"], true),
        (&["", "AB"], false),
    ] {
        let stages: [(Stage, &[&str]); 3] = [
            (Stage::Vertex, &["", "AB"]),
            (Stage::Geometry, geometry),
            (Stage::Pixel, &[""]),
        ];
        let shader = shader(true, &stages);
        if refused {
            assert_eq!(refusal(shader), only, "{geometry:?}");
        } else {
            assert_eq!(converted(shader, "progVertex").1.len(), 4);
        }
    }
}

#[test]
fn an_unclear_geometry_variant_is_refused() {
    // Both fit `A B` equally well.
    let stages: [(Stage, &[&str]); 3] = [
        (Stage::Vertex, &["AB"]),
        (Stage::Geometry, &["A", "B"]),
        (Stage::Pixel, &[""]),
    ];
    let what = refusal(shader(true, &stages));
    assert_eq!(what, "no geometry variant for [A B]");
}

/// It has numbers of names that the pass has no longer.
#[test]
fn nothing_shared_is_left_in_emptied_stages() {
    let mut shader = shader(true, &TESSELLATED);
    convert_shader(&mut shader, &Limits::default()).unwrap();
    let pass = passes(shader.field("m_ParsedForm").unwrap()).unwrap()[0];
    for (stage, ..) in MASKS {
        let common = pass.field(stage).unwrap().field("m_CommonParameters");
        let shared = common.unwrap().field("m_BufferParams").unwrap();
        assert_eq!(*shared, list(vec![]), "{stage}");
    }
}

#[test]
fn debug_listing_recovers_both_dxbc_stages() {
    for player in [false, true] {
        let input = shader(player, &[(Stage::Vertex, &["A"]), (Stage::Pixel, &["B"])]);
        let listing = crate::shaderlab::debug_pass(&input);
        assert_eq!(
            listing.matches("Reconstructed GLSL").count(),
            2,
            "{listing}"
        );
        assert!(listing.contains("gl_Position = "));
        assert!(listing.contains("SV_Target0 = "));
    }
}

#[test]
fn debug_listing_falls_back_to_assembly_without_player_bindings() {
    let mut input = shader(true, &[(Stage::Vertex, &["A"])]);
    let form = input.field_mut("m_ParsedForm").unwrap();
    let sub = &mut array_mut(form.field_mut("m_SubShaders").unwrap()).unwrap()[0];
    let pass = &mut array_mut(sub.field_mut("m_Passes").unwrap()).unwrap()[0];
    *pass.field_mut("m_NameIndices").unwrap() = Value::Map(vec![]);
    let listing = crate::shaderlab::debug_pass(&input);
    assert!(listing.contains("GLSL reconstruction unavailable"));
    assert!(listing.contains("DXBC disassembly"));
    assert!(listing.contains("vs_5_0"));
}

#[test]
fn unity_export_matches_keywords_and_prefers_the_smallest_set() {
    for player in [false, true] {
        let input = shader(
            player,
            &[(Stage::Vertex, &["AB", "C"]), (Stage::Pixel, &["C", "BA"])],
        );
        let source = crate::shaderlab::unity_pass(&input).unwrap();
        assert!(source.contains(r#"Selected keywords { "C" }"#));
        assert!(source.contains("bf_pos = attr_POSITION0;"));
        assert!(source.contains("SV_Target0"));
        assert_eq!(source.matches("#pragma vertex").count(), 1);
        let mismatch = shader(player, &[(Stage::Vertex, &["A"]), (Stage::Pixel, &["B"])]);
        assert!(matches!(
            crate::shaderlab::unity_pass(&mismatch),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn unity_export_restores_material_switch_with_shared_vertex_code() {
    let mut input = shader(true, &[(Stage::Vertex, &[""]), (Stage::Pixel, &["", "A"])]);
    let form = input.field_mut("m_ParsedForm").unwrap();
    array_mut(form.field_mut("m_KeywordNames").unwrap()).unwrap()[0] =
        Value::String("_TINT_ON".into());
    let shader = crate::shaderlab::unity_pass(&input).unwrap();
    assert!(shader.contains("#pragma shader_feature_local _ _TINT_ON"));
    assert!(shader.contains("#if defined(_TINT_ON)"));
    assert_eq!(shader.matches("void bf_frag").count(), 2);
    assert_eq!(shader.matches("#pragma fragment").count(), 1);
}

/// Gives the keyword of a letter another name.
fn rename(shader: &mut Value, letter: u8, name: &str) {
    let form = shader.field_mut("m_ParsedForm").unwrap();
    let names = array_mut(form.field_mut("m_KeywordNames").unwrap()).unwrap();
    names[usize::from(letter - b'A')] = Value::String(name.into());
}

#[test]
fn stereo_modes_of_the_post_processing_package_are_left_out() {
    let all = &["", "A", "I", "W", "AI", "AW"];
    let mut both = shader(true, &[(Stage::Vertex, all), (Stage::Pixel, all)]);
    rename(&mut both, b'I', "STEREO_INSTANCING_ENABLED");
    rename(&mut both, b'W', "STEREO_DOUBLEWIDE_TARGET");
    let notes = convert_shader(&mut both.clone(), &Limits::default()).unwrap();
    assert!(notes.contains(POST_PROCESSING_NOTE), "{notes:?}");
    for stage in ["progVertex", "progFragment"] {
        let (_, found) = converted(both.clone(), stage);
        let words: Vec<_> = found.iter().map(|one| one.keywords.join(" ")).collect();
        assert_eq!(words, ["", MULTIVIEW, "A", &format!("A {MULTIVIEW}")]);
    }
}

#[test]
fn keywords_that_only_come_with_shadows_need_to_change_nothing() {
    let missing = "a shader that always has screen shadows";
    for (vertices, refused) in [
        // With shadows, `M` makes no difference.
        (&["", "S", "MS"][..], false),
        // Nothing tells what it does.
        (&["", "MS"], true),
        (&["MS"], true),
    ] {
        let pixels: &[&str] = &[""];
        let mut shader = shader(true, &[(Stage::Vertex, vertices), (Stage::Pixel, pixels)]);
        rename(&mut shader, b'S', SCREEN_SHADOWS);
        match refused {
            true => assert_eq!(refusal(shader), missing),
            false => assert_eq!(converted(shader, "progVertex").1.len(), 6),
        }
    }
}
