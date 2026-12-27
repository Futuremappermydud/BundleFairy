#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use super::*;
use crate::{
    glsl::{Options, write},
    ir::{Binary, ExprKind, Function, SampleMode},
};

fn source(vertex: &str, fragment: &str, version: u32) -> String {
    format!(
        "#ifdef VERTEX\n#version {version} es\n{vertex}\n#endif\n\
        #ifdef FRAGMENT\n#version {version} es\n{fragment}\n#endif\n"
    )
}

fn parse_pair(vertex: &str, fragment: &str) -> Parsed {
    parse(&source(vertex, fragment, 310), &Limits::default()).unwrap()
}

fn fragment() -> &'static str {
    "precision mediump float; layout(location=0) out vec4 SV_Target0;
        void main() { SV_Target0 = vec4(1.); }"
}

fn expressions(module: &Module) -> Vec<Expr> {
    let mut expressions = Vec::new();
    for mut statement in module.body.clone() {
        statement.walk_mut(&mut |expr| expressions.push(expr.clone()));
    }
    expressions
}

#[test]
fn outputs_can_be_named_in_any_case() {
    let shader = parse_pair(
        "void main() { gl_Position = vec4(1.); }",
        &fragment().replace("SV_Target0", "SV_TARGET0"),
    );
    assert_eq!(shader.fragment.outputs[0].name, "SV_TARGET");
}

#[test]
fn preprocessor_scopes_macros_per_stage() {
    let vertex = r#"
        #define ID(t) t
        #define NAME ID
        #define VALUE(x,y) ((x) + \
                            (y))
        #if defined(VERTEX) && !defined(FRAGMENT) && (2*3 == 6 || 0/0)
        in highp vec4 in_POSITION0;
        #elif 1
        unknown gl_bad;
        #else
        wrong
        #endif
        /* comment
        #endif */
        void main() { gl_Position = NAME(VALUE(in_POSITION0, vec4(.5))); }
    "#;
    let shader = parse_pair(vertex, fragment());
    assert!(shader.es31);
    assert!(!shader.multiview);
    assert_eq!(shader.vertex.inputs[0].name, "POSITION");
    assert_eq!(shader.fragment.outputs[0].name, "SV_TARGET");
    assert!(
        expressions(&shader.vertex)
            .iter()
            .any(|expr| matches!(expr.kind, ExprKind::Binary(Binary::Add, ..)))
    );
}

#[test]
fn multiview_instancing_and_storage_names() {
    let vertex = r#"
        #extension GL_OVR_multiview2 : require
        layout(num_views=2) in;
        struct Instance { vec4 transform[4]; vec4 color; };
        layout(std140,binding=1) uniform UnityInstancing_PerDraw0 { Instance items[2]; };
        layout(std140,binding=0) uniform UnityStereoGlobals {
            vec4 hlslcc_mtx4x4unity_StereoMatrixVP[8];
            vec3 unity_StereoWorldSpaceCameraPos[2];
        };
        struct Record { uint[14] value; };
        layout(std430,binding=3) readonly buffer Particles { Record particles[]; };
        uniform int unity_BaseInstanceID;
        uniform vec4 hlslcc_mtx4x4unity_ObjectToWorld[4];
        in vec4 in_POSITION0;
        flat out uint vs_SV_InstanceID0;
        void main() {
            int instance = gl_InstanceID + unity_BaseInstanceID;
            int eye = int(gl_ViewID_OVR);
            uint word = particles[instance].value[4];
            vs_SV_InstanceID0 = bitfieldExtract(word, 8, 8);
            gl_Position = hlslcc_mtx4x4unity_ObjectToWorld[0] * in_POSITION0.xxxx
              + hlslcc_mtx4x4unity_StereoMatrixVP[eye * 4] * items[instance].transform[1];
            gl_Position.xyz = gl_Position.xyz + unity_StereoWorldSpaceCameraPos[eye];
        }
    "#;
    let shader = parse_pair(vertex, fragment());
    assert!(shader.multiview);
    assert!(shader.es31);
    assert_eq!(shader.vertex.outputs[0].name, "SV_INSTANCEID");
    assert!(shader.vertex.outputs[0].flat);
    assert_eq!(shader.vertex.blocks[0].rows, 5);
    assert_eq!(shader.vertex.buffers, vec![(3, "Particles".to_owned())]);
    assert!(
        shader
            .vertex
            .uniforms
            .iter()
            .any(|u| u.name == "unity_ObjectToWorld" && u.is_matrix)
    );
    let places: Vec<_> = expressions(&shader.vertex)
        .into_iter()
        .filter_map(|expr| match expr.kind {
            ExprKind::Read(place) => Some(place),
            _ => None,
        })
        .collect();
    assert!(places.contains(&Place::Eye));
    assert!(places.contains(&Place::InstanceId));
    assert!(
        places
            .iter()
            .any(|place| matches!(place, Place::Word { buffer: 0, .. }))
    );
    assert!(
        places
            .iter()
            .any(|place| matches!(place, Place::Block { block: 0, .. }))
    );
    assert!(
        places
            .iter()
            .any(|place| matches!(place, Place::StereoPositionAt(_)))
    );
    assert!(places.iter().any(|place| matches!(
        place,
        Place::StereoMatrix {
            name: "unity_StereoMatrixVP",
            ..
        }
    )));
}

#[test]
fn std140_struct_packs_scalars_and_vec3() {
    let vertex = r#"
        struct Props {
            vec3 tint;
            float alpha;
            float rough;
            vec2 uv;
            vec4 transform[2];
        };
        layout(std140,binding=0) uniform UnityInstancing_PerDraw0 { Props items[2]; };
        in vec4 in_POSITION0;
        out vec4 vs_TEXCOORD0;
        void main() {
            int i = gl_InstanceID;
            vs_TEXCOORD0 = vec4(items[i].tint, items[i].alpha)
                + vec4(items[i].rough, items[i].uv, 0.0)
                + items[i].transform[1];
            gl_Position = in_POSITION0;
        }
    "#;
    let shader = parse_pair(vertex, fragment());
    // row 0: tint (0..3), alpha (3)
    // row 1: rough (0), pad (1), uv (2..4)
    // row 2..4: transform[2]
    assert_eq!(shader.vertex.blocks[0].rows, 4);
    let linked = write(
        &shader.vertex,
        &shader.fragment,
        Options {
            es31: true,
            multiview: false,
        },
    )
    .unwrap();
    assert!(linked.source.contains(".xyz"), "{}", linked.source);
    assert!(linked.source.contains(".w"), "{}", linked.source);
    assert!(linked.source.contains(".zw"), "{}", linked.source);
    let reparsed = parse(&linked.source, &Limits::default()).unwrap();
    assert_eq!(reparsed.vertex.blocks[0].rows, 4);
}

#[test]
fn locals_lanes_and_clip_space_uses() {
    let vertex = r#"
        in vec4 in_POSITION0;
        centroid out vec2 vs_TEXCOORD0;
        vec4 u_xlat0;
        mediump vec4 u_xlat16_0;
        lowp vec4 u_xlat10_0;
        int u_xlati0;
        bool u_xlatb0;
        void main() {
            u_xlat0 = in_POSITION0;
            u_xlat0.yx = u_xlat0.xy;
            u_xlat16_0 = u_xlat0;
            u_xlat10_0 = u_xlat16_0;
            gl_Position = u_xlat10_0;
            u_xlatb0 = u_xlat0.y > .25;
            u_xlati0 = u_xlatb0 ? 1 : 0;
            if (u_xlatb0) { u_xlat16_0.z *= .5; } else { u_xlat16_0.z = 0.; }
            vs_TEXCOORD0 = vec2(u_xlat16_0.z, float(u_xlati0));
        }
    "#;
    let shader = parse_pair(vertex, fragment());
    assert!(shader.vertex.uses_clip_space);
    assert!(shader.vertex.outputs[0].centroid);
    let registers: BTreeSet<_> = shader
        .vertex
        .body
        .iter()
        .filter_map(|stmt| match stmt {
            Statement::Assign {
                place: Place::Temp { register, .. },
                ..
            } => Some(*register),
            _ => None,
        })
        .collect();
    assert_eq!(registers.len(), 5);
    assert!(shader.vertex.body.iter().any(|stmt| matches!(stmt,
        Statement::Assign { components, value: Expr { kind: ExprKind::Read(Place::Scratch(_)), .. }, .. }
            if components.as_slice() == [0, 1])));
    let horizontal = r#"
        in vec4 in_POSITION0;
        out vec2 vs_TEXCOORD0;
        void main() {
            vec4 clip = in_POSITION0 + vec4(1.);
            gl_Position = clip;
            vs_TEXCOORD0 = clip.xw;
        }
    "#;
    assert!(!parse_pair(horizontal, fragment()).vertex.uses_clip_space);
}

#[test]
fn clip_space_flow_preserves_then_only_definitions() {
    let vertex = r#"
        in vec4 in_POSITION0;
        uniform int cond;
        out vec2 vs_TEXCOORD0;
        void main() {
            vec4 clip = in_POSITION0;
            gl_Position = clip;
            vec4 p;
            float other = 0.;
            if (cond != 0) {
                p = clip;
            } else {
                other = 1.;
            }
            vs_TEXCOORD0 = vec2(p.y, other);
        }
    "#;
    assert!(parse_pair(vertex, fragment()).vertex.uses_clip_space);
}

#[test]
fn texture_modes_math_and_matrix_products() {
    let vertex = r#"
        in vec4 in_POSITION0;
        uniform mat4 m;
        out vec2 vs_TEXCOORD0;
        void main() {
            gl_Position = m * in_POSITION0;
            vs_TEXCOORD0 = (in_POSITION0 * mat2(1.) * vec2(0.)).xy;
        }
    "#
    .replace(
        "in_POSITION0 * mat2(1.) * vec2(0.)",
        "in_POSITION0.xy * mat2(1.)",
    );
    let fragment = r#"
        uniform sampler2D sourceTex;
        uniform sampler2D depth;
        uniform sampler2DShadow hlslcc_zcmpdepth;
        in vec2 vs_TEXCOORD0;
        layout(location=0) out vec4 SV_Target0;
        void main() {
            vec2 uv = vs_TEXCOORD0;
            float shadow = textureLod(hlslcc_zcmpdepth, vec3(uv, 0.), 0.);
            vec4 a = textureLod(sourceTex, uv, 1.) + texelFetch(sourceTex, ivec2(1), 0);
            vec4 b = textureGradOffset(sourceTex, uv, vec2(.1), vec2(.2), ivec2(0, 1));
            vec3 n = normalize(reflect(a.xyz, b.xyz));
            float l = length(n) + float(textureSize(sourceTex, 0).x);
            SV_Target0 = mix(a, b, clamp(shadow + l, 0., 1.));
        }
    "#;
    let shader = parse_pair(&vertex, fragment);
    let exprs = expressions(&shader.fragment);
    assert!(shader.vertex.uniforms[0].is_matrix);
    assert!(
        shader
            .fragment
            .textures
            .iter()
            .any(|texture| texture.name == "depth" && texture.shadow)
    );
    assert!(exprs.iter().any(|expr| matches!(&expr.kind, ExprKind::Sample(sample) if matches!(sample.mode, SampleMode::CompareLevelZero(_)))));
    assert!(exprs.iter().any(|expr| matches!(&expr.kind, ExprKind::Sample(sample) if matches!(sample.mode, SampleMode::Fetch(_)))));
    assert!(exprs.iter().any(
        |expr| matches!(&expr.kind, ExprKind::Sample(sample) if sample.offset == Some([0, 1, 0]))
    ));
    assert!(
        exprs
            .iter()
            .any(|expr| matches!(expr.kind, ExprKind::Call(Function::InverseSqrt, _)))
    );
}

#[test]
fn writer_clip_space_and_immediate_round_trip() {
    let shader = parse_pair(
        r#"
            in vec4 in_POSITION0;
            vec4 bf_position;
            vec4 bf_toDirect3d(vec4 row) { return vec4(row.x, -row.y, 0.5 * (row.w - row.z), row.w); }
            const uvec4 bf_icb[2] = uvec4[2](uvec4(10u, 20u, 30u, 40u), uvec4(99u));
            ivec4 bf_x3[4];
            void main() {
                bf_x3[1] = ivec4(bf_icb[1]);
                bf_position = bf_toDirect3d(in_POSITION0) + vec4(bf_x3[1]);
                gl_Position = vec4(bf_position.x, -bf_position.y, bf_position.w - 2.0 * bf_position.z, bf_position.w);
                return;
            }
        "#,
        fragment(),
    );
    assert!(shader.vertex.is_direct3d_position);
    assert_eq!(shader.vertex.immediates, vec![[10, 20, 30, 40], [99; 4]]);
    assert!(
        expressions(&shader.vertex)
            .iter()
            .any(|expr| matches!(expr.kind, ExprKind::Call(Function::ToDirect3d, _)))
    );
    let linked = write(
        &shader.vertex,
        &shader.fragment,
        Options {
            es31: true,
            multiview: false,
        },
    )
    .unwrap();
    let parsed = parse(&linked.source, &Limits::default()).unwrap();
    assert!(parsed.vertex.is_direct3d_position);
    assert_eq!(parsed.vertex.immediates, shader.vertex.immediates);
}

#[test]
fn for_while_switch_and_discard() {
    let shader = parse_pair(
        "void main(){gl_Position=vec4(0.);}",
        r#"
        out vec4 SV_Target0;
        void main() {
            int i = 0;
            for (int j = 0; j < 2; j++) { i += j; }
            while (i < 3) {
                i++;
                switch(i) { case 1: break; case 2: continue; default: i = 4; }
            }
            if (!gl_FrontFacing) { discard; }
            SV_Target0 = gl_FragCoord;
        }
    "#,
    );
    assert_eq!(
        shader
            .fragment
            .body
            .iter()
            .filter(|stmt| matches!(stmt, Statement::Loop))
            .count(),
        2
    );
    assert!(shader.fragment.body.contains(&Statement::Case(2)));
    assert!(shader.fragment.body.contains(&Statement::Discard));
    assert!(
        expressions(&shader.fragment)
            .iter()
            .any(|expr| matches!(expr.kind, ExprKind::Read(Place::GlFragCoord)))
    );
}

#[test]
fn hostile_nesting_macros_size_and_truncation() {
    let limits = Limits::default();
    let shader = source(
        &format!(
            "void main() {{ gl_Position = {}vec4(0.){}; }}",
            "(".repeat(300),
            ")".repeat(300)
        ),
        fragment(),
        310,
    );
    assert!(matches!(
        parse(&shader, &limits),
        Err(Error::LimitExceeded(_))
    ));
    let shader = source(
        &format!(
            "void main() {{{}gl_Position=vec4(0.);{}}}",
            "{".repeat(200),
            "}".repeat(200)
        ),
        fragment(),
        310,
    );
    assert!(matches!(
        parse(&shader, &limits),
        Err(Error::LimitExceeded(_))
    ));
    let mut macros = String::from("#define A0(x) x+x\n");
    for i in 1..22 {
        macros.push_str(&format!("#define A{i}(x) A{}(x)+A{}(x)\n", i - 1, i - 1));
    }
    macros.push_str("void main(){gl_Position=A21(vec4(0.));}");
    assert!(matches!(
        parse(&source(&macros, fragment(), 310), &limits),
        Err(Error::LimitExceeded(_))
    ));
    let shader = source("void main(){gl_Position=vec4(0.);}", fragment(), 300);
    assert!(matches!(
        parse(
            &shader,
            &Limits {
                max_input_bytes: 10,
                ..limits
            }
        ),
        Err(Error::LimitExceeded(_))
    ));
    for index in 0..shader.len() - "#endif\n".len() {
        assert!(
            parse(&shader[..index], &limits).is_err(),
            "accepted truncated prefix of {index} bytes"
        );
    }
    assert!(matches!(
        parse(&format!("{shader}/*"), &limits),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn unknown_qualifiers_types_and_functions_are_unsupported() {
    for vertex in [
        "weird vec4 v; void main(){}",
        "zvector v; void main(){}",
        "void main(){gl_Position=mystery(vec4(0.));}",
        "layout(unknown=0) in vec4 in_POSITION0; void main(){}",
    ] {
        assert!(matches!(
            parse(&source(vertex, fragment(), 310), &Limits::default()),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn programs_with_more_stages_are_unsupported() {
    let pair = source("void main(){gl_Position=vec4(0.);}", fragment(), 310);
    assert!(parse(&pair, &Limits::default()).is_ok());
    for stage in ["HULL", "DOMAIN", "GEOMETRY"] {
        let more = format!("{pair}#ifdef {stage}\n#version 310 es\nvoid main(){{}}\n#endif\n");
        assert!(
            matches!(
                parse(&more, &Limits::default()),
                Err(Error::Unsupported(reason)) if reason == "tessellation and geometry stages in GLSL"
            ),
            "{stage}"
        );
    }
}

#[test]
fn arrays_keep_the_type_of_their_rows() {
    // As Unity writes HLSL's constant and indexable arrays.
    let shader = parse_pair(
        "void main() { gl_Position = vec4(1.); }",
        r#"
            precision highp float;
            flat in highp int vs_TEXCOORD0;
            layout(location=0) out vec4 SV_Target0;
            vec4 ImmCB_0[4];
            vec4 TempArray0[16];
            uvec4 numbers[2];
            void main() {
                ImmCB_0[0] = vec4(1.0, 0.0, 0.0, 0.0);
                TempArray0[15].xy = vec2(0.5, 0.25);
                numbers[1].y = 7u;
                SV_Target0 = ImmCB_0[vs_TEXCOORD0];
                SV_Target0.xy = TempArray0[vs_TEXCOORD0].xy;
                SV_Target0.z = float(numbers[vs_TEXCOORD0].y);
            }
        "#,
    );
    let module = &shader.fragment;
    let sizes: Vec<_> = module.indexable.iter().map(|(_, size)| *size).collect();
    assert_eq!(sizes, [4, 16, 2]);
    // They are stored as integers, so the bits have to be read back as floats.
    let value = |components: &[u8]| {
        let found = module.body.iter().find_map(|statement| match statement {
            Statement::Assign {
                place: Place::Output(0),
                components: found,
                value,
            } if found == components => Some(value.clone()),
            _ => None,
        });
        found.unwrap()
    };
    let row = value(&[0, 1, 2, 3]);
    assert_eq!(row.ty, VEC4);
    assert!(matches!(&row.kind, ExprKind::Bits(inner)
        if matches!(inner.kind, ExprKind::Read(Place::Indexable { .. }))));
    // An unsigned number is converted, not copied.
    assert!(matches!(&value(&[2]).kind, ExprKind::Convert(inner)
        if inner.ty == Type::new(Scalar::Uint, 1)));
    for statement in &module.body {
        if let Statement::Assign {
            place: Place::Indexable { .. },
            value,
            ..
        } = statement
        {
            assert_eq!(value.ty.scalar, Scalar::Int);
        }
    }
}

#[test]
fn constant_vectors_are_written_with_their_final_type() {
    // ANGLE's compiler gives all components of `floatBitsToInt(vec4(1.0, 2.0,
    // 3.0, 4.0))` the bits of the first one.
    let shader = parse_pair(
        "void main() { gl_Position = vec4(1.); }",
        r#"
            precision highp float;
            flat in highp int vs_TEXCOORD0;
            layout(location=0) out vec4 SV_Target0;
            vec4 ImmCB_0[4];
            void main() {
                ImmCB_0[0] = vec4(1.0, 2.0, 3.0, 4.0);
                SV_Target0 = ImmCB_0[vs_TEXCOORD0];
            }
        "#,
    );
    let options = Options {
        multiview: false,
        es31: true,
    };
    let text = write(&shader.vertex, &shader.fragment, options)
        .unwrap()
        .source;
    assert!(text.contains("ivec4(1065353216, 1073741824, 1077936128, 1082130432)"));
    assert!(!text.contains("floatBitsToInt"));
}

/// What Unity adds to OpenGL ES 3.0 programs, which do not have the function.
const INSERT: &str = "int int_bitfieldInsert(int base, int insert, int offset, int bits) {
    uint mask = ~(uint(0xffffffffu) << uint(bits)) << uint(offset);
    return int((uint(base) & ~mask) | ((uint(insert) << uint(offset)) & mask));
}";

#[test]
fn inserts_bits_with_unitys_helper() {
    let shader = parse_pair(
        "void main() { gl_Position = vec4(1.); }",
        &format!(
            "precision highp float; flat in highp int vs_TEXCOORD0;
            layout(location=0) out vec4 SV_Target0;
            {INSERT}
            void main() {{
                SV_Target0 = vec4(1.0);
                switch (vs_TEXCOORD0) {{
                    case int_bitfieldInsert(0xff, 5, 4, 3): SV_Target0.x = 0.0; break;
                    case int_bitfieldInsert(1, 6, 1 & 0x1F, 31): SV_Target0.x = 0.5; break;
                }}
                SV_Target0.y = float(int_bitfieldInsert(1, vs_TEXCOORD0, 1 & 0x1F, 31));
            }}"
        ),
    );
    let cases = shader.fragment.body.iter().filter_map(|item| match item {
        Statement::Case(value) => Some(*value),
        _ => None,
    });
    // Bits 4 to 6 of 0xff are now 5, and all but the lowest of 1 are 6.
    assert_eq!(cases.collect::<Vec<_>>(), [0xdf, 13]);
}

#[test]
fn refuses_other_helpers_with_that_name() {
    for changed in [
        INSERT.replace("& mask", "| mask"),
        format!("{INSERT}\n{INSERT}"),
    ] {
        let fragment = fragment().replace("void main", &format!("{changed} void main"));
        let vertex = "void main() { gl_Position = vec4(1.); }";
        assert!(parse(&source(vertex, &fragment, 310), &Limits::default()).is_err());
    }
}

#[test]
fn parses_urp_per_draw_and_per_material_uniform_blocks() {
    let shader = parse_pair(
        "layout(binding = 1, std140) uniform UnityPerDraw {
            vec4 hlslcc_mtx4x4unity_ObjectToWorld[4];
            vec4 Xhlslcc_UnusedXunity_LODFade;
        };
        layout(binding = 0, std140) uniform UnityPerMaterial {
            vec4 _Color;
        };
        in vec4 in_POSITION0;
        void main() {
            gl_Position = hlslcc_mtx4x4unity_ObjectToWorld[0] * in_POSITION0.x + _Color;
        }",
        "precision highp float;
        layout(location = 0) out vec4 SV_Target0;
        layout(binding = 0, std140) uniform UnityPerMaterial {
            vec4 _Color;
        };
        void main() { SV_Target0 = _Color; }",
    );
    let vs_uniforms: Vec<_> = shader
        .vertex
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(vs_uniforms, ["unity_ObjectToWorld", "_Color"]);
    let fs_uniforms: Vec<_> = shader
        .fragment
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(fs_uniforms, ["_Color"]);
}
