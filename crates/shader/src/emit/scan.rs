use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::Result;

use crate::ir::{Binary, Expr, ExprKind, Module, Place, SampleMode, Statement};

use super::{Stereo, bindings::CAMERA_POSITION, unsupported, width};

#[derive(Default)]
pub(super) struct Needs {
    pub eye: bool,
    pub vertex_id: bool,
    pub instance_id: bool,
    pub frag_coord: bool,
    pub gl_frag_coord: bool,
    pub frag_depth: bool,
    pub front_face: bool,
    pub globals: bool,
    pub stereo_members: BTreeSet<&'static str>,
    pub temps: BTreeSet<u32>,
    pub scratch_end: BTreeMap<u32, usize>,
    pub mirrored: BTreeSet<Option<usize>>,
    pub strides: BTreeMap<usize, u32>,
    statement: usize,
}

impl Needs {
    pub fn scan(module: &Module, stereo: Stereo) -> Result<Self> {
        let mut needs = Self::default();
        let mut defined = BTreeMap::new();
        let mut controls = Vec::new();
        for (index, statement) in module.body.iter().enumerate() {
            needs.statement = index;
            match statement {
                Statement::Let(id, value) => {
                    if defined.insert(*id, index).is_some() {
                        return Err(unsupported("duplicate scratch value"));
                    }
                    needs.scratch_end.entry(*id).or_insert(index);
                    needs.expr(value, 0)?;
                }
                Statement::Assign { place, value, .. } => {
                    needs.place(place, false, 0)?;
                    needs.expr(value, 0)?;
                }
                Statement::If(value) => {
                    controls.push(index);
                    needs.expr(value, 0)?;
                }
                Statement::Switch(value) => {
                    controls.push(index);
                    needs.expr(value, 0)?;
                }
                Statement::Return | Statement::Discard => {}
                _ => controls.push(index),
            }
        }
        for (id, end) in &mut needs.scratch_end {
            // Scratch values are normally local to a single lowered instruction.
            // Across blocks their dynamic lifetime can outlast the last lexical read.
            if let Some(&start) = defined.get(id)
                && let Some(control) =
                    controls.get(controls.partition_point(|control| *control <= start))
                && *control <= *end
            {
                *end = module.body.len();
            }
        }
        if needs.eye && stereo == Stereo::Mono {
            return Err(unsupported("stereo values in a mono program"));
        }
        Ok(needs)
    }

    fn expr(&mut self, expr: &Expr, depth: usize) -> Result<()> {
        if depth >= 128 {
            return Err(unsupported("deeply nested expression"));
        }
        width(expr.ty.width)?;
        let depth = depth + 1;
        match &expr.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Read(place) => self.place(place, true, depth)?,
            ExprKind::Swizzle(inner, _)
            | ExprKind::Bits(inner)
            | ExprKind::Convert(inner)
            | ExprKind::Unary(_, inner)
            | ExprKind::TextureSize { level: inner, .. } => self.expr(inner, depth)?,
            ExprKind::Vector(values) | ExprKind::Call(_, values) => {
                for value in values {
                    self.expr(value, depth)?;
                }
            }
            ExprKind::Binary(_, left, right) | ExprKind::Compare(_, left, right) => {
                self.expr(left, depth)?;
                self.expr(right, depth)?;
            }
            ExprKind::Select(condition, yes, no) => {
                self.expr(condition, depth)?;
                self.expr(yes, depth)?;
                self.expr(no, depth)?;
            }
            ExprKind::Sample(sample) => {
                self.expr(&sample.coordinates, depth)?;
                match &sample.mode {
                    SampleMode::Implicit => {}
                    SampleMode::Bias(value)
                    | SampleMode::Level(value)
                    | SampleMode::CompareLevelZero(value)
                    | SampleMode::Compare(value)
                    | SampleMode::Fetch(value) => self.expr(value, depth)?,
                    SampleMode::Gradient(dx, dy) => {
                        self.expr(dx, depth)?;
                        self.expr(dy, depth)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn place(&mut self, place: &Place, read: bool, depth: usize) -> Result<()> {
        match place {
            Place::Temp { register, .. } => {
                self.temps.insert(*register);
            }
            Place::Scratch(id) => {
                self.scratch_end.insert(*id, self.statement);
            }
            Place::Output(index) if read => {
                self.mirrored.insert(Some(*index));
            }
            Place::Position if read => {
                self.mirrored.insert(None);
            }
            Place::Eye => self.eye = true,
            Place::VertexId => self.vertex_id = true,
            Place::InstanceId => self.instance_id = true,
            Place::FragCoord => self.frag_coord = true,
            Place::GlFragCoord => {
                self.frag_coord = true;
                self.gl_frag_coord = true;
            }
            Place::FragDepth => self.frag_depth = true,
            Place::FrontFacing => self.front_face = true,
            Place::StereoMatrix { name, row } => {
                self.eye = true;
                self.globals = true;
                self.stereo_members.insert(name);
                self.expr(row, depth)?;
            }
            Place::StereoPosition => {
                self.eye = true;
                self.globals = true;
                self.stereo_members.insert(CAMERA_POSITION);
            }
            Place::StereoPositionAt(row) => {
                self.globals = true;
                self.stereo_members.insert(CAMERA_POSITION);
                self.expr(row, depth)?;
            }
            Place::Word { buffer, index } => {
                if let Some((_, stride, _)) = address(index)
                    && self
                        .strides
                        .insert(*buffer, stride)
                        .is_some_and(|known| known != stride)
                {
                    return Err(unsupported("inconsistent structured buffer stride"));
                }
                self.expr(index, depth)?;
            }
            Place::Indexable { row, .. }
            | Place::Immediates(row)
            | Place::Block { row, .. }
            | Place::Uniform { row: Some(row), .. } => self.expr(row, depth)?,
            _ => {}
        }
        Ok(())
    }
}

/// The lowerer flattens a structured address to element * words + wordOffset.
pub(super) fn address(index: &Expr) -> Option<(&Expr, u32, Option<&Expr>)> {
    let (start, offset) = match &index.kind {
        ExprKind::Binary(Binary::Add, start, offset) => (start.as_ref(), Some(offset.as_ref())),
        _ => (index, None),
    };
    let ExprKind::Binary(Binary::Multiply, element, words) = &start.kind else {
        return None;
    };
    let ExprKind::Literal(words) = &words.kind else {
        return None;
    };
    let [words] = words.as_slice() else {
        return None;
    };
    (1..=512)
        .contains(words)
        .then_some((element.as_ref(), *words * 4, offset))
}
