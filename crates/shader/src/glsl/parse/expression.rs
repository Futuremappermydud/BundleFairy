use super::*;
use crate::ir::{Binary, Comparison, ExprKind, Function, Sample, SampleMode, Unary};

mod calls;

pub(super) fn implicit_conversion(from: DataType, to: DataType) -> bool {
    matches!((from, to), (DataType::Vector(a), DataType::Vector(b))
        if a.width == b.width && a.scalar != Scalar::Float && b.scalar == Scalar::Float)
}

pub(super) fn boolean_scalar(value: Value, line: usize) -> Result<Expr> {
    if value.ty() != DataType::Bool(1) {
        return Err(malformed(line, "expected a scalar boolean"));
    }
    value.expr(line)
}

fn binary(operator: Binary, left: Expr, right: Expr) -> Expr {
    Expr::binary(operator, left, right)
}

fn compare(operator: Comparison, left: Expr, right: Expr) -> Expr {
    Expr::new(
        Scalar::Int,
        1,
        ExprKind::Compare(operator, Box::new(left), Box::new(right)),
    )
}

fn select(test: Expr, yes: Expr, no: Expr) -> Expr {
    Expr::new(
        yes.ty.scalar,
        yes.width(),
        ExprKind::Select(Box::new(test), Box::new(yes), Box::new(no)),
    )
}

fn literal(ty: Type, words: Vec<u32>) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Literal(words),
    }
}

pub(super) fn logical_not(expr: Expr) -> Expr {
    if let Some(words) = fold(&expr) {
        return literal(expr.ty, words.into_iter().map(|word| !word).collect());
    }
    Expr::new(
        Scalar::Int,
        expr.width(),
        ExprKind::Unary(Unary::Not, Box::new(expr)),
    )
}

fn vector_cmp(operator: Comparison, left: Expr, right: Expr) -> Expr {
    if left.width() == 1 {
        return compare(operator, left, right);
    }
    Expr::vector(
        (0..left.ty.width)
            .map(|i| {
                compare(
                    operator,
                    left.clone().swizzle(&[i]),
                    right.clone().swizzle(&[i]),
                )
            })
            .collect(),
    )
}

fn truth(expr: Expr) -> Expr {
    let zero = literal(expr.ty, vec![0; expr.width()]);
    vector_cmp(Comparison::NotEqual, expr, zero)
}

fn comparison(operator: &str, left: Expr, right: Expr) -> Option<Expr> {
    let (operator, left, right) = match operator {
        "==" => (Comparison::Equal, left, right),
        "!=" => (Comparison::NotEqual, left, right),
        "<" => (Comparison::Less, left, right),
        "<=" => (Comparison::GreaterEqual, right, left),
        ">" => (Comparison::Less, right, left),
        ">=" => (Comparison::GreaterEqual, left, right),
        _ => return None,
    };
    Some(vector_cmp(operator, left, right))
}

pub(super) fn constant_int(expr: &Expr) -> Option<u32> {
    if expr.ty.scalar == Scalar::Float || expr.width() != 1 {
        return None;
    }
    fold(expr)?.first().copied()
}

pub(super) fn fold(expr: &Expr) -> Option<Vec<u32>> {
    let values = match &expr.kind {
        ExprKind::Literal(words) => words.clone(),
        ExprKind::Swizzle(value, components) => {
            let words = fold(value)?;
            components
                .iter()
                .map(|component| words.get(usize::from(*component)).copied())
                .collect::<Option<Vec<_>>>()?
        }
        ExprKind::Vector(parts) => {
            let mut words = Vec::new();
            for part in parts {
                words.extend(fold(part)?);
            }
            words
        }
        ExprKind::Bits(value) => fold(value)?,
        ExprKind::Convert(value) => fold(value)?
            .into_iter()
            .map(|word| match (value.ty.scalar, expr.ty.scalar) {
                (Scalar::Float, Scalar::Int) => f32::from_bits(word) as i32 as u32,
                (Scalar::Float, Scalar::Uint) => f32::from_bits(word) as u32,
                (Scalar::Int, Scalar::Float) => (word as i32 as f32).to_bits(),
                (Scalar::Uint, Scalar::Float) => (word as f32).to_bits(),
                _ => word,
            })
            .collect(),
        ExprKind::Unary(operator, value) => fold(value)?
            .into_iter()
            .map(|word| match operator {
                Unary::Not => !word,
                Unary::Negate if value.ty.scalar == Scalar::Float => word ^ 0x8000_0000,
                Unary::Negate => word.wrapping_neg(),
            })
            .collect(),
        ExprKind::Binary(operator, left, right) if left.ty.scalar != Scalar::Float => fold(left)?
            .into_iter()
            .zip(fold(right)?)
            .map(|(a, b)| {
                let signed = left.ty.scalar == Scalar::Int;
                let result = match operator {
                    Binary::Add => a.wrapping_add(b),
                    Binary::Subtract => a.wrapping_sub(b),
                    Binary::Multiply => a.wrapping_mul(b),
                    Binary::Divide if signed => (a as i32).checked_div(b as i32)? as u32,
                    Binary::Remainder if signed => (a as i32).checked_rem(b as i32)? as u32,
                    Binary::Divide => a.checked_div(b)?,
                    Binary::Remainder => a.checked_rem(b)?,
                    Binary::And => a & b,
                    Binary::Or => a | b,
                    Binary::Xor => a ^ b,
                    Binary::ShiftLeft if b < 32 => a << b,
                    Binary::ShiftRight if b < 32 && signed => ((a as i32) >> b) as u32,
                    Binary::ShiftRight if b < 32 => a >> b,
                    _ => return None,
                };
                Some(result)
            })
            .collect::<Option<Vec<_>>>()?,
        _ => return None,
    };
    Some(values)
}

pub(super) fn constant(expr: &Expr) -> bool {
    fold(expr).is_some()
}

impl<'a> Parser<'a, '_> {
    pub(super) fn expression(&mut self) -> Result<Value> {
        let result = self.pratt(0, 0)?;
        count_nodes(&result, &mut self.ir_budget)?;
        Ok(result)
    }

    fn pratt(&mut self, minimum: u8, depth: usize) -> Result<Value> {
        if depth > DEPTH {
            return Err(limit("expression nesting"));
        }
        let mut left = self.unary(depth)?;
        for _ in 0..DEPTH {
            let Some(operator) = self.peek() else {
                return Ok(left);
            };
            if operator == "?" && minimum == 0 {
                self.next()?;
                let test = boolean_scalar(left, self.line())?;
                let yes = self.pratt(0, depth + 1)?;
                self.require(":")?;
                let no = self.pratt(0, depth + 1)?;
                let (yes, no, ty) = self.same(yes, no, false)?;
                return self.checked(Value::numeric(
                    select(test, yes, no),
                    matches!(ty, DataType::Bool(_)),
                ));
            }
            let Some(precedence) = precedence(operator).filter(|value| *value >= minimum) else {
                return Ok(left);
            };
            self.next()?;
            let right = self.pratt(precedence + 1, depth + 1)?;
            left = self.binary(operator, left, right)?;
        }
        Err(limit("operator chain"))
    }

    fn unary(&mut self, depth: usize) -> Result<Value> {
        if depth > DEPTH {
            return Err(limit("unary nesting"));
        }
        let line = self.line();
        let mut value = if matches!(self.peek(), Some("+" | "-" | "~" | "!")) {
            let op = self.next()?.text;
            let input = self.unary(depth + 1)?;
            let data = input.ty();
            let value = input.expr(line)?;
            match (op, data) {
                ("+", DataType::Vector(_)) => Value::numeric(value, false),
                ("-", DataType::Vector(_)) => Value::numeric(value.negate(), false),
                ("~", DataType::Vector(ty)) if ty.scalar != Scalar::Float => Value::numeric(
                    Expr::new(
                        ty.scalar,
                        value.width(),
                        ExprKind::Unary(Unary::Not, Box::new(value)),
                    ),
                    false,
                ),
                ("!", DataType::Bool(1)) => Value::numeric(logical_not(value), true),
                _ => return Err(malformed(line, "invalid unary operator type")),
            }
        } else {
            self.primary(depth)?
        };
        for _ in 0..DEPTH {
            if self.eat(".") {
                let field = self.identifier()?;
                value = self.swizzle(value, field)?;
            } else if self.eat("[") {
                let index = self.index_body(depth)?;
                value = self.index_value(value, index)?;
            } else {
                return self.checked(value);
            }
        }
        Err(limit("postfix chain"))
    }

    fn primary(&mut self, depth: usize) -> Result<Value> {
        let token = self.next()?;
        if token.text == "(" {
            let value = self.pratt(0, depth + 1)?;
            self.require(")")?;
            return Ok(value);
        }
        match token.text {
            "true" => return Ok(Value::numeric(Expr::int(-1), true)),
            "false" => return Ok(Value::numeric(Expr::int(0), true)),
            _ => {}
        }
        if token.kind == Kind::Number {
            let word = token.text;
            let hex = word.starts_with("0x") || word.starts_with("0X");
            let float = !hex && word.contains(['.', 'e', 'E', 'f', 'F']);
            let value = if float {
                let f = word
                    .trim_end_matches(['f', 'F'])
                    .parse::<f32>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .ok_or_else(|| malformed(token.line, "invalid float literal"))?;
                Expr::float(f)
            } else {
                let word_value = super::preprocess::integer(word)
                    .ok_or_else(|| malformed(token.line, "invalid integer literal"))?;
                let ty = if word.ends_with(['u', 'U']) {
                    UINT
                } else {
                    INT
                };
                literal(ty, vec![word_value])
            };
            return Ok(Value::numeric(value, false));
        }
        if token.kind != Kind::Word {
            return Err(malformed(
                token.line,
                format_args!("expected expression, found {}", token.text),
            ));
        }
        if self.eat("(") {
            let mut args = Vec::new();
            if !self.eat(")") {
                loop {
                    if args.len() >= 32 {
                        return Err(limit("argument count"));
                    }
                    args.push(self.pratt(0, depth + 1)?);
                    if self.eat(")") {
                        break;
                    }
                    self.require(",")?;
                }
            }
            return self.call(token.text, args);
        }

        let binding = self
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(token.text))
            .cloned()
            .or_else(|| self.builtin(token.text))
            .ok_or_else(|| unsupported(token.line, format_args!("identifier {}", token.text)))?;
        self.load(binding, depth)
    }

    fn builtin(&self, name: &str) -> Option<Binding> {
        let vertex = self.module.stage == Stage::Vertex;
        let (place, data, writable) = match name {
            "gl_Position" if vertex => (Place::Position, DataType::Vector(VEC4), true),
            "gl_ViewID_OVR" if vertex && self.multiview => {
                (Place::Eye, DataType::Vector(UINT), false)
            }
            "gl_VertexID" if vertex => (Place::VertexId, DataType::Vector(INT), false),
            "gl_InstanceID" if vertex => (Place::InstanceId, DataType::Vector(INT), false),
            "gl_FragCoord" if !vertex => (Place::GlFragCoord, DataType::Vector(VEC4), false),
            "gl_FragDepth" if !vertex => (Place::FragDepth, DataType::Vector(FLOAT), true),
            "gl_FrontFacing" if !vertex => (Place::FrontFacing, DataType::Bool(1), false),
            _ => return None,
        };
        Some(Binding::Value {
            data,
            place,
            writable,
        })
    }

    fn load(&mut self, binding: Binding, depth: usize) -> Result<Value> {
        let read_at = |place: Place, data: DataType, lane: u8, writable: bool| {
            let ty = data.ir().ok_or_else(|| malformed(0, "nonnumeric place"))?;
            let storage_scalar = if matches!(
                place,
                Place::Temp { int: true, .. } | Place::Eye | Place::Indexable { .. }
            ) {
                Scalar::Int
            } else {
                ty.scalar
            };
            let storage_width = match place {
                Place::Temp { .. }
                | Place::Indexable { .. }
                | Place::Immediates(..)
                | Place::Block { .. }
                | Place::StereoMatrix { .. } => 4,
                _ => ty.width,
            };
            let storage = Type::new(storage_scalar, storage_width);
            let mut expr = Expr::read(place.clone(), storage);
            if lane > 0 || ty.width < storage_width {
                let lanes: Vec<u8> = (lane..lane + ty.width).collect();
                expr = expr.swizzle(&lanes);
            }
            let expr = expr.bits(ty.scalar);
            let target = writable.then(|| (place, (lane..lane + ty.width).collect()));
            Ok(Value::Numeric {
                expr,
                boolean: matches!(data, DataType::Bool(_)),
                target,
            })
        };
        let read = |place: Place, data: DataType, writable: bool| read_at(place, data, 0, writable);
        match binding {
            Binding::Value {
                data,
                place,
                writable,
            } => read(place, data, writable),
            Binding::Constant(value) => Ok(value),
            Binding::Texture(index, shadow) => Ok(Value::Sampler(index, shadow)),
            Binding::UniformArray {
                uniform,
                data: DataType::Matrix(width),
                matrix: true,
            } => {
                let parts = (0..width)
                    .map(|row| {
                        Expr::read(
                            Place::Uniform {
                                uniform,
                                row: Some(Box::new(Expr::int(i32::from(row)))),
                            },
                            Type::new(Scalar::Float, width),
                        )
                    })
                    .collect();
                Ok(Value::Matrix(parts))
            }
            Binding::UniformArray { uniform, data, .. } => {
                let row = Box::new(self.index(depth)?);
                read(
                    Place::Uniform {
                        uniform,
                        row: Some(row),
                    },
                    data,
                    false,
                )
            }
            Binding::StereoMatrix(name) => {
                let row = Box::new(self.index(depth)?);
                read(
                    Place::StereoMatrix { name, row },
                    DataType::Vector(VEC4),
                    false,
                )
            }
            Binding::StereoPosition => {
                let eye = self.index(depth)?;
                let place = if matches!(eye.kind, ExprKind::Read(Place::Eye)) {
                    Place::StereoPosition
                } else {
                    Place::StereoPositionAt(Box::new(eye))
                };
                read(place, DataType::Vector(Type::new(Scalar::Float, 3)), false)
            }
            Binding::Block {
                block,
                rows,
                fields,
            } => {
                if block == usize::MAX {
                    return Err(self.unknown("read of unity_StereoScaleOffset"));
                }
                let (row, data, lane) = self.block_index(depth, rows, &fields)?;
                read_at(
                    Place::Block {
                        block,
                        row: Box::new(row),
                    },
                    data,
                    lane,
                    false,
                )
            }
            Binding::FlatBlock { block } => {
                let row = Box::new(self.index(depth)?);
                read(Place::Block { block, row }, DataType::Vector(VEC4), false)
            }
            Binding::Words {
                buffer,
                fields,
                stride,
            } => {
                let (index, data, lane) = if fields.is_empty() {
                    (self.index(depth)?, DataType::Vector(UINT), 0)
                } else {
                    self.block_index(depth, stride, &fields)?
                };
                read_at(
                    Place::Word {
                        buffer,
                        index: Box::new(index),
                    },
                    data,
                    lane,
                    false,
                )
            }
            Binding::Indexable(register) => {
                let row = Box::new(self.index(depth)?);
                read(
                    Place::Indexable { register, row },
                    DataType::Vector(Type::new(Scalar::Int, 4)),
                    true,
                )
            }
            Binding::Immediates => {
                let row = Box::new(self.index(depth)?);
                read(
                    Place::Immediates(row),
                    DataType::Vector(Type::new(Scalar::Uint, 4)),
                    false,
                )
            }
        }
    }

    fn block_index(
        &mut self,
        depth: usize,
        stride: u32,
        fields: &BTreeMap<String, Field>,
    ) -> Result<(Expr, DataType, u8)> {
        let parent = self.index(depth)?;
        self.require(".")?;
        let name = self.identifier()?;
        let field = fields
            .get(name)
            .ok_or_else(|| self.unknown(format_args!("block field {name}")))?;
        let base = binary(Binary::Multiply, parent, Expr::int(stride as i32));
        let base = if field.offset == 0 {
            base
        } else {
            binary(Binary::Add, base, Expr::int(field.offset as i32))
        };
        let row = if field.count.is_some() {
            binary(Binary::Add, base, self.index(depth)?)
        } else {
            base
        };
        Ok((row, field.data, field.lane))
    }

    fn index(&mut self, depth: usize) -> Result<Expr> {
        self.require("[")?;
        self.index_body(depth)
    }

    fn index_body(&mut self, depth: usize) -> Result<Expr> {
        let index = self.pratt(0, depth + 1)?.expr(self.line())?;
        self.require("]")?;
        if !matches!(index.ty, INT | UINT) {
            return Err(self.bad("index requires scalar integer"));
        }
        Ok(index.bits(Scalar::Int))
    }

    fn index_value(&self, value: Value, index: Expr) -> Result<Value> {
        let at = constant_int(&index)
            .ok_or_else(|| self.unknown("dynamic vector or matrix component indexing"))?;
        if let Value::Matrix(columns) = value {
            let column = columns
                .into_iter()
                .nth(at as usize)
                .ok_or_else(|| self.bad("matrix column out of range"))?;
            return Ok(Value::numeric(column, false));
        }
        let component = "xyzw"
            .get(at as usize..)
            .and_then(|s| s.get(..1))
            .ok_or_else(|| self.bad("vector component out of range"))?;
        self.swizzle(value, component)
    }

    fn swizzle(&self, value: Value, field: &str) -> Result<Value> {
        let Value::Numeric {
            expr,
            boolean,
            target,
        } = value
        else {
            return Err(self.bad("swizzle requires a vector"));
        };
        let sets = [b"xyzw", b"rgba", b"stpq"];
        let components = sets
            .iter()
            .find_map(|set| {
                field
                    .bytes()
                    .map(|byte| set.iter().position(|&item| item == byte).map(|at| at as u8))
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|components| {
                (1..=4).contains(&components.len()) && components.iter().all(|c| *c < expr.ty.width)
            })
            .ok_or_else(|| self.bad(format_args!("swizzle {field} is outside {:?}", expr.ty)))?;
        let target = if let Some((place, source)) = target {
            let picked = components
                .iter()
                .filter_map(|c| source.get(usize::from(*c)).copied())
                .collect();
            Some((place, picked))
        } else {
            None
        };
        Ok(Value::Numeric {
            expr: expr.swizzle(&components),
            boolean,
            target,
        })
    }

    fn same(&self, left: Value, right: Value, splat: bool) -> Result<(Expr, Expr, DataType)> {
        let (a, b) = (left.ty(), right.ty());
        let (mut left, mut right) = (left.expr(self.line())?, right.expr(self.line())?);
        let (mut a, mut b) = (a, b);
        if splat && left.width() != right.width() {
            if left.width() == 1 {
                left = left.splat(right.width());
                a = resize(a, right.ty.width);
            } else if right.width() == 1 {
                right = right.splat(left.width());
                b = resize(b, left.ty.width);
            }
        }
        if implicit_conversion(a, b) {
            left = left.convert(right.ty.scalar);
            a = b;
        } else if implicit_conversion(b, a) {
            right = right.convert(left.ty.scalar);
            b = a;
        }
        if a != b {
            return Err(self.bad(format_args!("incompatible operand types {a:?} and {b:?}")));
        }
        Ok((left, right, a))
    }

    pub(super) fn binary(&self, operator: &str, left: Value, right: Value) -> Result<Value> {
        if matches!(left, Value::Matrix(_)) || matches!(right, Value::Matrix(_)) {
            return self.matrix_binary(operator, left, right);
        }
        let line = self.line();
        let value = if matches!(operator, "&&" | "||" | "^^") {
            let left = boolean_scalar(left, line)?;
            let right = boolean_scalar(right, line)?;
            let expr = match operator {
                "&&" => select(left, right, Expr::int(0)),
                "||" => select(left, Expr::int(-1), right),
                _ => binary(Binary::Xor, left, right),
            };
            Value::numeric(expr, true)
        } else if matches!(operator, "<<" | ">>") {
            let left = left.expr(line)?;
            let mut right = right.expr(line)?;
            if left.ty.scalar == Scalar::Float
                || right.ty.scalar == Scalar::Float
                || (right.width() != left.width() && right.width() != 1)
            {
                return Err(malformed(line, "invalid shift operand types"));
            }
            if right.width() == 1 {
                right = right.splat(left.width());
            }
            let op = if operator == "<<" {
                Binary::ShiftLeft
            } else {
                Binary::ShiftRight
            };
            let scalar = left.ty.scalar;
            Value::numeric(binary(op, left, right.bits(scalar)), false)
        } else {
            let cmp = matches!(operator, "==" | "!=" | "<" | "<=" | ">" | ">=");
            let (left, right, ty) = self.same(left, right, !cmp)?;
            if cmp {
                if matches!(ty, DataType::Bool(_)) && !matches!(operator, "==" | "!=") {
                    return Err(malformed(line, "relational comparison of booleans"));
                }
                if left.width() != 1 && !matches!(operator, "==" | "!=") {
                    return Err(malformed(line, "relational comparison requires scalars"));
                }
                let result = comparison(operator, left, right)
                    .ok_or_else(|| malformed(line, "invalid comparison"))?;
                Value::numeric(
                    reduce(
                        result,
                        if operator == "==" {
                            Binary::And
                        } else {
                            Binary::Or
                        },
                    ),
                    true,
                )
            } else {
                let op = match operator {
                    "+" => Binary::Add,
                    "-" => Binary::Subtract,
                    "*" => Binary::Multiply,
                    "/" => Binary::Divide,
                    "%" => Binary::Remainder,
                    "&" => Binary::And,
                    "|" => Binary::Or,
                    "^" => Binary::Xor,
                    _ => return Err(self.unknown(format_args!("operator {operator}"))),
                };
                if matches!(ty, DataType::Bool(_))
                    || (left.ty.scalar == Scalar::Float
                        && matches!(
                            op,
                            Binary::And | Binary::Or | Binary::Xor | Binary::Remainder
                        ))
                {
                    return Err(malformed(line, "invalid arithmetic operand types"));
                }
                Value::numeric(binary(op, left, right), false)
            }
        };
        self.checked(value)
    }

    fn matrix_binary(&self, op: &str, left: Value, right: Value) -> Result<Value> {
        if op != "*" {
            return Err(self.unknown("matrix operator"));
        }
        let value = match (left, right) {
            (Value::Matrix(left), Value::Matrix(right)) if left.len() == right.len() => {
                Value::Matrix(
                    right
                        .into_iter()
                        .map(|column| matrix_times(&left, &column))
                        .collect::<Result<_>>()?,
                )
            }
            (Value::Matrix(columns), right) => {
                Value::numeric(matrix_times(&columns, &right.expr(self.line())?)?, false)
            }
            (left, Value::Matrix(columns)) => {
                let left = left.expr(self.line())?;
                if left.ty != Type::new(Scalar::Float, columns.len() as u8) {
                    return Err(self.bad("incompatible vector and matrix"));
                }
                let parts = columns
                    .into_iter()
                    .map(|column| Expr::call(Function::Dot, vec![left.clone(), column]))
                    .collect();
                Value::numeric(Expr::vector(parts), false)
            }
            _ => return Err(self.bad("expected matrix operand")),
        };
        self.checked(value)
    }

    fn checked(&self, value: Value) -> Result<Value> {
        count_nodes(&value, &mut 2048)?;
        Ok(value)
    }
}

fn count_nodes(value: &Value, fuel: &mut usize) -> Result<()> {
    match value {
        Value::Numeric { expr, .. } => inspect(expr, 0, fuel),
        Value::Matrix(columns) => {
            for column in columns {
                inspect(column, 0, fuel)?;
            }
            Ok(())
        }
        Value::Sampler(..) => Ok(()),
    }
}

fn inspect(expr: &Expr, depth: usize, fuel: &mut usize) -> Result<()> {
    if depth > DEPTH || *fuel == 0 {
        return Err(limit("lowered expression size"));
    }
    *fuel -= 1;
    let mut visit = |value: &Expr| inspect(value, depth + 1, fuel);
    match &expr.kind {
        ExprKind::Literal(_) => {}
        ExprKind::Read(place) => match place {
            Place::Uniform { row: Some(row), .. }
            | Place::Immediates(row)
            | Place::StereoMatrix { row, .. }
            | Place::StereoPositionAt(row)
            | Place::Indexable { row, .. }
            | Place::Block { row, .. }
            | Place::Word { index: row, .. } => visit(row)?,
            _ => {}
        },
        ExprKind::Swizzle(value, _)
        | ExprKind::Bits(value)
        | ExprKind::Convert(value)
        | ExprKind::Unary(_, value)
        | ExprKind::TextureSize { level: value, .. } => visit(value)?,
        ExprKind::Vector(parts) | ExprKind::Call(_, parts) => {
            for part in parts {
                visit(part)?;
            }
        }
        ExprKind::Binary(_, a, b) | ExprKind::Compare(_, a, b) => {
            visit(a)?;
            visit(b)?;
        }
        ExprKind::Select(a, b, c) => {
            visit(a)?;
            visit(b)?;
            visit(c)?;
        }
        ExprKind::Sample(sample) => {
            visit(&sample.coordinates)?;
            match &sample.mode {
                SampleMode::Implicit => {}
                SampleMode::Level(a)
                | SampleMode::Bias(a)
                | SampleMode::Compare(a)
                | SampleMode::CompareLevelZero(a)
                | SampleMode::Fetch(a) => visit(a)?,
                SampleMode::Gradient(a, b) => {
                    visit(a)?;
                    visit(b)?;
                }
            }
        }
    }
    Ok(())
}

fn resize(data: DataType, width: u8) -> DataType {
    match data {
        DataType::Bool(_) => DataType::Bool(width),
        DataType::Vector(ty) => DataType::Vector(Type::new(ty.scalar, width)),
        _ => data,
    }
}

fn reduce(value: Expr, operator: Binary) -> Expr {
    (0..value.ty.width)
        .map(|component| value.clone().swizzle(&[component]))
        .reduce(|a, b| binary(operator, a, b))
        .unwrap_or_else(|| Expr::int(0))
}

fn matrix_times(columns: &[Expr], vector: &Expr) -> Result<Expr> {
    if vector.ty != Type::new(Scalar::Float, columns.len() as u8) {
        return Err(malformed(0, "incompatible matrix and vector"));
    }
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            binary(
                Binary::Multiply,
                column.clone(),
                vector.clone().swizzle(&[index as u8]).splat(columns.len()),
            )
        })
        .reduce(|a, b| binary(Binary::Add, a, b))
        .ok_or_else(|| malformed(0, "empty matrix"))
}
