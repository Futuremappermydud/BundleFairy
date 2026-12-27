use super::super::declarations::data_type;
use super::*;

/// Replaces some bits of one unsigned number by the lowest bits of another.
fn insert_bits(base: Expr, insert: Expr, offset: Expr, bits: Expr) -> Expr {
    let not = |expr| Expr::new(Scalar::Uint, 1, ExprKind::Unary(Unary::Not, Box::new(expr)));
    let all = Expr::int(-1).bits(Scalar::Uint);
    let low = not(binary(Binary::ShiftLeft, all, bits));
    let mask = binary(Binary::ShiftLeft, low, offset.clone());
    let kept = binary(Binary::And, base, not(mask.clone()));
    let moved = binary(Binary::ShiftLeft, insert, offset);
    let added = binary(Binary::And, moved, mask);
    binary(Binary::Or, kept, added).bits(Scalar::Int)
}

impl Parser<'_, '_> {
    pub(super) fn call(&self, name: &str, args: Vec<Value>) -> Result<Value> {
        let value = if let Some(data) = data_type(name) {
            self.construct(data, args)?
        } else {
            match name {
                "texture" | "textureOffset" | "textureLod" | "textureLodOffset" | "textureGrad"
                | "textureGradOffset" | "texelFetch" | "texelFetchOffset" | "textureSize" => {
                    self.sample(name, args)?
                }
                "floatBitsToInt" | "floatBitsToUint" | "intBitsToFloat" | "uintBitsToFloat" => {
                    let [value] = self.args(args)?;
                    let (source, target) = match name {
                        "floatBitsToInt" => (Scalar::Float, Scalar::Int),
                        "floatBitsToUint" => (Scalar::Float, Scalar::Uint),
                        "intBitsToFloat" => (Scalar::Int, Scalar::Float),
                        _ => (Scalar::Uint, Scalar::Float),
                    };
                    if !matches!(value.ty(), DataType::Vector(ty) if ty.scalar == source) {
                        return Err(self.bad("invalid bitcast operand"));
                    }
                    Value::numeric(value.expr(self.line())?.bits(target), false)
                }
                "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal"
                | "notEqual" => {
                    let [a, b] = self.args(args)?;
                    let (a, b, data) = self.same(a, b, false)?;
                    let op = match name {
                        "lessThan" => "<",
                        "lessThanEqual" => "<=",
                        "greaterThan" => ">",
                        "greaterThanEqual" => ">=",
                        "equal" => "==",
                        _ => "!=",
                    };
                    if a.width() == 1
                        || (matches!(data, DataType::Bool(_)) && !matches!(op, "==" | "!="))
                    {
                        return Err(self.bad("invalid vector comparison"));
                    }
                    Value::numeric(
                        comparison(op, a, b).ok_or_else(|| self.bad("invalid comparison"))?,
                        true,
                    )
                }
                "any" | "all" | "not" => {
                    let [value] = self.args(args)?;
                    if !matches!(value.ty(), DataType::Bool(2..=4)) {
                        return Err(self.bad("expected boolean vector"));
                    }
                    let value = value.expr(self.line())?;
                    let expr = if name == "not" {
                        logical_not(value)
                    } else {
                        reduce(
                            value,
                            if name == "any" {
                                Binary::Or
                            } else {
                                Binary::And
                            },
                        )
                    };
                    Value::numeric(expr, true)
                }
                "bitfieldExtract" => {
                    let [base, offset, count] = self.args(args)?;
                    let base = base.expr(self.line())?;
                    let offset = constant_int(&offset.expr(self.line())?)
                        .ok_or_else(|| self.unknown("dynamic bitfield offset"))?;
                    let count = constant_int(&count.expr(self.line())?)
                        .ok_or_else(|| self.unknown("dynamic bitfield width"))?;
                    if base.ty.scalar == Scalar::Float || offset > 32 || count > 32 - offset {
                        return Err(self.bad("invalid bitfield extraction"));
                    }
                    let ty = base.ty;
                    let shift = |by| literal(ty, vec![by; usize::from(ty.width)]);
                    let value = if count == 0 {
                        shift(0)
                    } else {
                        let low = 32 - count;
                        let high = low - offset;
                        binary(
                            Binary::ShiftRight,
                            binary(Binary::ShiftLeft, base, shift(high)),
                            shift(low),
                        )
                    };
                    Value::numeric(value, false)
                }
                "bitfieldInsert" => {
                    let [base, insert, offset, count] = self.args(args)?;
                    let (base, insert, data) = self.same(base, insert, false)?;
                    let offset = constant_int(&offset.expr(self.line())?)
                        .ok_or_else(|| self.unknown("dynamic bitfield offset"))?;
                    let count = constant_int(&count.expr(self.line())?)
                        .ok_or_else(|| self.unknown("dynamic bitfield width"))?;
                    if !matches!(data, DataType::Vector(ty) if ty.scalar != Scalar::Float)
                        || offset > 32
                        || count > 32 - offset
                    {
                        return Err(self.bad("invalid bitfield insertion"));
                    }
                    let value = if count == 0 {
                        base
                    } else {
                        let ty = base.ty;
                        let bits = |word| literal(ty, vec![word; usize::from(ty.width)]);
                        let mask = (u32::MAX >> (32 - count)) << offset;
                        let low = binary(Binary::And, base, bits(!mask));
                        let high = binary(
                            Binary::And,
                            binary(Binary::ShiftLeft, insert, bits(offset)),
                            bits(mask),
                        );
                        binary(Binary::Or, low, high)
                    };
                    Value::numeric(value, false)
                }
                "clamp" => {
                    let [value, min, max] = self.args(args)?;
                    let (value, min, _) = self.same(value, min, true)?;
                    let low = Value::numeric(Expr::call(Function::Max, vec![value, min]), false);
                    let (low, max, _) = self.same(low, max, true)?;
                    Value::numeric(Expr::call(Function::Min, vec![low, max]), false)
                }
                "mix" => self.mix(args)?,
                "reflect" => {
                    let [i, n] = self.args(args)?;
                    let (i, n, data) = self.same(i, n, false)?;
                    if !matches!(data, DataType::Vector(ty) if ty.scalar == Scalar::Float) {
                        return Err(self.bad("reflect requires float operands"));
                    }
                    let width = i.width();
                    let twice = binary(
                        Binary::Multiply,
                        Expr::float(2.0),
                        dot(n.clone(), i.clone()),
                    );
                    Value::numeric(
                        binary(
                            Binary::Subtract,
                            i,
                            binary(Binary::Multiply, twice.splat(width), n),
                        ),
                        false,
                    )
                }
                "normalize" | "length" | "distance" => {
                    let v = if name == "distance" {
                        let [a, b] = self.args(args)?;
                        let (a, b, _) = self.same(a, b, false)?;
                        binary(Binary::Subtract, a, b)
                    } else {
                        let [v] = self.args(args)?;
                        v.expr(self.line())?
                    };
                    if v.ty.scalar != Scalar::Float {
                        return Err(self.bad("expected a float vector"));
                    }
                    let d = dot(v.clone(), v.clone());
                    let expr = if name == "normalize" {
                        let inv = Expr::call(Function::InverseSqrt, vec![d]).splat(v.width());
                        binary(Binary::Multiply, v, inv)
                    } else {
                        Expr::call(Function::Sqrt, vec![d])
                    };
                    Value::numeric(expr, false)
                }
                "cross" => {
                    let [a, b] = self.args(args)?;
                    let (a, b, data) = self.same(a, b, false)?;
                    if data != DataType::Vector(Type::new(Scalar::Float, 3)) {
                        return Err(self.bad("cross requires vec3 operands"));
                    }
                    let first = binary(
                        Binary::Multiply,
                        a.clone().swizzle(&[1, 2, 0]),
                        b.clone().swizzle(&[2, 0, 1]),
                    );
                    let second = binary(
                        Binary::Multiply,
                        a.swizzle(&[2, 0, 1]),
                        b.swizzle(&[1, 2, 0]),
                    );
                    Value::numeric(binary(Binary::Subtract, first, second), false)
                }
                "mod" | "pow" => {
                    let [a, b] = self.args(args)?;
                    let (a, b, data) = self.same(a, b, name == "mod")?;
                    if !matches!(data, DataType::Vector(ty) if ty.scalar == Scalar::Float) {
                        return Err(self.bad("expected float operands"));
                    }
                    let expr = if name == "mod" {
                        let quotient = binary(Binary::Divide, a.clone(), b.clone());
                        binary(
                            Binary::Subtract,
                            a,
                            binary(
                                Binary::Multiply,
                                b,
                                Expr::call(Function::Floor, vec![quotient]),
                            ),
                        )
                    } else {
                        let logarithm = Expr::call(Function::Log2, vec![a]);
                        Expr::call(Function::Exp2, vec![binary(Binary::Multiply, b, logarithm)])
                    };
                    Value::numeric(expr, false)
                }
                "int_bitfieldInsert" if self.helpers.contains(name) => {
                    let line = self.line();
                    let mut numbers = Vec::new();
                    for value in self.args::<4>(args)? {
                        if value.ty() != DataType::Vector(INT) {
                            return Err(self.bad("int_bitfieldInsert requires integers"));
                        }
                        numbers.push(value.expr(line)?.bits(Scalar::Uint));
                    }
                    let [base, insert, offset, bits] = numbers
                        .try_into()
                        .map_err(|_| self.bad("expected 4 arguments"))?;
                    Value::numeric(insert_bits(base, insert, offset, bits), false)
                }
                "bf_toDirect3d" if self.helpers.contains(name) => {
                    let [row] = self.args(args)?;
                    let row = row.expr(self.line())?;
                    if row.ty != VEC4 {
                        return Err(self.bad("bf_toDirect3d requires vec4"));
                    }
                    Value::numeric(Expr::call(Function::ToDirect3d, vec![row]), false)
                }
                _ => self.math(name, args)?,
            }
        };
        self.checked(value)
    }

    fn args<const N: usize>(&self, args: Vec<Value>) -> Result<[Value; N]> {
        args.try_into()
            .map_err(|_| self.bad(format_args!("expected {N} arguments")))
    }

    fn construct(&self, data: DataType, args: Vec<Value>) -> Result<Value> {
        if let DataType::Matrix(width) = data {
            return self.matrix_constructor(width, args);
        }
        let ty = data
            .ir()
            .ok_or_else(|| self.unknown("sampler constructor"))?;
        let width = usize::from(ty.width);
        let mut parts = Vec::new();
        let mut used = 0;
        let boolean = matches!(data, DataType::Bool(_));
        let argc = args.len();
        for arg in args {
            if used >= width {
                return Err(self.bad("too many constructor parameters"));
            }
            let arg_bool = matches!(arg.ty(), DataType::Bool(_));
            let mut expr = arg.expr(self.line())?;
            if boolean && !arg_bool {
                expr = truth(expr);
            } else if !boolean && arg_bool {
                expr = binary(
                    Binary::And,
                    expr.clone(),
                    literal(expr.ty, vec![1; expr.width()]),
                );
            }
            if expr.ty.scalar != ty.scalar {
                expr = expr.convert(ty.scalar);
            }
            if argc == 1 && expr.width() == 1 {
                return Ok(Value::numeric(expr.splat(width), boolean));
            }
            if expr.width() > width - used {
                let components: Vec<_> = (0..(width - used) as u8).collect();
                expr = expr.swizzle(&components);
            }
            used += expr.width();
            parts.push(expr);
        }
        if used != width {
            return Err(self.bad("too few constructor components"));
        }
        Ok(Value::numeric(Expr::vector(parts), boolean))
    }

    fn matrix_constructor(&self, width: u8, args: Vec<Value>) -> Result<Value> {
        let columns = if let [
            Value::Numeric {
                expr,
                boolean: false,
                ..
            },
        ] = args.as_slice()
            && expr.width() == 1
        {
            let expr = if expr.ty.scalar != Scalar::Float {
                expr.clone().convert(Scalar::Float)
            } else {
                expr.clone()
            };
            (0..width)
                .map(|column| {
                    Expr::vector(
                        (0..width)
                            .map(|row| {
                                if row == column {
                                    expr.clone()
                                } else {
                                    Expr::float(0.0)
                                }
                            })
                            .collect(),
                    )
                })
                .collect()
        } else {
            let count = usize::from(width);
            let mut scalars = Vec::new();
            for value in args {
                let expr = value.expr(self.line())?;
                let expr = if expr.ty.scalar != Scalar::Float {
                    expr.convert(Scalar::Float)
                } else {
                    expr
                };
                scalars.extend((0..expr.ty.width).map(|i| expr.clone().swizzle(&[i])));
            }
            if scalars.len() != count * count {
                return Err(self.bad("wrong matrix constructor size"));
            }
            scalars
                .chunks_exact(count)
                .map(|scalars| Expr::vector(scalars.to_vec()))
                .collect()
        };
        Ok(Value::Matrix(columns))
    }

    fn mix(&self, args: Vec<Value>) -> Result<Value> {
        let [a, b, weight] = self.args(args)?;
        let (a, b, data) = self.same(a, b, false)?;
        let weight_type = weight.ty();
        let weight = weight.expr(self.line())?;
        let width = a.width();
        if matches!(weight_type, DataType::Bool(_)) {
            if weight.width() != width {
                return Err(self.bad("mix mask width"));
            }
            let components = (0..a.ty.width)
                .map(|i| {
                    select(
                        weight.clone().swizzle(&[i]),
                        b.clone().swizzle(&[i]),
                        a.clone().swizzle(&[i]),
                    )
                })
                .collect();
            return Ok(Value::numeric(
                Expr::vector(components),
                matches!(data, DataType::Bool(_)),
            ));
        }
        if a.ty.scalar != Scalar::Float
            || weight.ty.scalar != Scalar::Float
            || (weight.width() != 1 && weight.width() != width)
        {
            return Err(self.bad("incompatible mix operands"));
        }
        let weight = if weight.width() == 1 {
            weight.splat(width)
        } else {
            weight
        };
        let inverse = binary(
            Binary::Subtract,
            Expr::float(1.0).splat(width),
            weight.clone(),
        );
        Ok(Value::numeric(
            binary(
                Binary::Add,
                binary(Binary::Multiply, a, inverse),
                binary(Binary::Multiply, b, weight),
            ),
            false,
        ))
    }

    fn math(&self, name: &str, args: Vec<Value>) -> Result<Value> {
        let function = match name {
            "abs" => Function::Abs,
            "ceil" => Function::Ceil,
            "cos" => Function::Cos,
            "dFdx" => Function::DerivativeX,
            "dFdy" => Function::DerivativeY,
            "dot" => Function::Dot,
            "exp2" | "exp" => Function::Exp2,
            "floor" => Function::Floor,
            "fract" => Function::Fract,
            "inversesqrt" => Function::InverseSqrt,
            "log2" | "log" => Function::Log2,
            "max" => Function::Max,
            "min" => Function::Min,
            "roundEven" => Function::RoundEven,
            "sin" => Function::Sin,
            "sqrt" => Function::Sqrt,
            "trunc" => Function::Truncate,
            _ => return Err(self.unknown(format_args!("function {name}"))),
        };
        let expr = match function {
            Function::Dot | Function::Max | Function::Min => {
                let [a, b] = self.args(args)?;
                let (a, b, data) = self.same(a, b, function != Function::Dot)?;
                if !matches!(data, DataType::Vector(ty) if function != Function::Dot || ty.scalar == Scalar::Float)
                {
                    return Err(self.bad("invalid binary function operands"));
                }
                if function == Function::Dot {
                    dot(a, b)
                } else {
                    Expr::call(function, vec![a, b])
                }
            }
            _ => {
                let [a] = self.args(args)?;
                if !matches!(a.ty(), DataType::Vector(ty) if ty.scalar == Scalar::Float || (function == Function::Abs && ty.scalar == Scalar::Int))
                {
                    return Err(self.bad("invalid unary function operand"));
                }
                if matches!(function, Function::DerivativeX | Function::DerivativeY)
                    && self.module.stage != Stage::Pixel
                {
                    return Err(self.unknown("vertex derivative"));
                }
                let mut a = a.expr(self.line())?;
                if name == "exp" {
                    let width = a.width();
                    a = binary(
                        Binary::Multiply,
                        a,
                        Expr::float(std::f32::consts::LOG2_E).splat(width),
                    );
                }
                let call = Expr::call(function, vec![a]);
                if name == "log" {
                    let width = call.width();
                    binary(
                        Binary::Multiply,
                        call,
                        Expr::float(std::f32::consts::LN_2).splat(width),
                    )
                } else {
                    call
                }
            }
        };
        Ok(Value::numeric(expr, false))
    }

    fn sample(&self, name: &str, args: Vec<Value>) -> Result<Value> {
        let mut args = args.into_iter();
        let Some(Value::Sampler(texture, shadow)) = args.next() else {
            return Err(self.bad("texture function requires a named sampler"));
        };
        let shape = self
            .module
            .textures
            .get(texture)
            .ok_or_else(|| self.bad("missing sampler"))?
            .shape;
        let mut args = args.map(|arg| arg.expr(self.line()));
        let mut next = || {
            args.next()
                .ok_or_else(|| self.bad("missing texture argument"))?
        };
        let mut at = next()?;
        let size_width = match shape {
            TextureShape::D2 | TextureShape::Cube => 2,
            _ => 3,
        };
        if name == "textureSize" {
            if at.ty != INT || args.next().is_some() {
                return Err(self.bad("textureSize requires an integer level"));
            }
            return Ok(Value::numeric(
                Expr::new(
                    Scalar::Int,
                    size_width,
                    ExprKind::TextureSize {
                        texture,
                        level: Box::new(at),
                    },
                ),
                false,
            ));
        }
        let fetch = name.starts_with("texelFetch");
        let lod = name.starts_with("textureLod");
        let grad = name.starts_with("textureGrad");
        let width = match shape {
            TextureShape::D2 => 2,
            TextureShape::D2Array | TextureShape::D3 | TextureShape::Cube => 3,
            TextureShape::CubeArray => 4,
        };
        let scalar = if fetch { Scalar::Int } else { Scalar::Float };
        if at.ty != Type::new(scalar, width + u8::from(shadow))
            || (fetch && (shadow || matches!(shape, TextureShape::Cube | TextureShape::CubeArray)))
        {
            return Err(self.bad("invalid texture coordinate type"));
        }
        let level = if fetch || lod { Some(next()?) } else { None };
        let gradient = if grad { Some((next()?, next()?)) } else { None };
        let offset = if name.ends_with("Offset") {
            let vector = next()?;
            let width = if shape == TextureShape::D3 { 3 } else { 2 };
            if vector.ty != Type::new(Scalar::Int, width) {
                return Err(self.bad("texture offset type"));
            }
            let mut offset = [0; 3];
            for (index, item) in offset.iter_mut().take(usize::from(width)).enumerate() {
                *item = constant_int(&vector.clone().swizzle(&[index as u8]))
                    .and_then(|x| i8::try_from(x as i32).ok())
                    .ok_or_else(|| self.unknown("nonconstant or unrepresentable texture offset"))?;
            }
            Some(offset)
        } else {
            None
        };
        let bias = args.next().transpose()?;
        if args.next().is_some()
            || (bias.is_some()
                && (fetch || lod || grad || shadow || self.module.stage != Stage::Pixel))
        {
            return Err(self.bad("invalid texture argument count"));
        }
        let mode = if shadow {
            let reference = at.clone().swizzle(&[width]);
            let components: Vec<_> = (0..width).collect();
            at = at.swizzle(&components);
            if let Some(level) = &level {
                if !float_zero(level) {
                    return Err(self.unknown("shadow LOD other than zero"));
                }
                SampleMode::CompareLevelZero(reference)
            } else if let Some((x, y)) = &gradient {
                if shape != TextureShape::D2Array || !float_zero(x) || !float_zero(y) {
                    return Err(self.unknown("shadow gradients other than level zero"));
                }
                SampleMode::CompareLevelZero(reference)
            } else {
                SampleMode::Compare(reference)
            }
        } else if let Some(level) = level {
            if fetch && level.ty == INT {
                SampleMode::Fetch(level)
            } else if lod && level.ty == FLOAT {
                SampleMode::Level(level)
            } else {
                return Err(self.bad("invalid texture level type"));
            }
        } else if let Some((x, y)) = gradient {
            let expected = Type::new(
                Scalar::Float,
                if shape == TextureShape::D2Array {
                    2
                } else {
                    width.min(3)
                },
            );
            if x.ty != expected || y.ty != expected {
                return Err(self.bad("invalid texture gradient type"));
            }
            SampleMode::Gradient(x, y)
        } else if let Some(bias) = bias {
            if bias.ty != FLOAT {
                return Err(self.bad("texture bias must be float"));
            }
            SampleMode::Bias(bias)
        } else {
            SampleMode::Implicit
        };
        let width = if shadow { 1 } else { 4 };
        let sample = Sample {
            texture,
            coordinates: at,
            mode,
            offset,
        };
        Ok(Value::numeric(
            Expr::new(Scalar::Float, width, ExprKind::Sample(Box::new(sample))),
            false,
        ))
    }
}

fn float_zero(expr: &Expr) -> bool {
    expr.ty.scalar == Scalar::Float
        && fold(expr).is_some_and(|bits| bits.iter().all(|value| f32::from_bits(*value) == 0.0))
}

fn dot(a: Expr, b: Expr) -> Expr {
    if a.width() == 1 {
        binary(Binary::Multiply, a, b)
    } else {
        Expr::call(Function::Dot, vec![a, b])
    }
}
