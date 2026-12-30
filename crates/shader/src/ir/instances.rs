//! Checks on buffers that hold one structure for each instance.
//!
//! Direct3D reads them by row, but Unity's OpenGL player looks for the names of
//! the array and its members, so GLSL has to read them by name.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Result};

use super::{
    Binary, Block, ElementLayout, Expr, ExprKind, Module, Place, Scalar, Statement,
    lower::identifier,
};

/// Refuses a structure whose members GLSL cannot name.
pub(super) fn check_names(element: &ElementLayout) -> Result<()> {
    identifier(&element.name)?;
    let mut names = BTreeSet::new();
    for member in &element.members {
        identifier(&member.name)?;
        if !matches!(member.columns, 1..=4) || !names.insert(&member.name) {
            return Err(Error::Unsupported(format!(
                "the shape of {} in {}",
                member.name, element.name
            )));
        }
    }
    if element.rows == 0 {
        return Err(Error::Unsupported(format!("no rows in {}", element.name)));
    }
    Ok(())
}

impl Block {
    /// Where OpenGL puts each member, and the size of an instance, in bytes.
    /// This differs from Direct3D for a vector that follows a smaller member.
    pub fn opengl_layout(&self) -> (Vec<u32>, u32) {
        let mut end = 0u32;
        let offsets = self.members.iter().map(|member| {
            let is_list = member.is_matrix || member.array_size > 0;
            let (align, size) = match member.columns {
                _ if is_list => (16, member.rows().saturating_mul(16)),
                1 => (4, 4),
                2 => (8, 8),
                3 => (16, 12),
                _ => (16, 16),
            };
            let offset = end.checked_next_multiple_of(align).unwrap_or(u32::MAX);
            end = offset.saturating_add(size);
            offset
        });
        (offsets.collect(), end)
    }
}

/// Splits a row of a block into the start of an instance, which is absent for
/// the first, and a number of rows.
pub(crate) fn split_row(row: &Expr) -> (Option<&Expr>, u32) {
    let literal = |expr: &Expr| match &expr.kind {
        ExprKind::Literal(bits) => bits.first().copied(),
        _ => None,
    };
    if let Some(row) = literal(row) {
        return (None, row);
    }
    if let ExprKind::Binary(Binary::Add, start, offset) = &row.kind
        && let Some(offset) = literal(offset)
    {
        return (Some(start), offset);
    }
    (Some(row), 0)
}

/// Direct3D allows no more.
const MAX_DEPTH: usize = 64;

/// Refuses a program unless each computed row it reads starts from a whole
/// number of instances. Reading by name would be wrong otherwise.
pub(super) fn check_indexes(module: &mut Module) -> Result<()> {
    if module.blocks.is_empty() {
        return Ok(());
    }
    let writes: Vec<Vec<(Key, u8)>> = module.body.iter().map(written).collect();
    let mut facts = Facts::default();
    // Where each open block of statements starts, and what was known there.
    let mut open: Vec<(usize, Facts)> = Vec::new();
    let ends = ends(&module.body);
    let blocks = &module.blocks;
    let mut valid = true;
    for (index, statement) in module.body.iter_mut().enumerate() {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::Block { block, row }) = &expr.kind {
                valid &= facts.starts_instance(blocks.get(*block), row);
            }
        });
        let forget = |facts: &mut Facts, start: usize| {
            let end = ends.get(&start).copied().unwrap_or(writes.len());
            for key in writes.get(start..end).unwrap_or_default().iter().flatten() {
                facts.0.remove(key);
            }
        };
        match statement {
            Statement::Let(id, value) => {
                let components: Vec<u8> = (0..value.ty.width).collect();
                facts.set(Key::Scratch(*id), &components, value);
            }
            Statement::Assign {
                place,
                components,
                value,
            } => {
                if let Some(key) = Key::of(place) {
                    facts.set(key, components, value);
                }
            }
            Statement::If(_) | Statement::Switch(_) => open.push((index, facts.clone())),
            Statement::Loop => {
                forget(&mut facts, index);
                open.push((index, facts.clone()));
            }
            Statement::Else => {
                if let Some((_, before)) = open.last() {
                    facts = before.clone();
                }
            }
            // The case before may run on into this one.
            Statement::Case(_) | Statement::Default => {
                if let Some((start, before)) = open.last() {
                    facts = before.clone();
                    forget(&mut facts, *start);
                }
            }
            Statement::EndIf | Statement::EndLoop | Statement::EndSwitch => {
                if let Some((start, before)) = open.pop() {
                    facts = before;
                    forget(&mut facts, start);
                }
            }
            _ => {}
        }
        if open.len() > MAX_DEPTH {
            return Err(Error::LimitExceeded("nested shader branches".into()));
        }
    }
    if valid {
        return Ok(());
    }
    Err(Error::Unsupported(
        "a computed row in the settings of an instance".into(),
    ))
}

/// The end of each block of statements, by its start.
fn ends(body: &[Statement]) -> BTreeMap<usize, usize> {
    let (mut open, mut ends) = (Vec::new(), BTreeMap::new());
    for (index, statement) in body.iter().enumerate() {
        match statement {
            Statement::If(_) | Statement::Switch(_) | Statement::Loop => open.push(index),
            Statement::EndIf | Statement::EndSwitch | Statement::EndLoop => {
                if let Some(start) = open.pop() {
                    ends.insert(start, index);
                }
            }
            _ => {}
        }
    }
    ends
}

/// Somewhere that a program can keep a number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Temp { register: u32, int: bool },
    Scratch(u32),
}

impl Key {
    fn of(place: &Place) -> Option<Self> {
        match place {
            Place::Temp { register, int } => Some(Self::Temp {
                register: *register,
                int: *int,
            }),
            Place::Scratch(id) => Some(Self::Scratch(*id)),
            _ => None,
        }
    }
}

/// The components that a statement writes.
fn written(statement: &Statement) -> Vec<(Key, u8)> {
    match statement {
        Statement::Let(id, value) => {
            let components = 0..value.ty.width;
            components.map(|item| (Key::Scratch(*id), item)).collect()
        }
        Statement::Assign {
            place, components, ..
        } => {
            let keys = Key::of(place).into_iter();
            keys.flat_map(|key| components.iter().map(move |item| (key, *item)))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// What each component is known to be a multiple of. Zero stands for zero
/// itself, which is a multiple of everything.
#[derive(Clone, Default)]
struct Facts(BTreeMap<(Key, u8), u32>);

impl Facts {
    fn starts_instance(&self, block: Option<&Block>, row: &Expr) -> bool {
        let Some(block) = block else {
            return false;
        };
        match split_row(row).0 {
            Some(start) => self
                .factor(start, 0)
                .checked_rem(block.rows)
                .is_some_and(|rest| rest == 0),
            None => true,
        }
    }

    fn set(&mut self, key: Key, components: &[u8], value: &Expr) {
        let factors: Vec<u32> = (0..components.len())
            .map(|index| self.factor(value, index))
            .collect();
        for (component, factor) in components.iter().zip(factors) {
            self.0.insert((key, *component), factor);
        }
    }

    fn factor(&self, expr: &Expr, component: usize) -> u32 {
        // One number can go to several components.
        let component = component.min(expr.width().saturating_sub(1));
        match &expr.kind {
            ExprKind::Literal(bits) if expr.ty.scalar != Scalar::Float => bits
                .get(component)
                .map_or(1, |bits| (*bits as i32).unsigned_abs()),
            ExprKind::Read(place) => Key::of(place)
                .and_then(|key| self.0.get(&(key, component as u8)))
                .copied()
                .unwrap_or(1),
            ExprKind::Swizzle(inner, components) => components
                .get(component)
                .map_or(1, |component| self.factor(inner, usize::from(*component))),
            ExprKind::Vector(parts) => {
                let mut rest = component;
                for part in parts {
                    if rest < part.width() {
                        return self.factor(part, rest);
                    }
                    rest -= part.width();
                }
                1
            }
            ExprKind::Bits(inner) => self.factor(inner, component),
            ExprKind::Convert(inner)
                if expr.ty.scalar != Scalar::Float && inner.ty.scalar != Scalar::Float =>
            {
                self.factor(inner, component)
            }
            ExprKind::Binary(operator, a, b) if expr.ty.scalar != Scalar::Float => {
                let left = self.factor(a, component);
                match operator {
                    Binary::Add | Binary::Subtract => common(left, self.factor(b, component)),
                    Binary::Multiply => left.checked_mul(self.factor(b, component)).unwrap_or(left),
                    Binary::ShiftLeft => match &b.kind {
                        ExprKind::Literal(bits) => bits
                            .get(component.min(b.width().saturating_sub(1)))
                            .and_then(|bits| 1u32.checked_shl(*bits))
                            .and_then(|scale| left.checked_mul(scale))
                            .unwrap_or(1),
                        _ => 1,
                    },
                    _ => 1,
                }
            }
            _ => 1,
        }
    }
}

fn common(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a.checked_rem(b).unwrap_or_default());
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        glsl::{self, Options},
        ir::{MemberLayout, Type},
        sm5::Stage,
    };

    const INDEX: Place = Place::Temp {
        register: 0,
        int: true,
    };

    fn member(name: &str, columns: u8, is_matrix: bool, offset: u32) -> MemberLayout {
        MemberLayout {
            name: name.into(),
            offset,
            scalar: Scalar::Float,
            columns,
            is_matrix,
            array_size: 0,
        }
    }

    fn matrices() -> ElementLayout {
        ElementLayout {
            name: "unity_Builtins0Array".into(),
            rows: 8,
            members: vec![
                member("unity_ObjectToWorldArray", 4, true, 0),
                member("unity_WorldToObjectArray", 4, true, 64),
            ],
        }
    }

    fn index() -> Expr {
        Expr::read(INDEX, Type::new(Scalar::Int, 4)).swizzle(&[0])
    }

    fn set_index(value: Expr) -> Statement {
        Statement::Assign {
            place: INDEX,
            components: vec![0],
            value,
        }
    }

    /// The first row of the instance being drawn.
    fn start(rows: i32) -> Expr {
        let id = Expr::read(Place::InstanceId, Type::new(Scalar::Uint, 1));
        Expr::binary(Binary::Multiply, id.bits(Scalar::Int), Expr::int(rows))
    }

    fn read(row: Expr) -> Statement {
        let row = Box::new(row);
        Statement::Assign {
            place: Place::Position,
            components: vec![0, 1, 2, 3],
            value: Expr::read(Place::Block { block: 0, row }, Type::new(Scalar::Float, 4)),
        }
    }

    fn module(element: ElementLayout, body: Vec<Statement>) -> Module {
        let mut module = Module::new(Stage::Vertex);
        module.blocks.push(Block {
            name: "UnityInstancing_PerDraw0".into(),
            rows: element.rows,
            array: element.name,
            members: element.members,
        });
        module.body = body;
        module
    }

    fn written(module: &Module) -> String {
        let options = Options {
            es31: true,
            multiview: false,
        };
        let pixel = Module::new(Stage::Pixel);
        glsl::write(module, &pixel, options).unwrap().source
    }

    #[test]
    fn instances_are_read_by_the_names_unity_looks_for() {
        let row = Expr::binary(Binary::Add, index(), Expr::int(5));
        let mut module = module(matrices(), vec![set_index(start(8)), read(row)]);
        check_names(&matrices()).unwrap();
        check_indexes(&mut module).unwrap();
        let source = written(&module);
        for expected in [
            "struct unity_Builtins0Array_Type {\n\
             \tvec4 hlslcc_mtx4x4unity_ObjectToWorldArray[4];\n\
             \tvec4 hlslcc_mtx4x4unity_WorldToObjectArray[4];\n};\n",
            "\tUNITY_UNIFORM unity_Builtins0Array_Type \
             unity_Builtins0Array[UNITY_RUNTIME_INSTANCING_ARRAY_SIZE];\n",
            "unity_Builtins0Array[bf_i0.x / 8].hlslcc_mtx4x4unity_WorldToObjectArray[1]",
        ] {
            assert!(source.contains(expected), "{expected}\n{source}");
        }
        // Such programs can be read again.
        glsl::parse::parse(&source, &bundle_fairy_core::Limits::default()).unwrap();
    }

    #[test]
    fn members_that_share_a_row_are_joined() {
        let element = ElementLayout {
            name: "PropsArray".into(),
            rows: 2,
            members: vec![
                member("_Color", 3, false, 0),
                member("_Glow", 1, false, 12),
                MemberLayout {
                    scalar: Scalar::Int,
                    ..member("_Mode", 1, false, 16)
                },
            ],
        };
        check_names(&element).unwrap();
        let source = written(&module(element.clone(), vec![read(Expr::int(2))]));
        assert!(
            source.contains("vec4(PropsArray[1]._Color, PropsArray[1]._Glow)"),
            "{source}"
        );
        let source = written(&module(element, vec![read(Expr::int(1))]));
        assert!(
            source.contains("vec4(intBitsToFloat(PropsArray[0]._Mode), 0.0, 0.0, 0.0)"),
            "{source}"
        );
    }

    #[test]
    fn opengl_may_place_members_elsewhere() {
        let layout = |members: Vec<MemberLayout>| {
            let element = ElementLayout {
                name: "PropsArray".into(),
                rows: 1,
                members,
            };
            check_names(&element).unwrap();
            module(element, Vec::new()).blocks.remove(0).opengl_layout()
        };
        let pair = |first, second, offset| {
            vec![
                member("_A", first, false, 0),
                member("_B", second, false, offset),
            ]
        };
        assert_eq!(layout(pair(3, 1, 12)), (vec![0, 12], 16));
        assert_eq!(layout(pair(1, 2, 4)), (vec![0, 8], 16));
        assert_eq!(layout(pair(1, 3, 4)), (vec![0, 16], 28));
        let list = MemberLayout {
            array_size: 3,
            ..member("_A", 1, false, 0)
        };
        // Direct3D puts it after the last number of the list.
        let after = member("_B", 1, false, 36);
        assert_eq!(layout(vec![list, after]), (vec![0, 48], 52));
    }

    #[test]
    fn refuses_two_members_with_one_name() {
        let mut element = matrices();
        element.members[1].name = "unity_ObjectToWorldArray".into();
        check_names(&element).unwrap_err();
    }

    #[test]
    fn rows_have_to_start_from_a_whole_instance() {
        let check = |body| check_indexes(&mut module(matrices(), body));
        let one = || Expr::int(1);
        check(vec![read(Expr::int(3))]).unwrap();
        check(vec![read(index())]).unwrap_err();
        check(vec![set_index(start(4)), read(index())]).unwrap_err();
        check(vec![set_index(start(16)), read(index())]).unwrap();
        let shifted = Expr::binary(Binary::ShiftLeft, start(1), Expr::int(3));
        check(vec![set_index(shifted), read(index())]).unwrap();
        // A number may change in a branch, or later in a loop.
        for (open, close) in [
            (Statement::If(one()), Statement::EndIf),
            (Statement::Loop, Statement::EndLoop),
        ] {
            let set = |value| {
                let body = [open.clone(), set_index(value), close.clone(), read(index())];
                [vec![set_index(start(8))], body.to_vec()].concat()
            };
            check(set(one())).unwrap_err();
            let unrelated = vec![
                set_index(start(8)),
                open.clone(),
                read(index()),
                close.clone(),
                read(index()),
            ];
            check(unrelated).unwrap();
        }
        // Other components are other numbers.
        let other = Statement::Assign {
            place: INDEX,
            components: vec![2],
            value: one(),
        };
        let beside = [Statement::If(one()), other, Statement::EndIf, read(index())];
        check([vec![set_index(start(8))], beside.to_vec()].concat()).unwrap();
        // Each branch starts with what was there before both.
        let branches = vec![
            set_index(start(8)),
            Statement::If(one()),
            set_index(one()),
            Statement::Else,
            read(index()),
            Statement::EndIf,
        ];
        check(branches.clone()).unwrap();
        check([branches, vec![read(index())]].concat()).unwrap_err();
        let late = vec![
            set_index(start(8)),
            Statement::Loop,
            read(index()),
            set_index(one()),
            Statement::EndLoop,
        ];
        check(late).unwrap_err();
    }
}
