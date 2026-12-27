//! Def-use analysis of bytecode temporaries.
//!
//! Registers have no type, and compilers reuse them freely. Each value written
//! to a component is followed to the places that read it. If any of those
//! treats it as an integer, it is kept in integer storage, which holds every
//! bit pattern. Keeping integers in floats is not safe, because GPUs may flush
//! small ones to zero.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bundle_fairy_core::{Error, Result};

use crate::sm5::{
    Component, Components, Index, Instruction, Opcode, Operand, OperandKind, Operation, Program,
    RegisterFile, SystemName,
};

/// How an instruction treats an operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    Float,
    Int,
    /// Copied without being looked at.
    Any,
    /// Not a value, such as a sampler.
    None,
}

/// Whether each component is read, and if so from which lane of the result.
pub(super) struct Shape {
    pub destination: Class,
    /// One for each source.
    pub sources: &'static [Class],
    /// Each result component depends only on the same lane of each source.
    pub by_lane: bool,
}

pub(super) fn shape(operation: &Operation) -> Result<Shape> {
    use Class::{Any, Float, Int, None};
    use Opcode as O;
    let (destination, sources, by_lane): (Class, &'static [Class], bool) = match operation.opcode {
        O::Mov => (Any, &[Any], true),
        O::Movc => (Any, &[Int, Any, Any], true),
        O::Add | O::Mul | O::Div | O::Min | O::Max => (Float, &[Float, Float], true),
        O::Mad => (Float, &[Float, Float, Float], true),
        O::Exp
        | O::Log
        | O::Frc
        | O::Rsq
        | O::Rcp
        | O::Sqrt
        | O::RoundNe
        | O::RoundNi
        | O::RoundPi
        | O::RoundZ
        | O::Sincos
        | O::DerivRtx
        | O::DerivRtxCoarse
        | O::DerivRtxFine
        | O::DerivRty
        | O::DerivRtyCoarse
        | O::DerivRtyFine => (Float, &[Float], true),
        O::Dp2 | O::Dp3 | O::Dp4 => (Float, &[Float, Float], false),
        O::Eq | O::Ne | O::Lt | O::Ge => (Int, &[Float, Float], true),
        O::Ieq
        | O::Ine
        | O::Ilt
        | O::Ige
        | O::Ult
        | O::Uge
        | O::Iadd
        | O::Imul
        | O::Umul
        | O::Udiv
        | O::Imax
        | O::Imin
        | O::Umax
        | O::Umin
        | O::And
        | O::Or
        | O::Xor
        | O::Ishl
        | O::Ishr
        | O::Ushr => (Int, &[Int, Int], true),
        O::Imad | O::Umad | O::Ubfe => (Int, &[Int, Int, Int], true),
        O::Bfi => (Int, &[Int, Int, Int, Int], true),
        O::Not | O::Ineg => (Int, &[Int], true),
        O::Itof | O::Utof => (Float, &[Int], true),
        O::Ftoi | O::Ftou => (Int, &[Float], true),
        O::Sample => (Float, &[Float, None, None], false),
        O::SampleB | O::SampleL | O::SampleC | O::SampleCLz => {
            (Float, &[Float, None, None, Float], false)
        }
        O::SampleD => (Float, &[Float, None, None, Float, Float], false),
        O::Ld => (Float, &[Int, None], false),
        O::Resinfo => (Float, &[Int, None], false),
        O::LdStructured => (Any, &[Int, Int, None], false),
        O::If | O::Breakc | O::Continuec | O::Retc | O::Discard | O::Switch | O::Case => {
            (None, &[Int], false)
        }
        O::EmitStream | O::CutStream | O::EmitthencutStream => (None, &[None], false),
        O::Emit
        | O::Cut
        | O::Emitthencut
        | O::Else
        | O::Endif
        | O::Loop
        | O::Endloop
        | O::Endswitch
        | O::Default
        | O::Break
        | O::Continue
        | O::Ret
        | O::Nop => (None, &[], false),
        other => return Err(Error::Unsupported(format!("translating {other} to GLSL"))),
    };
    Ok(Shape {
        destination,
        sources,
        by_lane,
    })
}

/// The component of `operand` used for lane `lane` of the result.
pub(super) fn lane(operand: &Operand, lane: u8) -> u8 {
    match operand.components {
        Components::Swizzle(swizzle) => swizzle.get(usize::from(lane)).map_or(0, |c| *c as u8),
        Components::Select(component) => component as u8,
        Components::Mask(_) => lane,
        Components::Scalar | Components::None => 0,
    }
}

/// The lanes a destination writes.
pub(super) fn written(operand: &Operand) -> Vec<u8> {
    match operand.components {
        Components::Mask(mask) => mask.components().map(|c| c as u8).collect(),
        Components::Scalar => vec![0],
        _ => Vec::new(),
    }
}

/// The lanes of a source that an instruction reads.
pub(super) fn read_lanes(operation: &Operation, source: usize) -> Result<Vec<u8>> {
    use Opcode as O;
    let all = |count: u8| (0..count).collect::<Vec<_>>();
    let shape = shape(operation)?;
    if shape.by_lane {
        let mut lanes = BTreeSet::new();
        let destinations = operation.opcode.destinations();
        for destination in operation.operands.iter().take(destinations) {
            lanes.extend(written(destination));
        }
        return Ok(lanes.into_iter().collect());
    }
    Ok(match (operation.opcode, source) {
        (O::Dp2, _) => all(2),
        (O::Dp3, _) => all(3),
        (O::Dp4, _) => all(4),
        (O::Sample | O::SampleB | O::SampleL | O::SampleC | O::SampleCLz | O::Ld, 0) => all(4),
        (O::SampleD, 0 | 3 | 4) => all(4),
        _ => all(1),
    })
}

/// Which stores and loads use integer storage.
#[derive(Debug, Default)]
pub(super) struct Storage {
    /// Instruction, register and component.
    reads: HashSet<(usize, u32, u8)>,
    writes: HashSet<(usize, u32, u8)>,
    /// Dead temporary lanes of each resinfo, keyed by instruction, not register.
    pub unused_query_lanes: HashMap<usize, u32>,
    pub uses_clip_space: bool,
}

impl Storage {
    pub fn reads_int(&self, instruction: usize, register: u32, component: u8) -> bool {
        self.reads.contains(&(instruction, register, component))
    }

    pub fn writes_int(&self, instruction: usize, register: u32, component: u8) -> bool {
        self.writes.contains(&(instruction, register, component))
    }
}

/// What the analysis has to know about the world outside the temporaries.
pub(super) struct Outside<'a> {
    /// If this constant is part of a projection matrix, which axis of clip space
    /// it adds to, where that is [`UP`] or [`DEPTH`].
    pub clip_axis: &'a dyn Fn(&Operand, u8) -> Option<u8>,
    /// The output register that holds the position.
    pub position: Option<u32>,
}

/// Axes of clip space that Direct3D and OpenGL treat differently.
pub(super) const UP: u8 = 1;
pub(super) const DEPTH: u8 = 2;

type State = HashMap<(u32, u8), usize>;

/// A value: one written by an instruction, or a choice between others where
/// control flow meets.
#[derive(Debug, Default)]
struct Node {
    choices: Vec<usize>,
    used: bool,
    clip_axis: Option<u8>,
}

enum Frame {
    If {
        /// The state when the condition is false.
        otherwise: Option<State>,
    },
    Loop {
        start: State,
        breaks: Vec<State>,
    },
    Switch {
        entry: Option<State>,
        breaks: Vec<State>,
        has_default: bool,
    },
}

/// Bounds the work for hostile programs with deep control flow.
const MAX_COPIED: usize = 20_000_000;

struct Flow<'a> {
    outside: Outside<'a>,
    nodes: Vec<Node>,
    /// Union-find over nodes that must share storage.
    parents: Vec<usize>,
    int: Vec<bool>,
    reads: Vec<((usize, u32, u8), usize)>,
    writes: Vec<((usize, u32, u8), usize)>,
    keys: Vec<(u32, u8)>,
    copied: usize,
    uses_clip_space: bool,
}

pub(super) fn analyze(program: &Program, outside: Outside) -> Result<Storage> {
    let mut keys = BTreeSet::new();
    for instruction in &program.instructions {
        if let Instruction::Operation(operation) = instruction {
            let destinations = operation.opcode.destinations();
            for operand in operation.operands.iter().take(destinations) {
                if let Some((RegisterFile::Temp, Some(register))) = operand.register() {
                    keys.extend(written(operand).into_iter().map(|lane| (register, lane)));
                }
            }
        }
    }
    let mut flow = Flow {
        outside,
        nodes: Vec::new(),
        parents: Vec::new(),
        int: Vec::new(),
        reads: Vec::new(),
        writes: Vec::new(),
        keys: keys.into_iter().collect(),
        copied: 0,
        uses_clip_space: false,
    };
    flow.walk(program)?;
    flow.join_choices();
    let mut storage = Storage {
        uses_clip_space: flow.uses_clip_space,
        ..Storage::default()
    };
    for (key, node) in std::mem::take(&mut flow.reads) {
        if flow.is_int(node) {
            storage.reads.insert(key);
        }
    }
    for (key, node) in std::mem::take(&mut flow.writes) {
        if matches!(program.instructions.get(key.0), Some(Instruction::Operation(op)) if op.opcode == Opcode::Resinfo)
            && flow.nodes.get(node).is_some_and(|value| !value.used)
        {
            *storage.unused_query_lanes.entry(key.0).or_default() |= 1 << key.2;
        }
        if flow.is_int(node) {
            storage.writes.insert(key);
        }
    }
    Ok(storage)
}

impl Flow<'_> {
    fn walk(&mut self, program: &Program) -> Result<()> {
        let mut state = Some(State::new());
        let mut frames: Vec<Frame> = Vec::new();
        for (index, instruction) in program.instructions.iter().enumerate() {
            let Instruction::Operation(operation) = instruction else {
                continue;
            };
            let unreachable = State::new();
            let sources = self.sources(index, operation, state.as_ref().unwrap_or(&unreachable))?;
            match operation.opcode {
                Opcode::If => frames.push(Frame::If {
                    otherwise: self.copy(&state)?,
                }),
                Opcode::Else => match frames.last_mut() {
                    Some(Frame::If { otherwise }) => std::mem::swap(otherwise, &mut state),
                    _ => return Err(unbalanced()),
                },
                Opcode::Endif => match frames.pop() {
                    Some(Frame::If { otherwise }) => {
                        state = self.merge([state, otherwise].into_iter().flatten().collect())?;
                    }
                    _ => return Err(unbalanced()),
                },
                Opcode::Loop => {
                    let entry = state.unwrap_or_default();
                    // A projected position that goes round a loop is not followed.
                    let tracked = entry.values().any(|node| self.clip_axis(*node).is_some());
                    self.uses_clip_space |= tracked;
                    let mut start = State::new();
                    self.charge(self.keys.len())?;
                    for key in self.keys.clone() {
                        let node = self.node(Node {
                            choices: entry.get(&key).copied().into_iter().collect(),
                            ..Node::default()
                        });
                        start.insert(key, node);
                    }
                    self.charge(start.len())?;
                    frames.push(Frame::Loop {
                        start: start.clone(),
                        breaks: Vec::new(),
                    });
                    state = Some(start);
                }
                Opcode::Endloop => match frames.pop() {
                    Some(Frame::Loop { start, breaks }) => {
                        self.go_round(&start, state.as_ref())?;
                        state = self.merge(breaks)?;
                    }
                    _ => return Err(unbalanced()),
                },
                Opcode::Continue | Opcode::Continuec => {
                    let start = frames.iter().rev().find_map(|frame| match frame {
                        Frame::Loop { start, .. } => Some(start),
                        _ => None,
                    });
                    self.go_round(start.ok_or_else(unbalanced)?, state.as_ref())?;
                    if operation.opcode == Opcode::Continue {
                        state = None;
                    }
                }
                Opcode::Break | Opcode::Breakc => {
                    let leaving = self.copy(&state)?;
                    let breaks = frames.iter_mut().rev().find_map(|frame| match frame {
                        Frame::Loop { breaks, .. } | Frame::Switch { breaks, .. } => Some(breaks),
                        Frame::If { .. } => None,
                    });
                    breaks.ok_or_else(unbalanced)?.extend(leaving);
                    if operation.opcode == Opcode::Break {
                        state = None;
                    }
                }
                Opcode::Switch => frames.push(Frame::Switch {
                    entry: state.take(),
                    breaks: Vec::new(),
                    has_default: false,
                }),
                Opcode::Case | Opcode::Default => {
                    let Some(Frame::Switch {
                        entry, has_default, ..
                    }) = frames.last_mut()
                    else {
                        return Err(unbalanced());
                    };
                    *has_default |= operation.opcode == Opcode::Default;
                    let entry = self.copy(entry)?;
                    state = self.merge([state, entry].into_iter().flatten().collect())?;
                }
                Opcode::Endswitch => match frames.pop() {
                    Some(Frame::Switch {
                        entry,
                        mut breaks,
                        has_default,
                    }) => {
                        breaks.extend(state);
                        if !has_default {
                            breaks.extend(entry);
                        }
                        state = self.merge(breaks)?;
                    }
                    _ => return Err(unbalanced()),
                },
                Opcode::Ret => state = None,
                _ => self.destinations(index, operation, &sources, state.as_mut())?,
            }
        }
        if frames.is_empty() {
            Ok(())
        } else {
            Err(unbalanced())
        }
    }

    /// Records every register read. Returns the values read by each source,
    /// by lane, for sources that are plain temporaries.
    fn sources(
        &mut self,
        index: usize,
        operation: &Operation,
        state: &State,
    ) -> Result<Vec<HashMap<u8, usize>>> {
        let shape = shape(operation)?;
        let destinations = operation.opcode.destinations();
        let mut found = Vec::new();
        for destination in operation.operands.iter().take(destinations) {
            self.indices(index, destination, state);
        }
        for (number, operand) in operation.operands.iter().skip(destinations).enumerate() {
            self.indices(index, operand, state);
            let mut lanes = HashMap::new();
            let class = shape.sources.get(number).copied().unwrap_or(Class::None);
            if let Some((RegisterFile::Temp, Some(register))) = operand.register()
                && class != Class::None
            {
                for result in read_lanes(operation, number)? {
                    let component = lane(operand, result);
                    if let Some(node) = self.read(index, register, component, state) {
                        if class == Class::Int {
                            self.mark_int(node);
                        }
                        lanes.insert(result, node);
                    }
                }
            }
            found.push(lanes);
        }
        Ok(found)
    }

    /// Registers used to compute an index are integers.
    fn indices(&mut self, index: usize, operand: &Operand, state: &State) {
        let OperandKind::Register { indices, .. } = &operand.kind else {
            return;
        };
        for item in indices {
            let Index::Relative { base, .. } = item else {
                continue;
            };
            self.indices(index, base, state);
            if let Some((RegisterFile::Temp, Some(register))) = base.register()
                && let Some(node) = self.read(index, register, lane(base, 0), state)
            {
                self.mark_int(node);
                self.observe(node);
            }
        }
    }

    fn read(&mut self, index: usize, register: u32, component: u8, state: &State) -> Option<usize> {
        let node = *state.get(&(register, component))?;
        if let Some(node) = self.nodes.get_mut(node) {
            node.used = true;
        }
        self.reads.push(((index, register, component), node));
        Some(node)
    }

    fn destinations(
        &mut self,
        index: usize,
        operation: &Operation,
        sources: &[HashMap<u8, usize>],
        mut state: Option<&mut State>,
    ) -> Result<()> {
        let shape = shape(operation)?;
        let opcode = operation.opcode;
        let axes = self.clip_axes(operation, sources);
        for operand in operation.operands.iter().take(opcode.destinations()) {
            let target = operand.register();
            for lane in written(operand) {
                let axis = axes.get(&lane).copied();
                match target {
                    Some((RegisterFile::Temp, Some(register))) => {
                        let node = self.node(Node {
                            clip_axis: axis,
                            ..Node::default()
                        });
                        self.writes.push(((index, register, lane), node));
                        if shape.destination == Class::Int {
                            self.mark_int(node);
                        }
                        if shape.destination == Class::Any && shape.by_lane {
                            // A copy should not have to change storage.
                            let first = usize::from(opcode == Opcode::Movc);
                            for source in sources.iter().skip(first) {
                                if let Some(source) = source.get(&lane) {
                                    self.join(node, *source);
                                }
                            }
                        }
                        if let Some(state) = state.as_deref_mut() {
                            state.insert((register, lane), node);
                        }
                    }
                    Some((RegisterFile::Output, Some(register)))
                        if Some(register) == self.outside.position
                            && matches!(lane, UP | DEPTH) =>
                    {
                        // A position made in another way is meant for
                        // Direct3D's clip space as it is.
                        self.uses_clip_space |= axis != Some(lane);
                    }
                    _ => self.uses_clip_space |= axis.is_some(),
                }
            }
        }
        Ok(())
    }

    // Clip space. A vertex shader normally multiplies a position by the
    // projection and writes the result, which is right in any convention. Any
    // other use of its height or depth makes the convention matter.

    fn clip_axis(&self, node: usize) -> Option<u8> {
        self.nodes.get(node).and_then(|node| node.clip_axis)
    }

    fn observe(&mut self, node: usize) {
        self.uses_clip_space |= self.clip_axis(node).is_some();
    }

    /// The lanes whose result is a projected height or depth, and which it is.
    /// Notes any other use.
    fn clip_axes(
        &mut self,
        operation: &Operation,
        sources: &[HashMap<u8, usize>],
    ) -> BTreeMap<u8, u8> {
        let shape = match shape(operation) {
            Ok(shape) if shape.by_lane => shape,
            _ => {
                let nodes: Vec<_> = sources.iter().flat_map(HashMap::values).copied().collect();
                nodes.into_iter().for_each(|node| self.observe(node));
                let operands = operation.operands.iter();
                let mut operands = operands.skip(operation.opcode.destinations());
                self.uses_clip_space |= operands.any(|operand| {
                    (0..4).any(|lane| (self.outside.clip_axis)(operand, lane).is_some())
                });
                return BTreeMap::new();
            }
        };
        let count = operation.opcode.destinations();
        let mut lanes = BTreeSet::new();
        for destination in operation.operands.iter().take(count) {
            lanes.extend(written(destination));
        }
        let mut found = BTreeMap::new();
        for lane in lanes {
            // For each source: is it a projection row, or a value made of them?
            let kinds: Vec<(Option<u8>, Option<u8>)> = (0..shape.sources.len())
                .map(|number| {
                    let row = operation
                        .operands
                        .get(count + number)
                        .and_then(|operand| (self.outside.clip_axis)(operand, lane));
                    let value = sources
                        .get(number)
                        .and_then(|lanes| lanes.get(&lane))
                        .and_then(|node| self.clip_axis(*node));
                    (row, value)
                })
                .collect();
            let mut axes = kinds.iter().filter_map(|(row, value)| row.or(*value));
            let Some(axis) = axes.next() else {
                continue;
            };
            let same = axes.all(|other| other == axis);
            let any = |kind: &(Option<u8>, Option<u8>)| kind.0.or(kind.1).is_some();
            let neither = |kind: &(Option<u8>, Option<u8>)| !any(kind);
            let plain = !operation.saturate
                && operation
                    .operands
                    .iter()
                    .skip(count)
                    .all(|operand| !operand.negate && !operand.absolute);
            // One term of the product: a row times part of the position.
            let term = |a: &(Option<u8>, Option<u8>), b: &(Option<u8>, Option<u8>)| {
                (a.0.is_some() && neither(b)) || (b.0.is_some() && neither(a))
            };
            let linear = plain
                && same
                && match (operation.opcode, kinds.as_slice()) {
                    (Opcode::Mov, [a]) => any(a),
                    (Opcode::Mul, [a, b]) => term(a, b),
                    (Opcode::Mad, [a, b, c]) => term(a, b) && any(c),
                    (Opcode::Add, [a, b]) => any(a) && any(b),
                    _ => false,
                };
            if linear {
                found.insert(lane, axis);
            } else {
                self.uses_clip_space = true;
            }
        }
        found
    }

    // States

    fn charge(&mut self, entries: usize) -> Result<()> {
        self.copied = self.copied.saturating_add(entries);
        if self.copied > MAX_COPIED {
            return Err(Error::LimitExceeded("shader control flow".into()));
        }
        Ok(())
    }

    fn copy(&mut self, state: &Option<State>) -> Result<Option<State>> {
        self.charge(state.as_ref().map_or(0, State::len))?;
        Ok(state.clone())
    }

    /// `None` if no path gets here.
    fn merge(&mut self, states: Vec<State>) -> Result<Option<State>> {
        let mut choices: HashMap<(u32, u8), Vec<usize>> = HashMap::new();
        self.charge(states.iter().map(State::len).sum())?;
        let paths = states.len();
        for (key, node) in states.into_iter().flatten() {
            choices.entry(key).or_default().push(node);
        }
        if paths == 0 {
            return Ok(None);
        }
        let mut merged = State::new();
        // Sorted, so that the result does not depend on hash order.
        let mut choices: Vec<_> = choices.into_iter().collect();
        choices.sort_unstable();
        for (key, mut nodes) in choices {
            nodes.sort_unstable();
            nodes.dedup();
            let node = match nodes.as_slice() {
                [only] => *only,
                _ => {
                    let mut inputs = nodes.iter();
                    self.uses_clip_space |= inputs.any(|node| self.clip_axis(*node).is_some());
                    self.node(Node {
                        choices: nodes,
                        ..Node::default()
                    })
                }
            };
            merged.insert(key, node);
        }
        Ok(Some(merged))
    }

    fn go_round(&mut self, start: &State, end: Option<&State>) -> Result<()> {
        let Some(end) = end else {
            return Ok(());
        };
        self.charge(end.len())?;
        for (key, node) in end {
            if let Some(start) = start.get(key)
                && let Some(start) = self.nodes.get_mut(*start)
            {
                start.choices.push(*node);
            }
        }
        Ok(())
    }

    // Nodes

    fn node(&mut self, node: Node) -> usize {
        self.nodes.push(node);
        self.parents.push(self.parents.len());
        self.int.push(false);
        self.nodes.len() - 1
    }

    fn root(&mut self, mut node: usize) -> usize {
        while let Some(parent) = self.parents.get(node).copied()
            && parent != node
        {
            let above = self.parents.get(parent).copied().unwrap_or(parent);
            if let Some(slot) = self.parents.get_mut(node) {
                *slot = above;
            }
            node = above;
        }
        node
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        if a != b {
            if self.int.get(b).copied().unwrap_or(false) {
                self.mark_int(a);
            }
            if let Some(parent) = self.parents.get_mut(b) {
                *parent = a;
            }
        }
    }

    fn mark_int(&mut self, node: usize) {
        let root = self.root(node);
        if let Some(slot) = self.int.get_mut(root) {
            *slot = true;
        }
    }

    fn is_int(&mut self, node: usize) -> bool {
        let root = self.root(node);
        self.int.get(root).copied().unwrap_or(false)
    }

    /// Every value that can reach a read has to be in the same storage.
    fn join_choices(&mut self) {
        let used = self.nodes.iter().enumerate();
        let mut pending: Vec<usize> = used
            .filter(|(_, node)| node.used && !node.choices.is_empty())
            .map(|(index, _)| index)
            .collect();
        while let Some(index) = pending.pop() {
            let choices = match self.nodes.get_mut(index) {
                Some(node) => std::mem::take(&mut node.choices),
                None => continue,
            };
            for choice in choices {
                self.join(index, choice);
                if let Some(node) = self.nodes.get_mut(choice) {
                    node.used = true;
                    if !node.choices.is_empty() {
                        pending.push(choice);
                    }
                }
            }
        }
    }
}

fn unbalanced() -> Error {
    Error::Malformed("unbalanced shader control flow".into())
}

/// The output register that holds the position.
pub(super) fn position_register(program: &Program) -> Option<u32> {
    use crate::sm5::Declaration;
    program.instructions.iter().find_map(|item| match item {
        Instruction::Declaration(Declaration::Output {
            register,
            system: Some(system),
        }) if system.name == SystemName::Position => register.register()?.1,
        _ => None,
    })
}

/// Component numbers in register order.
pub(super) const fn number(component: Component) -> u8 {
    component as u8
}
