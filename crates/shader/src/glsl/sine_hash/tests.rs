use super::*;
use crate::ir::Type;

const FACTOR: f32 = 43_758.547;

fn temp(index: u32) -> Place {
    Place::Temp {
        register: index,
        int: false,
    }
}

fn read(index: u32, mask: &[u8]) -> Expr {
    Expr::read(temp(index), Type::new(Scalar::Float, 4)).swizzle(mask)
}

fn store(index: u32, mask: &[u8], value: Expr) -> Statement {
    Statement::Assign {
        place: temp(index),
        components: mask.to_vec(),
        value,
    }
}

fn start(id: u32, mask: &[u8], factor: f32) -> [Statement; 3] {
    let angle = read(0, mask);
    let scratch = Expr::read(Place::Scratch(id), angle.ty);
    let product = Expr::binary(
        Binary::Multiply,
        read(1, mask),
        Expr::float(factor).splat(mask.len()),
    );
    [
        Statement::Let(id, Expr::call(Function::Sin, vec![angle])),
        store(1, mask, scratch),
        store(1, mask, product),
    ]
}

fn finish(mask: &[u8]) -> Statement {
    store(1, mask, Expr::call(Function::Fract, vec![read(1, mask)]))
}

#[test]
fn emit_only_for_opted_in_hashes_and_keep_regular_sines() {
    use crate::glsl::{Options, write};
    use crate::ir::Module;
    use crate::sm5::Stage;
    let options = Options {
        es31: false,
        multiview: true,
    };
    let vertex = Module::new(Stage::Vertex);
    let mut fragment = Module::new(Stage::Pixel);
    let coeff = Expr::float(13.1).splat(2);
    let dot = Expr::call(Function::Dot, vec![read(2, &[0, 1]), coeff]);
    fragment.body.push(store(0, &[2], dot));
    fragment.body.extend(start(4, &[2], FACTOR));
    fragment.body.push(finish(&[2]));
    fragment.body.push(Statement::Let(
        5,
        Expr::call(Function::Sin, vec![read(0, &[3])]),
    ));
    let plain = write(&vertex, &fragment, options).unwrap().source;
    assert!(!plain.contains("bf_hash"));
    fragment.preserve_sine_hashes = true;
    let text = write(&vertex, &fragment, options).unwrap().source;
    assert_eq!(text.matches("float bf_hashTurns(").count(), 1);
    assert!(text.contains("bf_r0.z = bf_hashDot("));
    assert!(text.contains("bf_s4 = bf_hashSin("));
    assert!(text.contains("bf_s5 = sin("));
    assert_eq!(text.matches("#version 310 es").count(), 2);
    assert_eq!(text.matches("#extension GL_EXT_gpu_shader5").count(), 1);
    assert!(text.contains("fma(v.y, coeff.y, first)"));
    assert_eq!(plain.matches("#version 300 es").count(), 2);
    assert!(!plain.contains("gpu_shader5"));
    let mono = Options {
        multiview: false,
        ..options
    };
    let source = write(&vertex, &fragment, mono).unwrap().source;
    assert!(source.contains("bf_s4 = bf_hashSin("));
    assert!(source.contains("bf_r0.z = bf_hashDot("));
    fragment.body.remove(3);
    assert!(
        !write(&vertex, &fragment, options)
            .unwrap()
            .source
            .contains("bf_hash")
    );
}

#[test]
fn scalar_swizzled_and_whole_registers() {
    for mask in [&[3][..], &[1, 2], &[0, 2, 3], &[0, 1, 2, 3]] {
        let mut code = start(11, mask, FACTOR).to_vec();
        code.push(finish(mask));
        assert_eq!(sine_hashes(&code), BTreeSet::from([11]));
    }
}

#[test]
fn packed_hashes_can_share_one_fract() {
    let mut code = start(1, &[2, 3], FACTOR).to_vec();
    let dot = Expr::call(Function::Dot, vec![read(1, &[0, 1]), read(0, &[2, 3])]);
    code.push(store(1, &[0], dot));
    code.extend(start(2, &[0], FACTOR));
    code.push(finish(&[0, 2, 3]));
    assert_eq!(sine_hashes(&code), BTreeSet::from([1, 2]));
}

#[test]
fn reject_ordinary_trig_and_unusable_scales() {
    for scale in [1.0, -FACTOR, 1023.0, 8_388_608.0, f32::INFINITY, f32::NAN] {
        let mut code = start(1, &[2], scale).to_vec();
        code.push(finish(&[2]));
        assert!(sine_hashes(&code).is_empty());
    }
    let [_, copy, mul] = start(1, &[2], FACTOR);
    let cos = Statement::Let(1, Expr::call(Function::Cos, vec![read(0, &[2])]));
    assert!(sine_hashes(&[cos, copy, mul, finish(&[2])]).is_empty());
}

#[test]
fn stop_on_other_reads_writes_or_control_flow() {
    for interference in [
        Statement::If(Expr::int(1)),
        Statement::Return,
        store(2, &[1], read(1, &[3]).negate()),
        store(1, &[3], Expr::float(1.0)),
        finish(&[2]),
    ] {
        let mut code = start(1, &[2, 3], FACTOR).to_vec();
        code.extend([interference, finish(&[2, 3])]);
        assert!(sine_hashes(&code).is_empty());
    }
}

#[test]
fn scratch_reuse_or_escaping_product_is_unsafe() {
    let mut code = start(1, &[2], FACTOR).to_vec();
    code.push(store(
        2,
        &[0],
        Expr::call(Function::Fract, vec![read(1, &[2])]),
    ));
    assert!(sine_hashes(&code).is_empty());

    let mut code = start(1, &[2], FACTOR).to_vec();
    code.push(finish(&[2]));
    code.push(store(
        2,
        &[0],
        Expr::read(Place::Scratch(1), Type::new(Scalar::Float, 1)),
    ));
    assert!(sine_hashes(&code).is_empty());
}

#[test]
fn require_matching_lanes_and_a_splat_literal() {
    for (operand, factor) in [
        (read(1, &[1, 0]), Expr::float(FACTOR).splat(2)),
        (read(1, &[0, 1]), read(2, &[0, 1])),
        (
            read(1, &[0, 1]),
            Expr::new(
                Scalar::Float,
                2,
                ExprKind::Literal(vec![FACTOR.to_bits(), 1f32.to_bits()]),
            ),
        ),
    ] {
        let [sin, copy, _] = start(1, &[0, 1], FACTOR);
        let mul = store(1, &[0, 1], Expr::binary(Binary::Multiply, operand, factor));
        assert!(sine_hashes(&[sin, copy, mul, finish(&[0, 1])]).is_empty());
    }
}
#[test]
fn dot_lanes_require_exclusive_hash_consumers() {
    use super::dots::dot_inputs;
    let literal = Expr::new(
        Scalar::Float,
        2,
        ExprKind::Literal(vec![17.1_f32.to_bits(), 33.2_f32.to_bits()]),
    );
    let dot = Expr::call(Function::Dot, vec![read(2, &[0, 1]), literal]);
    let mut code = vec![store(0, &[2], dot.clone()), store(0, &[3], dot)];
    code.extend(start(4, &[2, 3], FACTOR));
    code.push(finish(&[2, 3]));
    code.push(store(
        3,
        &[0, 1, 2],
        Expr::read(Place::StereoPosition, Type::new(Scalar::Float, 3)),
    ));
    let sites = sine_hashes(&code);
    assert_eq!(dot_inputs(&code, &sites), BTreeSet::from([0, 1]));
    code.push(store(0, &[2], read(0, &[2]).negate()));
    assert_eq!(dot_inputs(&code, &sites), BTreeSet::from([1]));
    code.insert(2, store(2, &[0], read(0, &[3])));
    assert!(dot_inputs(&code, &sites).is_empty());
}
