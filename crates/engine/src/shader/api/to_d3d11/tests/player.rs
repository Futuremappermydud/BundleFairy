//! Shaders in the form that Unity 2021 gives them, which keeps the metadata of
//! each variant in an entry of its own.

use bundle_fairy_shader::{dxbc, sm5};

use super::*;

const VULKAN: u32 = 18;
const SPIRV_PROGRAM: i8 = 25;
/// Every shader from Unity 2021 lists all of them.
const WORDS: [&str; 4] = [INSTANCED, SINGLE_PASS, MULTIVIEW, "FOG"];

fn fields(fields: Vec<(&str, Value)>) -> Value {
    let fields = fields.into_iter();
    Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
}

fn list(items: Vec<Value>) -> Value {
    Value::Array(items)
}

/// `uniforms` are the declarations that the fragment stage has, and `color` is
/// what it draws.
fn glsl(multiview: bool, uniforms: &str, color: &str) -> String {
    let views = "#extension GL_OVR_multiview2 : require\nlayout(num_views = 2) in;\n";
    format!(
        "#ifdef VERTEX\n#version 300 es\n{}in highp vec4 in_POSITION0;\nvoid main()\n{{\n    \
         gl_Position = in_POSITION0;\n    return;\n}}\n#endif\n\
         #ifdef FRAGMENT\n#version 300 es\nprecision highp float;\n{uniforms}\
         layout(location = 0) out highp vec4 SV_Target0;\nvoid main()\n{{\n    \
         SV_Target0 = {color};\n    return;\n}}\n#endif\n",
        if multiview { views } else { "" },
    )
}

fn program(code: &str, words: &[u16]) -> ShaderEntry {
    // Version, type, statistics and no keywords.
    let mut data: Vec<i32> = vec![202_012_090, 4, 0, 0, 0, 0, 0, code.len() as i32];
    let code = code.bytes().collect::<Vec<_>>();
    let mut data: Vec<u8> = data.drain(..).flat_map(i32::to_le_bytes).collect();
    data.extend(code);
    data.resize(data.len().next_multiple_of(4), 0);
    // The source map and no channels.
    data.extend([0; 8]);
    let mut program = ShaderProgram::parse(&data).unwrap();
    program.keywords = words
        .iter()
        .map(|&word| WORDS[usize::from(word)].into())
        .collect();
    ShaderEntry::Program(program)
}

fn record(kind: i8, index: usize, words: &[u16]) -> Value {
    fields(vec![
        ("m_BlobIndex", Value::U32(index as u32)),
        (
            "m_KeywordIndices",
            list(words.iter().copied().map(Value::U16).collect()),
        ),
        ("m_ShaderRequirements", Value::I64(33)),
        ("m_GpuProgramType", Value::I8(kind)),
    ])
}

fn stage(groups: Vec<(Vec<Value>, Vec<Value>)>) -> Value {
    let (records, parameters): (Vec<_>, Vec<_>) =
        groups.into_iter().map(|(a, b)| (list(a), list(b))).unzip();
    let common = [
        "m_VectorParams",
        "m_MatrixParams",
        "m_TextureParams",
        "m_BufferParams",
        "m_ConstantBuffers",
        "m_ConstantBufferBindings",
        "m_UAVParams",
        "m_Samplers",
    ];
    fields(vec![
        ("m_SubPrograms", list(vec![])),
        ("m_PlayerSubPrograms", list(records)),
        ("m_ParameterBlobIndices", list(parameters)),
        (
            "m_CommonParameters",
            fields(common.map(|field| (field, list(vec![]))).into()),
        ),
    ])
}

/// Which Quest shader to make.
#[derive(Clone, Copy)]
pub struct Shape {
    /// Unity builds both APIs, and leaves the fragment stage without entries.
    /// Ours only have OpenGL ES, and an empty fragment entry for each variant.
    pub is_unitys: bool,
    pub program_mask: u32,
    pub names: &'static [&'static str],
}

pub const UNITYS: Shape = Shape {
    is_unitys: true,
    program_mask: 6,
    names: &WORDS,
};

/// A shader with a variant for each list of keywords.
pub fn shader(shape: Shape, variants: &[&[u16]]) -> Value {
    shader_drawing(shape, variants, "uniform vec4 _Color;\n", "_Color")
}

/// The same with other uniforms and another color, as [`glsl`] takes them.
pub fn shader_drawing(shape: Shape, variants: &[&[u16]], uniforms: &str, color: &str) -> Value {
    let mut programs = Vec::new();
    // The records of each stage, and the places of their parameters.
    let mut stages = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
    let used = if shape.is_unitys { 1 } else { 2 };
    for words in variants {
        // `STEREO_MULTIVIEW_ON` is at place 2 of each list of names.
        let code = glsl(words.contains(&2), uniforms, color);
        for ((records, parameters), code) in stages.iter_mut().zip([&code, ""]).take(used) {
            records.push(record(4, programs.len(), words));
            programs.push(program(code, words));
            parameters.push(Value::U32(programs.len() as u32));
            programs.push(ShaderEntry::Parameters(ShaderParameters {
                buffers: Vec::new(),
                bindings: Vec::new(),
            }));
        }
    }
    let [mut vertex, fragment] = stages;
    let none = || (Vec::new(), Vec::new());
    let (vertex, fragment) = if shape.is_unitys {
        // The numbers of Vulkan entries count in a blob of their own. These
        // are the other way round than those for OpenGL ES.
        for (place, words) in variants.iter().enumerate() {
            vertex.0.push(record(SPIRV_PROGRAM, place * 2 + 1, words));
            vertex.1.push(Value::U32(place as u32 * 2));
        }
        let tiers = vec![vertex.clone(), vertex.clone(), vertex, none()];
        (stage(tiers), stage(vec![]))
    } else {
        let only = |last| stage(vec![none(), none(), none(), last]);
        (only(vertex), only(fragment))
    };
    let data = ShaderPrograms::<ShaderEntry> {
        programs,
        segmented: true,
    };
    let data = data.write().unwrap();
    let mut blob = lz4_flex::block::compress(&data);
    let lengths = [blob.len() as u32, data.len() as u32];
    let apis = if shape.is_unitys {
        blob.extend(b"not LZ4");
        vec![GLES3 as u32, VULKAN]
    } else {
        vec![GLES3 as u32]
    };
    let per_api = |values: [u32; 2]| {
        let values = apis.iter().zip(values);
        list(
            values
                .map(|(_, value)| list(vec![Value::U32(value)]))
                .collect(),
        )
    };
    let bytes = apis.iter().map(|api| *api as u8).collect();
    let mask = (0..shape.names.len() as u16).map(Value::U16).collect();
    let tags = || fields(vec![("tags", Value::Map(vec![]))]);
    let pass = fields(vec![
        ("m_Type", Value::I32(0)),
        ("m_State", fields(vec![("m_Tags", tags())])),
        ("m_Platforms", Value::Bytes(bytes)),
        ("m_ProgramMask", Value::U32(shape.program_mask)),
        ("m_NameIndices", Value::Map(vec![])),
        ("m_SerializedKeywordStateMask", list(mask)),
        ("progVertex", vertex),
        ("progFragment", fragment),
    ]);
    let names = shape.names.iter().map(|word| Value::String((*word).into()));
    fields(vec![
        (
            "m_ParsedForm",
            fields(vec![
                (
                    "m_SubShaders",
                    list(vec![fields(vec![
                        ("m_Tags", tags()),
                        ("m_Passes", list(vec![pass])),
                    ])]),
                ),
                ("m_KeywordNames", list(names.collect())),
                ("m_KeywordFlags", Value::Bytes(vec![0; shape.names.len()])),
            ]),
        ),
        (
            "platforms",
            list(apis.iter().copied().map(Value::U32).collect()),
        ),
        ("offsets", per_api([0, lengths[0]])),
        ("compressedLengths", per_api([lengths[0], 7])),
        ("decompressedLengths", per_api([lengths[1], 99])),
        ("compressedBlob", Value::Bytes(blob)),
        (
            "stageCounts",
            list(apis.iter().map(|_| Value::U32(1)).collect()),
        ),
    ])
}

/// The same as [`shader_drawing`], but for Direct3D 11.
pub fn direct3d_drawing(variants: &[&[u16]], uniforms: &str, color: &str) -> Value {
    let mut shader = shader_drawing(UNITYS, variants, uniforms, color);
    convert_shader(&mut shader, SPI, &Limits::default()).unwrap();
    shader
}

/// The bytecode of each variant's pixel program as text.
pub fn pixel_code(shader: &Value) -> Vec<String> {
    let blob = Blob::read_player(shader, D3D11, &Limits::default()).unwrap();
    let mut found = Vec::new();
    for pass in passes(shader.field("m_ParsedForm").unwrap()).unwrap() {
        for variant in stage_variants(pass, "progFragment").unwrap() {
            let program = blob.resolve(pass, "progFragment", &variant).unwrap();
            let (_, container) = split(&program).unwrap();
            let chunks = dxbc::chunks(container).unwrap();
            let code = chunks.iter().find(|chunk| &chunk.tag == b"SHDR").unwrap();
            found.push(sm5::Program::decode(code.data).unwrap().to_string());
        }
    }
    found
}

const SPI: (Stereo, &str) = (Stereo::Instanced, INSTANCED);
const SP: (Stereo, &str) = (Stereo::SinglePass, SINGLE_PASS);

/// The keywords of a variant and its program.
type Converted = (Vec<String>, ShaderProgram);

/// The converted shader, and for each stage the keywords of every variant with
/// its program.
fn converted(mut shader: Value, target: (Stereo, &'static str)) -> (Value, [Vec<Converted>; 2]) {
    let limits = Limits::default();
    convert_shader(&mut shader, target, &limits).unwrap();
    let blob = Blob::read_player(&shader, D3D11, &limits).unwrap();
    let form = shader.field("m_ParsedForm").unwrap();
    let pass = passes(form).unwrap()[0];
    let found = ["progVertex", "progFragment"].map(|stage| {
        let variants = stage_variants(pass, stage).unwrap();
        let found = variants.iter().map(|variant| {
            // As in Unity's Windows bundles, which leave the other three empty.
            assert_eq!(variant.group, 3, "{stage}");
            let program = blob.resolve(pass, stage, variant).unwrap();
            let kind = integer(variant.record, "m_GpuProgramType").unwrap();
            assert_eq!(kind, i64::from(program.kind));
            // The record has them in the shader's order, and the program sorted.
            let words = variant_keywords(form, pass, variant.record).unwrap();
            let mut sorted = words.clone();
            sorted.sort();
            assert_eq!(sorted, program.keywords);
            (words, program)
        });
        found.collect()
    });
    (shader, found)
}

fn words(variants: &[Converted]) -> Vec<String> {
    let mut words: Vec<_> = variants.iter().map(|(words, _)| words.join(" ")).collect();
    words.sort();
    words
}

#[test]
fn both_stages_come_out_of_the_vertex_entries() {
    for (target, keyword) in [(SPI, INSTANCED), (SP, SINGLE_PASS)] {
        for is_unitys in [true, false] {
            let shape = Shape {
                is_unitys,
                ..UNITYS
            };
            let shader = shader(shape, &[&[], &[2], &[3], &[2, 3]]);
            let (_, [vertex, pixel]) = converted(shader, target);
            let mut expected = vec![
                String::new(),
                "FOG".into(),
                format!("{keyword} FOG"),
                keyword.to_owned(),
            ];
            expected.sort();
            assert_eq!(words(&vertex), expected, "{is_unitys}");
            assert_eq!(words(&pixel), expected, "{is_unitys}");
            for (_, program) in &vertex {
                assert_eq!(program.kind, VERTEX_PROGRAM);
                assert_eq!(program.channels, [[0, 0]]);
                split(program).unwrap();
            }
            for (_, program) in &pixel {
                assert_eq!(program.kind, PIXEL_PROGRAM);
                split(program).unwrap();
                let mut members = program.buffers.iter().flat_map(|item| &item.parameters);
                assert!(members.any(|item| item.name == "_Color"));
            }
        }
    }
}

#[test]
fn the_shader_is_only_for_direct3d_11_afterwards() {
    let (shader, _) = converted(shader(UNITYS, &[&[], &[2]]), SPI);
    let pass = passes(shader.field("m_ParsedForm").unwrap()).unwrap()[0];
    assert_eq!(*pass.field("m_Platforms").unwrap(), Value::Bytes(vec![4]));
    assert_eq!(
        *shader.field("platforms").unwrap(),
        list(vec![Value::U32(4)])
    );
    // Quest has both stages in one program, and Windows does not.
    assert_eq!(
        *shader.field("stageCounts").unwrap(),
        list(vec![Value::U32(2)])
    );
    for field in ["offsets", "compressedLengths", "decompressedLengths"] {
        assert_eq!(shader.field(field).unwrap().as_array().unwrap().len(), 1);
    }
}

#[test]
fn leaves_out_the_instanced_variants_of_quest() {
    // They are never used there, and have the keyword that ours need.
    let (_, [vertex, _]) = converted(shader(UNITYS, &[&[], &[0], &[2]]), SPI);
    assert_eq!(words(&vertex), ["", INSTANCED]);
}

#[test]
fn adds_a_missing_keyword_to_the_shader() {
    let shape = Shape {
        names: &["OTHER", "FOG", MULTIVIEW],
        ..UNITYS
    };
    let (shader, [vertex, _]) = converted_names(shader(shape, &[&[], &[2]]));
    assert_eq!(vertex, ["", INSTANCED]);
    let form = shader.field("m_ParsedForm").unwrap();
    assert_eq!(
        *form.field("m_KeywordFlags").unwrap(),
        Value::Bytes(vec![0; 4])
    );
    let mask = passes(form).unwrap()[0].field("m_SerializedKeywordStateMask");
    let mask = mask.unwrap().as_array().unwrap();
    assert!(mask.contains(&Value::U16(3)), "{mask:?}");
}

/// The keywords of each stage, as the parsed form gives them.
fn converted_names(mut shader: Value) -> (Value, [Vec<String>; 2]) {
    convert_shader(&mut shader, SPI, &Limits::default()).unwrap();
    let form = shader.field("m_ParsedForm").unwrap();
    let pass = passes(form).unwrap()[0];
    let found = ["progVertex", "progFragment"].map(|stage| {
        let variants = stage_variants(pass, stage).unwrap();
        let words = variants.iter().map(|variant| {
            let words = variant_keywords(form, pass, variant.record).unwrap();
            words.join(" ")
        });
        words.collect()
    });
    (shader, found)
}

/// Unity 2021 has no entries for these stages, so only the mask tells.
#[test]
fn refuses_other_stages() {
    for bit in [8, 16, 32] {
        let shape = Shape {
            program_mask: 6 | bit,
            ..UNITYS
        };
        let result = convert_shader(&mut shader(shape, &[&[]]), SPI, &Limits::default());
        assert!(
            matches!(&result, Err(Error::Unsupported(why))
                if why == "tessellation and geometry shaders from Quest"),
            "{result:?}"
        );
    }
}

/// As a shader that Unity could not compile for Quest.
#[test]
fn says_that_a_shader_has_no_programs() {
    let limits = Limits::default();
    let mut empty = shader(UNITYS, &[]);
    let outcome = convert_shader(&mut empty, SPI, &limits).unwrap();
    assert_eq!(outcome, (Fidelity::Exact, "has no programs".into()));
    let pass = passes(empty.field("m_ParsedForm").unwrap()).unwrap()[0];
    assert_eq!(*pass.field("m_Platforms").unwrap(), Value::Bytes(vec![4]));

    let (fidelity, note) = convert_shader(&mut shader(UNITYS, &[&[]]), SPI, &limits).unwrap();
    assert_eq!(fidelity, Fidelity::Translated);
    assert!(note.starts_with("from its GLES3 variants"), "{note}");
}
