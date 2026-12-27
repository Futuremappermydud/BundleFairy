//! Match two-component dots used only to seed procedural noise.
use super::*;

/// Assign statement indices. Only replace dots whose result has no other use.
pub(crate) fn dot_inputs(body: &[Statement], sines: &BTreeSet<u32>) -> BTreeSet<usize> {
    let mut sites = BTreeSet::new();
    for (i, stmt) in body.iter().enumerate() {
        if let Statement::Assign {
            place: dst @ Place::Temp { int: false, .. },
            components,
            value,
        } = stmt
            && let [lane] = components.as_slice()
            && let ExprKind::Call(Function::Dot, args) = &value.kind
            && let [v, coefficients] = args.as_slice()
            && v.ty == crate::ir::Type::new(Scalar::Float, 2)
            && v.ty == coefficients.ty
            && matches!(coefficients.kind, ExprKind::Literal(_))
            && let Some(tail) = body.get(i + 1..)
            && only_hash(tail, dst, *lane, sines)
        {
            sites.insert(i);
        }
    }
    sites
}

fn only_hash(tail: &[Statement], place: &Place, lane: u8, sines: &BTreeSet<u32>) -> bool {
    let mut consumed = false;
    for stmt in tail.iter().take(64) {
        match stmt {
            Statement::Let(id, value) => {
                if independent(value, place, &[lane]) {
                    continue;
                }
                if sines.contains(id)
                    && let ExprKind::Call(Function::Sin, args) = &value.kind
                    && let [angle] = args.as_slice()
                    && lanes(angle, place).is_some_and(|mask| mask.contains(&lane))
                {
                    consumed = true;
                } else {
                    return false;
                }
            }
            Statement::Assign {
                place: dst @ (Place::Temp { .. } | Place::Output(_)),
                components,
                value,
            } => {
                // RHS sees the previous value even when this statement kills it.
                if !independent(value, place, &[lane]) {
                    return false;
                }
                if dst == place && components.contains(&lane) {
                    return consumed;
                }
            }
            Statement::Return => return consumed,
            _ => return false,
        }
    }
    consumed && tail.len() <= 64
}
