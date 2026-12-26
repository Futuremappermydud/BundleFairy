use super::*;
use crate::ir::{Binary, ExprKind, Function, SampleMode, Unary};

pub(super) fn position(module: &mut Module, converted: Option<Place>) -> Result<()> {
    if let Some(temp) = converted
        && module.body.iter().any(|statement| {
            matches!(
                statement,
                Statement::Assign {
                    place: Place::Position,
                    ..
                }
            )
        })
        && all_position_writes_convert(&module.body, &temp)
    {
        module.body.retain(|statement| {
            !matches!(
                statement,
                Statement::Assign {
                    place: Place::Position,
                    ..
                }
            )
        });
        for statement in &mut module.body {
            if let Statement::Assign { place, .. } = statement
                && *place == temp
            {
                *place = Place::Position;
            }
            statement.walk_mut(&mut |expr| {
                if let ExprKind::Read(place) = &mut expr.kind
                    && *place == temp
                {
                    *place = Place::Position;
                }
            });
        }
        module.is_direct3d_position = true;
    }

    let mut flow = Flow::default();
    let mut branches = Vec::new();
    for statement in &module.body {
        match statement {
            Statement::Assign {
                place,
                components,
                value,
            } => {
                for (index, &component) in components.iter().enumerate() {
                    let dependency = flow.expr(value, index as u8);
                    match place {
                        Place::Position => {
                            let node = flow.node(dependency, copied(value, index as u8));
                            flow.current.insert((Slot::Position, component), node);
                            if matches!(component, 1 | 2) {
                                flow.clip.push(node);
                            }
                        }
                        Place::Output(_) | Place::FragDepth => flow.sinks.extend(dependency),
                        _ => {
                            if let Some(slot) = slot(place) {
                                let node = flow.node(dependency, copied(value, index as u8));
                                flow.current.insert((slot, component), node);
                            }
                        }
                    }
                }
            }
            Statement::Let(index, value) => {
                for component in 0..value.ty.width {
                    let dependencies = flow.expr(value, component);
                    let node = flow.node(dependencies, copied(value, component));
                    flow.current
                        .insert((Slot::Scratch(*index), component), node);
                }
            }
            Statement::If(value) | Statement::Switch(value) => {
                let dependencies = flow.expr(value, 0);
                flow.sinks.extend(dependencies);
                branches.push((flow.current.clone(), None));
            }
            Statement::Loop => branches.push((flow.current.clone(), None)),
            Statement::Else => {
                if let Some((before, then)) = branches.last_mut() {
                    *then = Some(std::mem::replace(&mut flow.current, before.clone()));
                }
            }
            Statement::EndIf | Statement::EndLoop | Statement::EndSwitch => {
                if let Some((before, then)) = branches.pop() {
                    flow.merge(then.unwrap_or(before));
                }
            }
            _ => {}
        }
        if flow.nodes.len() > MAX_TOKENS {
            return Err(limit("clip-space flow size"));
        }
    }
    module.uses_clip_space = flow.uses_clip();
    Ok(())
}

fn all_position_writes_convert(body: &[Statement], temp: &Place) -> bool {
    let converted = |statement: &Statement| match statement {
        Statement::Assign {
            place: Place::Position,
            components,
            value,
        } if components.as_slice() == [0, 1, 2, 3] => conversion(value, temp),
        _ => false,
    };
    body.iter()
        .enumerate()
        .all(|(index, statement)| match statement {
            Statement::Assign {
                place: Place::Position,
                ..
            } => converted(statement) && matches!(body.get(index + 1), Some(Statement::Return)),
            Statement::Return => index
                .checked_sub(1)
                .and_then(|at| body.get(at))
                .is_some_and(converted),
            _ => true,
        })
}

fn conversion(expr: &Expr, temp: &Place) -> bool {
    let component = |expr: &Expr, index| {
        matches!(&expr.kind, ExprKind::Swizzle(source, mask)
        if mask.as_slice() == [index] && matches!(&source.kind, ExprKind::Read(place) if place == temp))
    };
    let ExprKind::Vector(parts) = &expr.kind else {
        return false;
    };
    let [x, y, z, w] = parts.as_slice() else {
        return false;
    };
    component(x, 0)
        && component(w, 3)
        && matches!(&y.kind, ExprKind::Unary(Unary::Negate, y) if component(y, 1))
        && matches!(&z.kind, ExprKind::Binary(Binary::Subtract, a, b)
            if component(a, 3) && matches!(&b.kind, ExprKind::Binary(Binary::Multiply, two, z)
                if matches!(&two.kind, ExprKind::Literal(bits) if bits.as_slice() == [2.0_f32.to_bits()])
                    && component(z, 2)))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Temp(u32, bool),
    Scratch(u32),
    Position,
    Indexable(u32),
}

fn slot(place: &Place) -> Option<Slot> {
    match place {
        Place::Temp { register, int } => Some(Slot::Temp(*register, *int)),
        Place::Scratch(id) => Some(Slot::Scratch(*id)),
        Place::Position => Some(Slot::Position),
        Place::Indexable { register, .. } => Some(Slot::Indexable(*register)),
        _ => None,
    }
}

fn vector_lane(parts: &[Expr], mut lane: u8) -> Option<(&Expr, u8)> {
    for part in parts {
        if lane < part.ty.width {
            return Some((part, lane));
        }
        lane -= part.ty.width;
    }
    None
}

fn copied(expr: &Expr, lane: u8) -> bool {
    match &expr.kind {
        ExprKind::Read(place) => slot(place).is_some(),
        ExprKind::Swizzle(value, components) => components
            .get(usize::from(lane))
            .is_some_and(|&lane| copied(value, lane)),
        ExprKind::Vector(parts) => {
            vector_lane(parts, lane).is_some_and(|(part, lane)| copied(part, lane))
        }
        ExprKind::Bits(value) => copied(value, lane),
        _ => false,
    }
}

type Definitions = BTreeMap<(Slot, u8), usize>;

#[derive(Default)]
struct Flow {
    current: Definitions,
    nodes: Vec<(BTreeSet<usize>, bool)>,
    sinks: BTreeSet<usize>,
    clip: Vec<usize>,
}

impl Flow {
    fn node(&mut self, dependencies: BTreeSet<usize>, copied: bool) -> usize {
        let id = self.nodes.len();
        self.nodes.push((dependencies, copied));
        id
    }

    fn merge(&mut self, other: Definitions) {
        for (component, old) in other {
            match self.current.get(&component).copied() {
                Some(current) if old != current => {
                    let id = self.node(BTreeSet::from([current, old]), true);
                    self.current.insert(component, id);
                }
                Some(_) => {}
                None => {
                    self.current.insert(component, old);
                }
            }
        }
    }

    fn expr(&self, expr: &Expr, lane: u8) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        self.gather(expr, lane, &mut found);
        found
    }

    fn gather_all(&self, expr: &Expr, found: &mut BTreeSet<usize>) {
        for lane in 0..expr.ty.width {
            self.gather(expr, lane, found);
        }
    }

    fn gather(&self, expr: &Expr, lane: u8, found: &mut BTreeSet<usize>) {
        match &expr.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Read(place) => {
                if let Some(slot) = slot(place)
                    && let Some(id) = self.current.get(&(slot, lane))
                {
                    found.insert(*id);
                }
                match place {
                    Place::StereoMatrix { row, .. }
                    | Place::StereoPositionAt(row)
                    | Place::Uniform { row: Some(row), .. }
                    | Place::Block { row, .. }
                    | Place::Indexable { row, .. }
                    | Place::Word { index: row, .. }
                    | Place::Immediates(row) => self.gather(row, 0, found),
                    _ => {}
                }
            }
            ExprKind::Swizzle(value, lanes) => {
                if let Some(&lane) = lanes.get(usize::from(lane)) {
                    self.gather(value, lane, found);
                }
            }
            ExprKind::Vector(parts) => {
                if let Some((part, lane)) = vector_lane(parts, lane) {
                    self.gather(part, lane, found);
                }
            }
            ExprKind::Bits(value) | ExprKind::Convert(value) | ExprKind::Unary(_, value) => {
                self.gather(value, lane, found)
            }
            ExprKind::Binary(_, a, b) | ExprKind::Compare(_, a, b) => {
                self.gather(a, lane.min(a.ty.width - 1), found);
                self.gather(b, lane.min(b.ty.width - 1), found);
            }
            ExprKind::Call(function, args) => {
                for arg in args {
                    if *function == Function::Dot {
                        self.gather_all(arg, found);
                    } else {
                        self.gather(arg, lane.min(arg.ty.width - 1), found);
                    }
                }
            }
            ExprKind::Select(test, yes, no) => {
                self.gather(test, 0, found);
                self.gather(yes, lane, found);
                self.gather(no, lane, found);
            }
            ExprKind::TextureSize { level, .. } => self.gather(level, 0, found),
            ExprKind::Sample(sample) => {
                self.gather_all(&sample.coordinates, found);
                match &sample.mode {
                    SampleMode::Implicit => {}
                    SampleMode::Bias(a)
                    | SampleMode::Level(a)
                    | SampleMode::CompareLevelZero(a)
                    | SampleMode::Compare(a)
                    | SampleMode::Fetch(a) => self.gather_all(a, found),
                    SampleMode::Gradient(a, b) => {
                        self.gather_all(a, found);
                        self.gather_all(b, found);
                    }
                }
            }
        }
    }

    fn uses_clip(self) -> bool {
        let mut observable = BTreeSet::new();
        let mut queue: Vec<_> = self.sinks.into_iter().collect();
        while let Some(id) = queue.pop() {
            if observable.insert(id)
                && let Some((dependencies, _)) = self.nodes.get(id)
            {
                queue.extend(dependencies);
            }
        }
        let mut roots = BTreeSet::new();
        let mut queue = self.clip;
        while let Some(id) = queue.pop() {
            if observable.contains(&id) {
                return true;
            }
            if roots.insert(id)
                && let Some((dependencies, true)) = self.nodes.get(id)
            {
                queue.extend(dependencies);
            }
        }
        false
    }
}
