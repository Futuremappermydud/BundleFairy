use super::*;

const DEPTH: &str = "_CameraDepthTexture";

fn adapt(module: &mut Module) -> bool {
    adapt_camera_depth(module, |name| name == DEPTH)
}

fn temp(register: u32) -> Place {
    Place::Temp {
        register,
        int: false,
    }
}

fn read(register: u32, lane: u8) -> Expr {
    Expr::read(temp(register), FLOAT4).swizzle(&[lane])
}

fn store(register: u32, lanes: &[u8], value: Expr) -> Statement {
    Statement::Assign {
        place: temp(register),
        components: lanes.to_vec(),
        value,
    }
}

fn compare(a: Expr, b: Expr) -> Expr {
    Expr::new(
        Scalar::Int,
        1,
        ExprKind::Compare(Comparison::Less, Box::new(a), Box::new(b)),
    )
}

fn reversed(depth: Expr) -> Expr {
    Expr::binary(Binary::Subtract, Expr::float(1.0), depth)
}

fn program(mode: SampleMode) -> (Module, Expr) {
    let mut m = sampling(DEPTH, TextureShape::D2, mode);
    let Some(Statement::Assign { value, .. }) = m.body.pop() else {
        panic!("expected sampling fixture")
    };
    m.uniforms.push(Uniform {
        name: "_ZBufferParams".into(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: false,
        array_size: 0,
    });
    (m, value)
}

fn linear(sample: Expr) -> Expr {
    let z = Expr::read(
        Place::Uniform {
            uniform: 0,
            row: None,
        },
        FLOAT4,
    );
    Expr::binary(
        Binary::Add,
        Expr::binary(Binary::Multiply, z.clone().swizzle(&[2]), sample),
        z.swizzle(&[3]),
    )
}

#[test]
fn adjacent_and_in_place_linearization_and_raw_copies_are_unchanged() {
    for mode in [SampleMode::Implicit, SampleMode::Level(Expr::float(0.0))] {
        let (mut m, sample) = program(mode);
        m.body = vec![
            store(0, &[0, 1, 2, 3], sample.clone()),
            store(1, &[0], sample.clone().swizzle(&[0])),
            store(2, &[2], linear(read(1, 0))),
            store(0, &[0], linear(read(0, 0))),
            Statement::Let(0, compare(Expr::float(0.0), read(0, 0))),
            assign(sample),
        ];
        let original = m.clone();
        assert!(!adapt(&mut m));
        assert_eq!(m, original);
    }
}

#[test]
fn mixed_projection_and_linearized_reads_change_only_the_projection_numerator() {
    let (mut m, sample) = program(SampleMode::Implicit);
    m.uses_clip_space = true;
    m.uniforms.push(Uniform {
        name: "projection".into(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: true,
        array_size: 0,
    });
    let row = Expr::read(
        Place::Uniform {
            uniform: 1,
            row: Some(Box::new(Expr::int(3))),
        },
        FLOAT4,
    );
    m.body = vec![
        store(0, &[0, 1, 2, 3], sample.clone()),
        Statement::Let(
            0,
            Expr::binary(Binary::Divide, read(0, 0), row.clone().swizzle(&[2])),
        ),
        Statement::Let(1, linear(read(0, 0))),
        store(1, &[0, 1, 2, 3], sample),
        Statement::Let(2, linear(read(1, 0))),
        assign(Expr::read(temp(0), FLOAT4)),
    ];
    direct3d_clip_space(&mut m, &["projection"], "_ProjectionParams");
    let mut expected = m.clone();
    let z = Expr::call(Function::ToDirect3d, vec![row]).swizzle(&[2]);
    expected.body[1] = Statement::Let(0, Expr::binary(Binary::Divide, reversed(read(0, 0)), z));
    assert!(adapt(&mut m));
    assert_eq!(m, expected);
    assert!(!adapt(&mut m));
}

#[test]
fn raw_comparisons_and_temporal_mask_keep_unrelated_channels() {
    let (mut m, sample) = program(SampleMode::Implicit);
    let prev = read(2, 1);
    let mask = |depth: Expr| Expr::binary(Binary::Add, depth, prev.clone().negate());
    m.body = vec![
        store(0, &[0, 1, 2, 3], sample.clone()),
        store(1, &[0, 1, 2, 3], sample),
        Statement::Let(0, compare(Expr::float(0.0), read(1, 0))),
        store(0, &[2], mask(read(1, 0))),
        Statement::Let(1, compare(read(0, 0), read(1, 0))),
        Statement::Let(2, compare(read(0, 2), read(1, 3))),
    ];
    let mut expected = m.clone();
    expected.body[2] = Statement::Let(0, compare(Expr::float(0.0), reversed(read(1, 0))));
    expected.body[3] = store(0, &[2], mask(reversed(read(1, 0))));
    expected.body[4] = Statement::Let(1, compare(reversed(read(0, 0)), reversed(read(1, 0))));
    assert!(adapt(&mut m));
    assert_eq!(m, expected);
    assert!(!adapt(&mut m));
}

#[test]
fn explicit_lod_uses_red_even_after_swizzle_and_only_at_the_raw_consumer() {
    let (mut m, sample) = program(SampleMode::Level(Expr::float(0.0)));
    let complement = |x: Expr| Expr::binary(Binary::Add, x.negate(), Expr::float(1.0));
    m.body = vec![
        Statement::Let(0, sample.swizzle(&[3, 0])),
        store(
            1,
            &[0, 2],
            Expr::read(Place::Scratch(0), Type::new(Scalar::Float, 2)),
        ),
        Statement::Let(1, complement(read(1, 0))),
        Statement::Let(2, complement(read(1, 2))),
        Statement::Let(3, linear(read(1, 2))),
    ];
    let mut expected = m.clone();
    expected.body[3] = Statement::Let(2, read(1, 2));
    assert!(adapt(&mut m));
    assert_eq!(m, expected);
    assert!(!adapt(&mut m));
}

#[test]
fn a_cancelled_complement_does_not_reverse_the_following_shadow_test() {
    let (mut m, sample) = program(SampleMode::Implicit);
    m.body = vec![
        store(0, &[0, 1, 2, 3], sample),
        store(
            1,
            &[2],
            Expr::binary(Binary::Add, Expr::float(1.0), read(0, 0).negate()),
        ),
        Statement::Let(0, compare(read(2, 1), read(1, 2))),
    ];
    let mut expected = m.clone();
    expected.body[1] = store(1, &[2], read(0, 0));
    assert!(adapt(&mut m));
    assert_eq!(m, expected);
}

#[test]
fn unrelated_textures_overwrites_and_control_flow_do_not_prove_depth() {
    let (mut m, sample) = program(SampleMode::Implicit);
    let test = Statement::Let(0, compare(Expr::float(0.0), read(0, 0)));
    m.body = vec![store(0, &[0, 1, 2, 3], sample.clone()), test.clone()];
    assert!(!adapt_camera_depth(&mut m, |_| false));
    m.body = vec![
        store(0, &[0, 1, 2, 3], sample.clone()),
        store(0, &[0], Expr::float(0.0)),
        test.clone(),
        store(0, &[0, 1, 2, 3], sample),
        Statement::If(Expr::int(-1)),
        Statement::EndIf,
        test,
    ];
    assert!(!adapt(&mut m));
    let (mut m, compared) = program(SampleMode::Compare(Expr::float(0.5)));
    m.body = vec![
        store(0, &[0, 1, 2, 3], compared),
        Statement::Let(0, compare(Expr::float(0.0), read(0, 0))),
    ];
    assert!(!adapt(&mut m));
}

#[test]
fn raw_mask_is_scalar_for_a_mono_or_multiview_texture() {
    for stereo in [false, true] {
        let mut vert = lowered(&vertex(vec![export(Component::X)])).unwrap();
        let (mut frag, sample) = program(SampleMode::Implicit);
        frag.body = vec![
            store(0, &[0, 1, 2, 3], sample),
            assign(
                compare(Expr::float(0.0), read(0, 0))
                    .convert(Scalar::Float)
                    .splat(4),
            ),
        ];
        direct3d_clip_space(&mut frag, &[], "_ProjectionParams");
        assert!(adapt(&mut frag));
        if stereo {
            vert = for_quest(vert);
            multiview(&mut frag, &NAMES, |name| name == DEPTH).unwrap();
        }
        let glsl = glsl::write(
            &vert,
            &frag,
            Options {
                es31: false,
                multiview: stereo,
            },
        )
        .unwrap()
        .source;
        assert!(glsl.contains("1.0 - bf_r0.x"), "{glsl}");
        assert_eq!(glsl.matches("texture(_CameraDepthTexture,").count(), 1);
        assert_eq!(glsl.contains("sampler2DArray _CameraDepthTexture"), stereo);
    }
}
