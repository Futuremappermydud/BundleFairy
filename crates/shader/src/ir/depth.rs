//! Reconcile D3D raw depth consumers with GLES camera textures.

use std::collections::HashSet;

use super::{
    Binary, Expr, ExprKind, Function, Module, Place, SampleMode, Scalar, Statement, TextureShape,
    Type, Unary,
};
use crate::sm5::Stage;

/// Run after [super::direct3d_clip_space] so a D3D projection coefficient is
/// unambiguous. Returns whether any scalar depth use was changed.
///
/// Unity supplies target-native linearization parameters. Leave those reads
/// and unprocessed copies in GLES depth space. Convert only at a proven raw
/// consumer: the same texture, or even the same register, can serve both.
pub fn adapt_camera_depth(module: &mut Module, is_depth: impl Fn(&str) -> bool) -> bool {
    if module.stage != Stage::Pixel {
        return false;
    }
    let depth = |slot: usize| {
        module.textures.get(slot).is_some_and(|texture| {
            !texture.shadow
                && matches!(texture.shape, TextureShape::D2 | TextureShape::D2Array)
                && is_depth(&texture.name)
        })
    };
    if !(0..module.textures.len()).any(depth) {
        return false;
    }

    let mut values = Values::default();
    let mut changed = false;
    for statement in &mut module.body {
        let mut adapted = false;
        statement.walk_mut(&mut |expr| {
            adapted |= values.adapt(expr, &depth);
        });
        match statement {
            Statement::Let(id, value) => {
                values.store(Register::Scratch(*id), 0..value.ty.width, value, &depth);
            }
            Statement::Assign {
                place:
                    Place::Temp {
                        register,
                        int: false,
                    },
                components,
                value,
            } => values.store(
                Register::Temp(*register),
                components.iter().copied(),
                value,
                &depth,
            ),
            Statement::Assign { .. } => {}
            // Don't infer a reaching definition through a branch or a loop.
            _ => values = Values::default(),
        }
        if adapted {
            // Record the authored complement as a computed value before
            // folding it. Its destination no longer needs reversal.
            statement.walk_mut(&mut cancel_complement);
            changed = true;
        }
    }
    changed
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Register {
    Temp(u32),
    Scratch(u32),
}

type Lane = (Register, u8);

#[derive(Default)]
struct Values {
    raw: HashSet<Lane>,
    compared: HashSet<Lane>,
}

impl Values {
    /// Follow copies of the red channel, including scalar textureLod reads.
    /// Hardware comparisons already return a visibility result.
    fn raw(&self, expr: &Expr, lane: u8, depth: &impl Fn(usize) -> bool) -> bool {
        match &expr.kind {
            ExprKind::Sample(sample) => {
                lane == 0
                    && depth(sample.texture)
                    && matches!(sample.mode, SampleMode::Implicit | SampleMode::Level(_))
            }
            ExprKind::Swizzle(inner, lanes) => lanes
                .get(usize::from(lane))
                .is_some_and(|&slot| self.raw(inner, slot, depth)),
            _ => register(expr, lane).is_some_and(|slot| self.raw.contains(&slot)),
        }
    }

    fn store(
        &mut self,
        register: Register,
        lanes: impl Iterator<Item = u8>,
        value: &Expr,
        depth: &impl Fn(usize) -> bool,
    ) {
        // Read all RHS lanes before clobbering any of them, including .x = f(.x).
        let raw: [bool; 4] = std::array::from_fn(|i| {
            i < value.width() && value.ty.scalar == Scalar::Float && self.raw(value, i as u8, depth)
        });
        for (lane, raw) in lanes.zip(raw) {
            let slot = (register, lane);
            self.compared.remove(&slot);
            if raw {
                self.raw.insert(slot);
            } else {
                self.raw.remove(&slot);
            }
        }
    }

    fn adapt(&mut self, expr: &mut Expr, depth: &impl Fn(usize) -> bool) -> bool {
        let raw = |arg: &Expr| arg.ty == Type::new(Scalar::Float, 1) && self.raw(arg, 0, depth);
        match &mut expr.kind {
            ExprKind::Compare(_, a, b) => {
                let (left, right) = (raw(a), raw(b));
                for (arg, reverse) in [(a, left), (b, right)] {
                    if reverse {
                        if let Some(slot) = register(arg, 0) {
                            self.compared.insert(slot);
                        }
                        invert(arg);
                    }
                }
                left || right
            }
            ExprKind::Binary(Binary::Divide, a, b) if raw(a) && projection_z(b) => {
                invert(a);
                true
            }
            // SM5 subtraction is ADD with a negated source. Shadow tests
            // complement the sample; temporal masks blend a depth already
            // tested against the far plane with the stored previous value.
            ExprKind::Binary(Binary::Add, a, b) => {
                let (positive, negative) = match (&mut a.kind, &mut b.kind) {
                    (ExprKind::Unary(Unary::Negate, x), _) => (b, x),
                    (_, ExprKind::Unary(Unary::Negate, x)) => (a, x),
                    _ => return false,
                };
                if **positive == Expr::float(1.0) && raw(negative) {
                    invert(negative);
                    return true;
                }
                if register(positive, 0).is_some_and(|slot| self.compared.contains(&slot))
                    && raw(positive)
                {
                    invert(positive);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

fn register(expr: &Expr, lane: u8) -> Option<Lane> {
    match &expr.kind {
        ExprKind::Read(Place::Temp {
            register,
            int: false,
        }) => Some((Register::Temp(*register), lane)),
        ExprKind::Read(Place::Scratch(id)) => Some((Register::Scratch(*id), lane)),
        ExprKind::Swizzle(base, lanes) => register(base, *lanes.get(usize::from(lane))?),
        _ => None,
    }
}

fn projection_z(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Swizzle(row, lane)
        if lane == &[2] && matches!(row.kind, ExprKind::Call(Function::ToDirect3d, _)))
}

fn invert(expr: &mut Expr) {
    *expr = Expr::binary(Binary::Subtract, Expr::float(1.0), expr.clone());
}

fn cancel_complement(expr: &mut Expr) {
    let ExprKind::Binary(Binary::Add, a, b) = &expr.kind else {
        return;
    };
    let one = Expr::float(1.0);
    let input = match (&a.kind, &b.kind) {
        (ExprKind::Unary(Unary::Negate, x), _) if **b == one => x,
        (_, ExprKind::Unary(Unary::Negate, x)) if **a == one => x,
        _ => return,
    };
    if let ExprKind::Binary(Binary::Subtract, base, depth) = &input.kind
        && **base == one
    {
        *expr = (**depth).clone();
    }
}
