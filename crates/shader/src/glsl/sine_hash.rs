//! Detect SM5 sine hashes before the GLSL writer chooses its sine implementation.
use std::collections::BTreeSet;

use crate::ir::{Binary, Expr, ExprKind, Function, Place, Scalar, Statement};

// A one-bit difference before the sine can move a scaled fract across a
// whole period. The reference D3D11 path converts radians to turns with
// truncation. Multiply the two 24-bit significands as 12-bit limbs to avoid
// rounding up, without relying on 64-bit integers or a newer GLES version.
// 0xa2f983 is the significand of float(1 / tau), exponent -3.
pub(super) const SINE: &str = "\
float bf_hashTurns(float d) {
    uint b = floatBitsToUint(d);
    uint e = (b >> 23u) & 255u;
    if (e < 4u || e == 255u) return d * uintBitsToFloat(0x3e22f983u);
    uint a = b & 0xfffu;
    uint h = ((b >> 12u) & 0x7ffu) | 0x800u;
    uint middle = a * 0xa2fu + h * 0x983u + ((a * 0x983u) >> 12u);
    uint top = h * 0xa2fu + (middle >> 12u);
    uint c = top >> 23u;
    uint m = c != 0u ? top : ((top << 1u) | ((middle >> 11u) & 1u));
    return uintBitsToFloat((b & 0x80000000u) | ((e - 3u + c) << 23u) | (m & 0x7fffffu));
}
float bf_hashSin(float d) {
    float t = bf_hashTurns(d);
    float r = t - roundEven(t);
    return abs(r) == 0.5 ? 0.0 : sin(r * 6.2831855);
}
vec2 bf_hashSin(vec2 d) { return vec2(bf_hashSin(d.x), bf_hashSin(d.y)); }
vec3 bf_hashSin(vec3 d) { return vec3(bf_hashSin(d.xy), bf_hashSin(d.z)); }
vec4 bf_hashSin(vec4 d) { return vec4(bf_hashSin(d.xy), bf_hashSin(d.zw)); }
";

pub(super) const EXTENSION: &str = "\
#if defined(GL_EXT_gpu_shader5)
#extension GL_EXT_gpu_shader5 : enable
#elif defined(GL_OES_gpu_shader5)
#extension GL_OES_gpu_shader5 : enable
#endif
";

// The desktop dot rounds x first and fuses y into that product. Without
// gpu_shader5, materialize x and y using their sign and magnitude to limit
// reassociation. The final multiply-add may still round twice on that path.
pub(super) const DOT: &str = "\
highp float bf_hashDot(highp vec2 v, highp vec2 coeff) {
#if __VERSION__ >= 320 || defined(GL_EXT_gpu_shader5) || defined(GL_OES_gpu_shader5)
    precise highp float first = v.x * coeff.x;
    precise highp float result = fma(v.y, coeff.y, first);
    return result;
#else
    highp uvec2 bits = floatBitsToUint(vec2(v.x * coeff.x, v.y));
    highp vec2 mag = uintBitsToFloat(bits & uvec2(0x7fffffffu));
    highp vec2 unit = uintBitsToFloat((bits & uvec2(0x80000000u)) | uvec2(0x3f800000u));
    highp vec2 rounded = mag * unit;
    return rounded.y * coeff.y + rounded.x;
#endif
}
";

/// Scratch IDs whose entire value feeds a scaled fractional part.
pub(super) fn sine_hashes(body: &[Statement]) -> BTreeSet<u32> {
    let mut sites = BTreeSet::new();
    for (i, statement) in body.iter().enumerate() {
        if let Statement::Let(id, value) = statement
            && matches!(&value.kind, ExprKind::Call(Function::Sin, args) if args.len() == 1)
            && let Some(tail) = body.get(i + 1..)
            && hash_use(tail, *id, value)
        {
            sites.insert(*id);
        }
    }
    // SM5 holds a sincos result for one instruction. Other IR producers may
    // reuse it elsewhere. Only walk modules that contain a candidate.
    if !sites.is_empty() {
        let mut seen = BTreeSet::new();
        for mut stmt in body.iter().cloned() {
            stmt.walk_mut(&mut |expr| {
                if let ExprKind::Read(Place::Scratch(id)) = expr.kind
                    && sites.contains(&id)
                    && !seen.insert(id)
                {
                    sites.remove(&id);
                }
            });
        }
    }
    sites
}

fn hash_use(tail: &[Statement], id: u32, sine: &Expr) -> bool {
    let [
        Statement::Assign {
            place,
            components,
            value,
        },
        Statement::Assign {
            place: dst,
            components: mask,
            value: mul,
        },
        rest @ ..,
    ] = tail
    else {
        return false;
    };
    if !matches!(place, Place::Temp { int: false, .. })
        || sine.ty.scalar != Scalar::Float
        || sine.width() != components.len()
        || value.ty != sine.ty
        || !matches!(value.kind, ExprKind::Read(Place::Scratch(n)) if n == id)
        || dst != place
        || mask != components
    {
        return false;
    }
    let ExprKind::Binary(Binary::Multiply, a, b) = &mul.kind else {
        return false;
    };
    let scaled = |arg: &Expr, scale: &Expr| {
        let ExprKind::Literal(bits) = &scale.kind else {
            return false;
        };
        arg.ty == sine.ty
            && scale.ty == sine.ty
            && bits.len() == components.len()
            && lanes(arg, place) == Some(components.as_slice())
            && bits.first().is_some_and(|&x| {
                (1024.0..8_388_608.0).contains(&f32::from_bits(x)) && bits.iter().all(|&y| x == y)
            })
    };
    if !scaled(a, b) && !scaled(b, a) {
        return false;
    }

    // Other lanes can be computed independently before one packed fract.
    // Bound lookahead even if a large module has many unrelated sine uses.
    for stmt in rest.iter().take(15) {
        let rhs = match stmt {
            Statement::Let(_, rhs) => rhs,
            Statement::Assign {
                place: dst @ Place::Temp { .. },
                components: mask,
                value,
            } => {
                if dst == place && mask.iter().any(|c| components.contains(c)) {
                    // Overwrite the source lanes in place so later readers
                    // cannot still see any unrounded products.
                    return components.iter().all(|c| mask.contains(c))
                        && matches!(&value.kind, ExprKind::Call(Function::Fract, args)
                            if matches!(args.as_slice(), [arg] if lanes(arg, place) == Some(mask.as_slice())));
                }
                value
            }
            _ => return false,
        };
        if !independent(rhs, place, components) {
            return false;
        }
    }
    false
}

fn lanes<'a>(expr: &'a Expr, place: &Place) -> Option<&'a [u8]> {
    match &expr.kind {
        ExprKind::Read(p) if p == place => [0, 1, 2, 3].get(..expr.width()),
        ExprKind::Swizzle(base, mask) if matches!(&base.kind, ExprKind::Read(p) if p == place) => {
            Some(mask)
        }
        _ => None,
    }
}

// Unknown expressions and indirect addressing conservatively stop the search.
fn independent(expr: &Expr, place: &Place, live: &[u8]) -> bool {
    if let Some(read) = lanes(expr, place) {
        return read.iter().all(|c| !live.contains(c));
    }
    let safe = |e: &Expr| independent(e, place, live);
    match &expr.kind {
        ExprKind::Literal(_)
        | ExprKind::Read(
            Place::Temp { .. }
            | Place::Scratch(_)
            | Place::Input(_)
            | Place::StereoPosition
            | Place::Uniform { row: None, .. },
        ) => true,
        ExprKind::Swizzle(inner, _) | ExprKind::Unary(_, inner) => safe(inner),
        ExprKind::Call(_, args) | ExprKind::Vector(args) => args.iter().all(safe),
        ExprKind::Binary(_, a, b) => safe(a) && safe(b),
        _ => false,
    }
}

pub(super) mod dots;

#[cfg(test)]
mod tests;
