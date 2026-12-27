//! Which results of a program are different for each eye.

use std::collections::BTreeSet;

use super::{Expr, ExprKind, Function, Module, Place, SampleMode, Statement};

/// Whether a program reads anything that differs between the eyes.
pub fn reads_eye(module: &Module) -> bool {
    let mut found = false;
    for mut statement in module.body.iter().cloned() {
        statement.walk_mut(&mut |expr| {
            found |= matches!(
                expr.kind,
                ExprKind::Read(Place::Eye | Place::StereoMatrix { .. } | Place::StereoPosition)
            );
        });
    }
    found
}

/// For each output, whether it can differ between the eyes. Where this is hard
/// to tell, the answer is yes.
pub fn eye_outputs(module: &Module) -> Vec<bool> {
    let count = module.outputs.len();
    if !reads_eye(module) {
        return vec![false; count];
    }
    let Some(different) = Different::follow(&module.body) else {
        return vec![true; count];
    };
    let differs = |output| (0..4).any(|lane| different.contains(&(Key::Output(output), lane)));
    (0..count).map(differs).collect()
}

/// Something that holds a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Temp(u32, bool),
    Scratch(u32),
    /// All rows together.
    Indexable(u32),
    Output(usize),
    Position,
}

/// Components that can differ between the eyes.
type Components = BTreeSet<(Key, u8)>;

/// Bounds the work for hostile programs with deep control flow.
const MAX_COPIED: usize = 4_000_000;
const ALL: [u8; 4] = [0, 1, 2, 3];

#[derive(Default)]
struct Different {
    now: Components,
    /// Whether this code only runs for one of the eyes.
    by_eye: bool,
}

impl Different {
    /// `None` if the program does something this does not follow.
    fn follow(body: &[Statement]) -> Option<Components> {
        let mut this = Self::default();
        let mut at_end = Components::new();
        // What holds on the other side of a branch, and what held before it.
        let mut branches: Vec<(Components, bool)> = Vec::new();
        let mut copied = 0usize;
        for statement in body {
            match statement {
                Statement::Let(id, value) => {
                    for lane in 0..value.ty.width {
                        let differs = this.by_eye || this.expr(value, &[lane]);
                        this.set((Key::Scratch(*id), lane), differs);
                    }
                }
                Statement::Assign {
                    place,
                    components,
                    value,
                } => this.assign(place, components, value)?,
                Statement::If(test) => {
                    copied = copied.saturating_add(this.now.len());
                    branches.push((this.now.clone(), this.by_eye));
                    this.by_eye |= this.expr(test, &ALL);
                }
                Statement::Else => {
                    let (other, _) = branches.last_mut()?;
                    std::mem::swap(other, &mut this.now);
                }
                Statement::EndIf => {
                    let (other, by_eye) = branches.pop()?;
                    copied = copied.saturating_add(other.len());
                    this.now.extend(other);
                    this.by_eye = by_eye;
                }
                Statement::Return => {
                    // What follows would run for one eye only.
                    if this.by_eye {
                        return None;
                    }
                    copied = copied.saturating_add(this.now.len());
                    at_end.extend(&this.now);
                }
                _ => return None,
            }
            if copied > MAX_COPIED {
                return None;
            }
        }
        at_end.extend(this.now);
        Some(at_end)
    }

    fn set(&mut self, component: (Key, u8), differs: bool) {
        if differs {
            self.now.insert(component);
        } else {
            self.now.remove(&component);
        }
    }

    fn assign(&mut self, place: &Place, components: &[u8], value: &Expr) -> Option<()> {
        let key = match place {
            Place::Temp { register, int } => Key::Temp(*register, *int),
            Place::Output(output) => Key::Output(*output),
            Place::Position => Key::Position,
            Place::Indexable { register, row } => {
                // Any row can have been written, so none becomes the same again.
                if self.by_eye || self.expr(row, &ALL) || self.expr(value, &ALL) {
                    self.now.insert((Key::Indexable(*register), 0));
                }
                return Some(());
            }
            _ => return None,
        };
        // A value is worked out before any of it is written.
        let differs: Vec<bool> = (0..components.len())
            .map(|lane| self.by_eye || self.expr(value, &[lane as u8]))
            .collect();
        for (component, differs) in components.iter().zip(differs) {
            self.set((key, *component), differs);
        }
        Some(())
    }

    /// Whether any of these components of a value can differ.
    fn expr(&self, expr: &Expr, lanes: &[u8]) -> bool {
        // A scalar stands for every component.
        let lanes = if expr.ty.width == 1 { &[0] } else { lanes };
        match &expr.kind {
            ExprKind::Literal(_) => false,
            ExprKind::Read(place) => self.place(place, lanes),
            ExprKind::Swizzle(inner, components) => {
                let picked = lanes
                    .iter()
                    .filter_map(|lane| components.get(usize::from(*lane)).copied());
                self.expr(inner, &picked.collect::<Vec<_>>())
            }
            ExprKind::Vector(parts) => {
                let mut start = 0;
                parts.iter().any(|part| {
                    let end = start + part.ty.width;
                    let own = lanes.iter().filter(|lane| (start..end).contains(*lane));
                    let own: Vec<u8> = own.map(|lane| lane - start).collect();
                    start = end;
                    !own.is_empty() && self.expr(part, &own)
                })
            }
            ExprKind::Bits(inner) | ExprKind::Convert(inner) | ExprKind::Unary(_, inner) => {
                self.expr(inner, lanes)
            }
            ExprKind::Binary(_, a, b) => self.expr(a, lanes) || self.expr(b, lanes),
            ExprKind::Call(function, arguments) => {
                let lanes = match function {
                    Function::Dot | Function::ToDirect3d => &ALL,
                    _ => lanes,
                };
                arguments.iter().any(|argument| self.expr(argument, lanes))
            }
            ExprKind::Compare(_, a, b) => self.expr(a, &ALL) || self.expr(b, &ALL),
            ExprKind::Select(test, a, b) => {
                self.expr(test, &ALL) || self.expr(a, lanes) || self.expr(b, lanes)
            }
            ExprKind::TextureSize { level, .. } => self.expr(level, &ALL),
            ExprKind::Sample(sample) => {
                let mode = match &sample.mode {
                    SampleMode::Implicit => false,
                    SampleMode::Bias(a)
                    | SampleMode::Level(a)
                    | SampleMode::CompareLevelZero(a)
                    | SampleMode::Compare(a)
                    | SampleMode::Fetch(a) => self.expr(a, &ALL),
                    SampleMode::Gradient(a, b) => self.expr(a, &ALL) || self.expr(b, &ALL),
                };
                mode || self.expr(&sample.coordinates, &ALL)
            }
        }
    }

    fn place(&self, place: &Place, lanes: &[u8]) -> bool {
        let known = |key| lanes.iter().any(|lane| self.now.contains(&(key, *lane)));
        match place {
            Place::Temp { register, int } => known(Key::Temp(*register, *int)),
            Place::Scratch(id) => known(Key::Scratch(*id)),
            Place::Output(output) => known(Key::Output(*output)),
            Place::Position => known(Key::Position),
            Place::Indexable { register, row } => {
                self.now.contains(&(Key::Indexable(*register), 0)) || self.expr(row, &ALL)
            }
            Place::Eye | Place::StereoMatrix { .. } | Place::StereoPosition => true,
            Place::Immediates(row)
            | Place::StereoPositionAt(row)
            | Place::Block { row, .. }
            | Place::Word { index: row, .. }
            | Place::VertexInput { vertex: row, .. }
            | Place::Patch(row)
            | Place::Uniform { row: Some(row), .. } => self.expr(row, &ALL),
            Place::Uniform { row: None, .. }
            | Place::Input(_)
            | Place::FragCoord
            | Place::GlFragCoord
            | Place::FragDepth
            | Place::FrontFacing
            | Place::VertexId
            | Place::InstanceId
            | Place::PrimitiveId
            | Place::GsInstanceId
            | Place::DomainPoint => false,
        }
    }
}
