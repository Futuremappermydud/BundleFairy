//! Unity HLSL for a single, already selected vertex/pixel variant.
use crate::{ir::*, sm5::Stage};
use bundle_fairy_core::{Error, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

fn unsupported(reason: &str) -> Error {
    Error::Unsupported(format!("Unity HLSL: {reason}"))
}

fn identifier(name: &str) -> Result<&str> {
    if name.is_empty()
        || name.len() > 256
        || name.starts_with(|c: char| c.is_ascii_digit())
        || !name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
        || name.eq_ignore_ascii_case("ENDHLSL")
    {
        return Err(unsupported("invalid identifier"));
    }
    Ok(name)
}

fn ty(t: Type) -> String {
    let base = match t.scalar {
        Scalar::Float => "float",
        Scalar::Uint => "uint",
        Scalar::Int => "int",
    };
    if t.width == 1 {
        base.into()
    } else {
        format!("{base}{}", t.width)
    }
}

fn mask(parts: &[u8]) -> String {
    let mut s = String::from(".");
    s.extend(parts.iter().map(|p| match p {
        0 => 'x',
        1 => 'y',
        2 => 'z',
        _ => 'w',
    }));
    s
}

/// Emit the bf_vert and bf_frag functions. Both stages share resource declarations.
pub fn write(vertex: &Module, fragment: &Module, limit: u64) -> Result<String> {
    if vertex.stage != Stage::Vertex || fragment.stage != Stage::Pixel {
        return Err(unsupported("expected vertex and pixel stages"));
    }
    let mut out = Output {
        source: String::new(),
        limit,
    };
    let mut resources = BTreeMap::new();
    for module in [vertex, fragment] {
        if !module.blocks.is_empty() || !module.buffers.is_empty() {
            return Err(unsupported("structured or instanced buffers"));
        }
        let mut declare = |name: &str, decl: String| -> Result<()> {
            if let Some(old) = resources.insert(name.to_owned(), decl.clone()) {
                if old != decl {
                    return Err(unsupported("resource type mismatch"));
                }
            } else {
                writeln!(out, "{decl}")?;
            }
            Ok(())
        };
        for uniform in &module.uniforms {
            let name = identifier(&uniform.name)?;
            let kind = if uniform.is_matrix {
                "float4x4".into()
            } else {
                ty(Type::new(uniform.scalar, uniform.columns))
            };
            let size = if uniform.array_size == 0 {
                String::new()
            } else {
                format!("[{}]", uniform.array_size)
            };
            declare(name, format!("{kind} {name}{size};"))?;
        }
        for texture in &module.textures {
            let name = identifier(&texture.name)?;
            let dim = match texture.shape {
                TextureShape::D2 => "2D",
                TextureShape::D3 => "3D",
                TextureShape::D2Array => "2DArray",
                TextureShape::Cube => "Cube",
                TextureShape::CubeArray => "CubeArray",
            };
            if texture.shadow {
                return Err(unsupported("comparison sampler"));
            }
            declare(
                name,
                format!("Texture{dim} {name};\nSamplerState sampler{name};"),
            )?;
        }
    }
    for input in &fragment.inputs {
        let compatible = vertex.outputs.iter().any(|v| {
            v.name == input.name
                && v.index == input.index
                && v.ty.scalar == input.ty.scalar
                && v.ty.width >= input.ty.width
        });
        if !compatible {
            return Err(unsupported("unmatched fragment input"));
        }
    }
    let mut declared = BTreeSet::new();
    for module in [vertex, fragment] {
        Code {
            declared: &mut declared,
            dimensions: BTreeSet::new(),
            module,
            temps: BTreeSet::new(),
            system: BTreeSet::new(),
        }
        .stage(&mut out)?;
    }
    Ok(out.source)
}

struct Output {
    source: String,
    limit: u64,
}
impl fmt::Write for Output {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.source.len().saturating_add(s.len()) as u64 > self.limit {
            return Err(fmt::Error);
        }
        self.source.push_str(s);
        Ok(())
    }
}
impl Output {
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        fmt::write(self, args).map_err(|_| Error::LimitExceeded("HLSL output".into()))
    }
}

struct Code<'a> {
    module: &'a Module,
    declared: &'a mut BTreeSet<String>,
    dimensions: BTreeSet<String>,
    temps: BTreeSet<(u32, bool)>,
    system: BTreeSet<&'static str>,
}

impl Code<'_> {
    fn stage(&mut self, out: &mut Output) -> Result<()> {
        let m = self.module;
        let vertex = m.stage == Stage::Vertex;
        let mut body = Output {
            source: String::new(),
            limit: out.limit.saturating_sub(out.source.len() as u64),
        };
        let mut depth = 1usize;
        for statement in &m.body {
            if matches!(
                statement,
                Statement::EndIf | Statement::Else | Statement::EndSwitch | Statement::EndLoop
            ) {
                depth = depth.saturating_sub(1);
            }
            let line = match statement {
                Statement::Let(id, e) => format!("{} s{id} = {};", ty(e.ty), self.expr(e)?),
                Statement::Assign {
                    place,
                    components,
                    value,
                } => {
                    let width = match place {
                        Place::Output(i) => m.outputs.get(*i).map_or(4, |v| v.ty.width),
                        Place::FragDepth => 1,
                        _ => 4,
                    };
                    let suffix = if components.len() == usize::from(width) {
                        String::new()
                    } else {
                        mask(components)
                    };
                    format!("{}{suffix} = {};", self.place(place)?, self.expr(value)?)
                }
                Statement::If(e) => format!("if ({} != 0) {{", self.expr(e)?),
                Statement::Else => "} else {".into(),
                Statement::Loop => "[loop] while (true) {".into(),
                Statement::Switch(e) => format!("switch ({}) {{", self.expr(e)?),
                Statement::Case(n) => format!("case {n}:"),
                Statement::Default => "default:".into(),
                Statement::EndSwitch => "break; }".into(),
                Statement::EndIf | Statement::EndLoop => "}".into(),
                Statement::Break => "break;".into(),
                Statement::Continue => "continue;".into(),
                Statement::Discard => "discard;".into(),
                Statement::Return => "return;".into(),
                _ => return Err(unsupported("geometry instruction")),
            };
            writeln!(body, "{:width$}{line}", "", width = 4 * depth.min(32))?;
            if matches!(
                statement,
                Statement::If(_) | Statement::Else | Statement::Switch(_) | Statement::Loop
            ) {
                depth += 1;
            }
        }
        if vertex && !self.system.contains("out float4 bf_pos : SV_Position") {
            return Err(unsupported("vertex stage has no position output"));
        }
        for name in &self.dimensions {
            if !self.declared.insert(name.clone()) {
                continue;
            }
            let texture = m
                .textures
                .iter()
                .find(|t| t.name == *name)
                .ok_or_else(|| unsupported("missing texture for size query"))?;
            let (width, extra) = match texture.shape {
                TextureShape::D2 | TextureShape::Cube => (2, ""),
                _ => (3, ", size.z"),
            };
            writeln!(
                out,
                "int{width} bf_size_{name}(uint mip) {{\n    uint{width} size;\n    uint levels;\n    {name}.GetDimensions(mip, size.x, size.y{extra}, levels);\n    return (int{width})size;\n}}"
            )?;
        }
        let name = if vertex { "bf_vert" } else { "bf_frag" };
        writeln!(out, "\nvoid {name}(")?;
        let mut sep = "";
        for (direction, list) in [("in", &m.inputs), ("out", &m.outputs)] {
            for (i, v) in list.iter().enumerate() {
                let semantic = if !vertex && direction == "out" {
                    "SV_Target"
                } else {
                    identifier(&v.name)?
                };
                let field = self.field(direction == "in", i)?;
                let interp = if v.flat || v.ty.scalar != Scalar::Float {
                    "nointerpolation "
                } else if v.centroid {
                    "centroid "
                } else {
                    ""
                };
                write!(
                    out,
                    "{sep}    {direction} {interp}{} {field} : {semantic}{}",
                    ty(v.ty),
                    v.index
                )?;
                sep = ",\n";
            }
        }
        for arg in &self.system {
            write!(out, "{sep}    {arg}")?;
            sep = ",\n";
        }
        writeln!(out, "\n) {{")?;
        for (register, int) in &self.temps {
            let (kind, prefix) = if *int { ("int4", "i") } else { ("float4", "r") };
            writeln!(out, "    {kind} {prefix}{register} = 0;")?;
        }
        for (register, size) in &m.indexable {
            writeln!(out, "    int4 x{register}[{size}];")?;
        }
        if !m.immediates.is_empty() {
            writeln!(out, "    static const uint4 icb[] = {{")?;
            for [a, b, c, d] in &m.immediates {
                writeln!(out, "        uint4({a}u,{b}u,{c}u,{d}u),")?;
            }
            writeln!(out, "    }};")?;
        }
        writeln!(out, "{}}}", body.source)
    }

    fn system(&mut self, parameter: &'static str, expr: &str) -> String {
        self.system.insert(parameter);
        expr.into()
    }

    fn field(&self, input: bool, index: usize) -> Result<String> {
        let m = self.module;
        let item = if input { &m.inputs } else { &m.outputs }
            .get(index)
            .ok_or_else(|| unsupported("missing stage interface"))?;
        if !input && m.stage == Stage::Pixel {
            return Ok(format!("bf_target{}", item.index));
        }
        let prefix = if input && m.stage == Stage::Vertex {
            "attr"
        } else {
            "varying"
        };
        Ok(format!(
            "{prefix}_{}{}",
            identifier(&item.name)?,
            item.index
        ))
    }

    fn place(&mut self, p: &Place) -> Result<String> {
        Ok(match p {
            Place::Temp { register, int } => {
                self.temps.insert((*register, *int));
                format!("{}{register}", if *int { "i" } else { "r" })
            }
            Place::Input(i) => self.field(true, *i)?,
            Place::Output(i) => self.field(false, *i)?,
            Place::Scratch(i) => format!("s{i}"),
            Place::Indexable { register, row } => format!("x{register}[{}]", self.expr(row)?),
            Place::Immediates(row) => format!("icb[{}]", self.expr(row)?),
            Place::Position => self.system("out float4 bf_pos : SV_Position", "bf_pos"),
            Place::FragCoord => self.system("in float4 bf_pos : SV_Position", "bf_pos"),
            Place::FragDepth => self.system("out float bf_depth : SV_Depth", "bf_depth"),
            Place::VertexId => self.system("in uint bf_vertex : SV_VertexID", "int(bf_vertex)"),
            Place::InstanceId => {
                self.system("in uint bf_instance : SV_InstanceID", "int(bf_instance)")
            }
            Place::FrontFacing => {
                self.system("in bool bf_face : SV_IsFrontFace", "(bf_face ? -1 : 0)")
            }
            Place::Uniform { uniform, row } => {
                let u = self
                    .module
                    .uniforms
                    .get(*uniform)
                    .ok_or_else(|| unsupported("missing uniform"))?;
                let name = &u.name;
                match row {
                    None => name.clone(),
                    Some(row) => {
                        let i = self.expr(row)?;
                        // Unity's bytecode addresses consecutive columns.
                        if !u.is_matrix {
                            format!("{name}[{i}]")
                        } else if u.array_size == 0 {
                            format!("transpose({name})[{i}]")
                        } else {
                            format!("transpose({name}[({i}) / 4])[({i}) % 4]")
                        }
                    }
                }
            }
            _ => return Err(unsupported("stereo or special register")),
        })
    }

    fn expr(&mut self, e: &Expr) -> Result<String> {
        use ExprKind::*;
        let kind = ty(e.ty);
        Ok(match &e.kind {
            Literal(bits) => {
                let values = bits
                    .iter()
                    .map(|&n| match e.ty.scalar {
                        Scalar::Float if f32::from_bits(n).is_normal() || n == 0 => {
                            format!("{:?}", f32::from_bits(n))
                        }
                        Scalar::Float => format!("asfloat({n}u)"),
                        Scalar::Int if n == i32::MIN as u32 => format!("int({n}u)"),
                        Scalar::Int => (n as i32).to_string(),
                        Scalar::Uint => format!("{n}u"),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if bits.len() == 1 {
                    if values.starts_with('-') {
                        format!("({values})")
                    } else {
                        values
                    }
                } else {
                    format!("{kind}({values})")
                }
            }
            Read(p) => self.place(p)?,
            Swizzle(v, c) => {
                let value = self.expr(v)?;
                if matches!(v.kind, Read(_) | Sample(_) | Call(_, _) | Swizzle(_, _)) {
                    format!("{value}{}", mask(c))
                } else {
                    format!("({value}){}", mask(c))
                }
            }
            Vector(v) => format!("{kind}({})", self.args(v)?),
            Bits(v) => {
                let op = match e.ty.scalar {
                    Scalar::Float => "asfloat",
                    Scalar::Int => "asint",
                    Scalar::Uint => "asuint",
                };
                format!("{op}({})", self.expr(v)?)
            }
            Convert(v) => format!("(({kind})({}))", self.expr(v)?),
            Unary(op, v) => format!(
                "({}{})",
                if *op == crate::ir::Unary::Negate {
                    "-"
                } else {
                    "~"
                },
                self.expr(v)?
            ),
            Binary(op, a, b) => {
                use crate::ir::Binary::*;
                let op = match op {
                    Add => "+",
                    Subtract => "-",
                    Multiply => "*",
                    Divide => "/",
                    Remainder => "%",
                    And => "&",
                    Or => "|",
                    Xor => "^",
                    ShiftLeft => "<<",
                    ShiftRight => ">>",
                };
                format!("({} {op} {})", self.expr(a)?, self.expr(b)?)
            }
            Call(f, args) => {
                use Function::*;
                let name = match f {
                    Abs => "abs",
                    Ceil => "ceil",
                    Cos => "cos",
                    DerivativeX => "ddx",
                    DerivativeY => "ddy",
                    Dot => "dot",
                    Exp2 => "exp2",
                    Floor => "floor",
                    Fract => "frac",
                    InverseSqrt => "rsqrt",
                    Log2 => "log2",
                    Max => "max",
                    Min => "min",
                    RoundEven => "round",
                    Sin => "sin",
                    Sqrt => "sqrt",
                    Truncate => "trunc",
                    ToDirect3d => return Err(unsupported("projection conversion")),
                };
                format!("{name}({})", self.args(args)?)
            }
            Compare(op, a, b) => {
                let op = match op {
                    Comparison::Equal => "==",
                    Comparison::NotEqual => "!=",
                    Comparison::Less => "<",
                    Comparison::GreaterEqual => ">=",
                };
                format!("({} {op} {} ? -1 : 0)", self.expr(a)?, self.expr(b)?)
            }
            Select(t, a, b) => format!(
                "({} != 0 ? {} : {})",
                self.expr(t)?,
                self.expr(a)?,
                self.expr(b)?
            ),
            Sample(s) => {
                let texture = self
                    .module
                    .textures
                    .get(s.texture)
                    .ok_or_else(|| unsupported("missing texture"))?;
                let name = &texture.name;
                let coords = self.expr(&s.coordinates)?;
                let offset = match s.offset {
                    Some([x, y, z]) if texture.shape == TextureShape::D3 => {
                        format!(", int3({x},{y},{z})")
                    }
                    Some([x, y, _]) => format!(", int2({x},{y})"),
                    None => String::new(),
                };
                let (op, args) = match &s.mode {
                    SampleMode::Implicit => ("Sample", String::new()),
                    SampleMode::Bias(b) => ("SampleBias", format!(", {}", self.expr(b)?)),
                    SampleMode::Level(l) => ("SampleLevel", format!(", {}", self.expr(l)?)),
                    SampleMode::Gradient(x, y) => (
                        "SampleGrad",
                        format!(", {}, {}", self.expr(x)?, self.expr(y)?),
                    ),
                    SampleMode::Fetch(l) => {
                        return Ok(format!(
                            "{name}.Load(int{}({coords}, {}){offset})",
                            s.coordinates.width() + 1,
                            self.expr(l)?
                        ));
                    }
                    _ => return Err(unsupported("comparison sample")),
                };
                format!("{name}.{op}(sampler{name}, {coords}{args}{offset})")
            }
            TextureSize { texture, level } => {
                let name = &self
                    .module
                    .textures
                    .get(*texture)
                    .ok_or_else(|| unsupported("missing texture"))?
                    .name;
                self.dimensions.insert(name.clone());
                format!("bf_size_{name}({})", self.expr(level)?)
            }
        })
    }
    fn args(&mut self, args: &[Expr]) -> Result<String> {
        args.iter()
            .map(|v| self.expr(v))
            .collect::<Result<Vec<_>>>()
            .map(|s| s.join(", "))
    }
}
