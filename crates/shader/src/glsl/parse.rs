//! Reads Unity's combined GLSL ES source into the shader IR.

mod declarations;
pub(super) mod expression;
mod flow;
#[path = "lexer.rs"]
mod lexer;
#[path = "preprocess.rs"]
mod preprocess;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use bundle_fairy_core::{Error, Limits, Result};

use crate::{
    ir::{Expr, ExprKind, Module, Place, Scalar, Statement, TextureShape, Type},
    sm5::Stage,
};
use lexer::{Kind, Token};

const DEPTH: usize = 64;
const MAX_BYTES: usize = 4 << 20;
const MAX_TOKENS: usize = 250_000;
const MAX_IR_NODES: usize = 500_000;

#[derive(Debug)]
pub struct Parsed {
    pub vertex: Module,
    pub fragment: Module,
    pub multiview: bool,
    pub es31: bool,
}

pub fn parse(source: &str, limits: &Limits) -> Result<Parsed> {
    limits.check_input(source.len())?;
    limits.check_unpacked(source.len() as u64)?;
    if source.len() > MAX_BYTES {
        return Err(limit("source size"));
    }
    let budget =
        MAX_TOKENS.min(usize::try_from(limits.max_unpacked_bytes / 16).unwrap_or(usize::MAX));
    let tokens = lexer::lex(source, budget)?;
    // Leaving these out would draw something else.
    let more = tokens.windows(3).any(|t| {
        matches!(t, [hash, ifdef, stage] if hash.text == "#" && ifdef.text == "ifdef"
            && matches!(stage.text, "HULL" | "DOMAIN" | "GEOMETRY"))
    });
    if more {
        return Err(Error::Unsupported(
            "tessellation and geometry stages in GLSL".into(),
        ));
    }
    let vertex = preprocess::stage(&tokens, "VERTEX", budget)?;
    let fragment = preprocess::stage(&tokens, "FRAGMENT", budget)?;
    if vertex.version != fragment.version {
        return Err(unsupported(0, "different stage versions"));
    }
    let multiview = vertex.multiview || fragment.multiview;
    let es31 = vertex.version == 310;
    let ir_budget = MAX_IR_NODES.min(budget.saturating_mul(4));
    let vertex = Parser::new(&vertex.tokens, Stage::Vertex, multiview, ir_budget).run()?;
    let fragment = Parser::new(&fragment.tokens, Stage::Pixel, multiview, ir_budget).run()?;
    Ok(Parsed {
        vertex,
        fragment,
        multiview,
        es31,
    })
}

fn malformed(line: usize, message: impl Display) -> Error {
    Error::Malformed(format!("GLSL line {line}: {message}"))
}

fn unsupported(line: usize, message: impl Display) -> Error {
    Error::Unsupported(format!("GLSL line {line}: {message}"))
}

fn limit(message: &str) -> Error {
    Error::LimitExceeded(format!("GLSL {message}"))
}

fn precedence(operator: &str) -> Option<u8> {
    Some(match operator {
        "||" => 1,
        "^^" => 2,
        "&&" => 3,
        "|" => 4,
        "^" => 5,
        "&" => 6,
        "==" | "!=" => 7,
        "<" | ">" | "<=" | ">=" => 8,
        "<<" | ">>" => 9,
        "+" | "-" => 10,
        "*" | "/" | "%" => 11,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DataType {
    Vector(Type),
    Bool(u8),
    Matrix(u8),
    Sampler(TextureShape, bool),
}

impl DataType {
    fn from_expr(expr: &Expr) -> Self {
        Self::Vector(expr.ty)
    }

    fn ir(self) -> Option<Type> {
        match self {
            Self::Vector(ty) => Some(ty),
            Self::Bool(width) => Some(Type::new(Scalar::Int, width)),
            _ => None,
        }
    }
}

const INT: Type = Type::new(Scalar::Int, 1);
const UINT: Type = Type::new(Scalar::Uint, 1);
const FLOAT: Type = Type::new(Scalar::Float, 1);
const VEC4: Type = Type::new(Scalar::Float, 4);

#[derive(Clone)]
enum Binding {
    Value {
        data: DataType,
        place: Place,
        writable: bool,
    },
    Constant(Value),
    Texture(usize, bool),
    UniformArray {
        uniform: usize,
        data: DataType,
        matrix: bool,
    },
    StereoMatrix(&'static str),
    StereoPosition,
    Block {
        block: usize,
        rows: u32,
        fields: BTreeMap<String, Field>,
    },
    FlatBlock {
        block: usize,
    },
    Words {
        buffer: usize,
        fields: BTreeMap<String, Field>,
        stride: u32,
    },
    Indexable(u32, DataType),
    Immediates,
}

#[derive(Clone)]
struct Field {
    data: DataType,
    count: Option<u32>,
    offset: u32,
    lane: u8,
}

#[derive(Clone)]
enum Value {
    Numeric {
        expr: Expr,
        boolean: bool,
        target: Option<(Place, Vec<u8>)>,
    },
    Matrix(Vec<Expr>),
    Sampler(usize, bool),
}

impl Value {
    fn numeric(expr: Expr, boolean: bool) -> Self {
        Self::Numeric {
            expr,
            boolean,
            target: None,
        }
    }

    fn ty(&self) -> DataType {
        match self {
            Self::Numeric {
                expr,
                boolean: true,
                ..
            } => DataType::Bool(expr.ty.width),
            Self::Numeric { expr, .. } => DataType::from_expr(expr),
            Self::Matrix(parts) => DataType::Matrix(parts.len() as u8),
            Self::Sampler(_, _) => DataType::Sampler(TextureShape::D2, false),
        }
    }

    fn expr(self, line: usize) -> Result<Expr> {
        match self {
            Self::Numeric { expr, .. } => Ok(expr),
            _ => Err(unsupported(line, "expected a numeric value")),
        }
    }
}

struct Parser<'a, 't> {
    tokens: &'t [Token<'a>],
    last_line: usize,
    module: Module,
    scopes: Vec<BTreeMap<&'a str, Binding>>,
    structs: BTreeMap<&'a str, Vec<declarations::Member<'a>>>,
    temp: u32,
    scratch: u32,
    main: bool,
    /// The functions that the source has, other than `main`.
    helpers: BTreeSet<&'static str>,
    multiview: bool,
    views: bool,
    loops: usize,
    switches: usize,
    case_allowed: bool,
    ir_budget: usize,
    buffer_slots: BTreeSet<u32>,
    position_temp: Option<Place>,
}

impl<'a, 't> Parser<'a, 't> {
    fn new(tokens: &'t [Token<'a>], stage: Stage, multiview: bool, ir_budget: usize) -> Self {
        Self {
            tokens,
            last_line: 1,
            module: Module::new(stage),
            scopes: vec![BTreeMap::new()],
            structs: BTreeMap::new(),
            temp: 0,
            scratch: 0,
            main: false,
            helpers: BTreeSet::new(),
            multiview,
            views: false,
            loops: 0,
            switches: 0,
            case_allowed: false,
            ir_budget,
            buffer_slots: BTreeSet::new(),
            position_temp: None,
        }
    }

    fn run(mut self) -> Result<Module> {
        while self.peek().is_some() {
            self.global()?;
        }
        if !self.main {
            return Err(self.bad("missing main"));
        }
        if self.module.stage == Stage::Vertex {
            if self.multiview && !self.views {
                return Err(self.bad("multiview without layout(num_views = 2)"));
            }
            flow::position(&mut self.module, self.position_temp)?;
        }
        Ok(self.module)
    }

    fn line(&self) -> usize {
        self.tokens
            .first()
            .map_or(self.last_line, |token| token.line)
    }

    fn bad(&self, message: impl Display) -> Error {
        malformed(self.line(), message)
    }

    fn unknown(&self, message: impl Display) -> Error {
        unsupported(self.line(), message)
    }

    fn peek(&self) -> Option<&'a str> {
        self.tokens.first().map(|token| token.text)
    }

    fn next(&mut self) -> Result<Token<'a>> {
        let (token, rest) = self
            .tokens
            .split_first()
            .ok_or_else(|| self.bad("unexpected end of stage"))?;
        self.tokens = rest;
        self.last_line = token.line;
        Ok(*token)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.peek() != Some(text) {
            return false;
        }
        if let Some((token, rest)) = self.tokens.split_first() {
            self.last_line = token.line;
            self.tokens = rest;
        }
        true
    }

    fn require(&mut self, text: &str) -> Result<()> {
        if !self.eat(text) {
            return Err(self.bad(format_args!(
                "expected {text}, found {}",
                self.peek().unwrap_or("end of stage")
            )));
        }
        Ok(())
    }

    fn identifier(&mut self) -> Result<&'a str> {
        let token = self.next()?;
        if token.kind != Kind::Word {
            return Err(malformed(token.line, "expected identifier"));
        }
        Ok(token.text)
    }

    fn bind(&mut self, name: &'a str, binding: Binding) -> Result<()> {
        if self
            .scopes
            .last_mut()
            .is_some_and(|scope| scope.insert(name, binding).is_some())
        {
            return Err(self.bad(format_args!("duplicate declaration {name}")));
        }
        Ok(())
    }

    fn scoped(&mut self, action: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.scopes.push(BTreeMap::new());
        let result = action(self);
        self.scopes.pop();
        result
    }

    fn statement(&mut self, depth: usize) -> Result<()> {
        if depth > DEPTH {
            return Err(limit("statement nesting"));
        }
        let allow_case = std::mem::take(&mut self.case_allowed);
        match self.peek() {
            Some("{") => self.braces(depth + 1, false),
            Some(";") => self.require(";"),
            Some("if") => {
                self.require("if")?;
                let test = self.condition()?;
                self.emit(Statement::If(test));
                self.scoped(|parser| parser.statement(depth + 1))?;
                if self.eat("else") {
                    self.emit(Statement::Else);
                    self.scoped(|parser| parser.statement(depth + 1))?;
                }
                self.emit(Statement::EndIf);
                Ok(())
            }
            Some("while") => {
                self.require("while")?;
                self.emit(Statement::Loop);
                let test = self.condition()?;
                if expression::constant_int(&test) != Some(u32::MAX) {
                    self.break_unless(test);
                }
                self.loop_body(depth)
            }
            Some("for") => self.for_loop(depth),
            Some("switch") => {
                self.require("switch")?;
                self.require("(")?;
                let value = self.expression()?.expr(self.line())?;
                self.require(")")?;
                if value.width() != 1 || value.ty.scalar == Scalar::Float {
                    return Err(self.bad("switch requires a scalar integer"));
                }
                self.emit(Statement::Switch(value));
                self.switches += 1;
                self.braces(depth + 1, true)?;
                self.switches -= 1;
                self.emit(Statement::EndSwitch);
                Ok(())
            }
            Some("case") if allow_case => {
                self.require("case")?;
                let value = self.constant_int()?;
                self.require(":")?;
                self.emit(Statement::Case(value as i32));
                Ok(())
            }
            Some("default") if allow_case => {
                self.require("default")?;
                self.require(":")?;
                self.emit(Statement::Default);
                Ok(())
            }
            Some("break") if self.loops + self.switches != 0 => {
                self.require("break")?;
                self.require(";")?;
                self.emit(Statement::Break);
                Ok(())
            }
            Some("continue") if self.loops != 0 => {
                self.require("continue")?;
                self.require(";")?;
                self.emit(Statement::Continue);
                Ok(())
            }
            Some("discard") if self.module.stage == Stage::Pixel => {
                self.require("discard")?;
                self.require(";")?;
                self.emit(Statement::Discard);
                Ok(())
            }
            Some("return") => {
                self.require("return")?;
                self.require(";")?;
                self.emit(Statement::Return);
                Ok(())
            }
            Some("do") => Err(self.unknown("do-while loop")),
            _ => self.simple(";"),
        }
    }

    fn braces(&mut self, depth: usize, cases: bool) -> Result<()> {
        self.require("{")?;
        self.scoped(|parser| {
            while !parser.eat("}") {
                parser.case_allowed = cases;
                parser.statement(depth)?;
            }
            Ok(())
        })
    }

    fn condition(&mut self) -> Result<Expr> {
        self.require("(")?;
        let value = self.expression()?;
        self.require(")")?;
        expression::boolean_scalar(value, self.line())
    }

    fn break_unless(&mut self, test: Expr) {
        self.emit(Statement::If(expression::logical_not(test)));
        self.emit(Statement::Break);
        self.emit(Statement::EndIf);
    }

    fn loop_body(&mut self, depth: usize) -> Result<()> {
        self.loops += 1;
        self.scoped(|parser| parser.statement(depth + 1))?;
        self.loops -= 1;
        self.emit(Statement::EndLoop);
        Ok(())
    }

    fn for_loop(&mut self, depth: usize) -> Result<()> {
        self.require("for")?;
        self.require("(")?;
        self.scoped(|parser| {
            if !parser.eat(";") {
                parser.simple(";")?;
            }
            parser.emit(Statement::Loop);
            if !parser.eat(";") {
                let condition = parser.expression()?;
                let test = expression::boolean_scalar(condition, parser.line())?;
                parser.require(";")?;
                parser.break_unless(test);
            }
            let at = parser.module.body.len();
            if !parser.eat(")") {
                parser.simple(")")?;
            }
            let update = parser.module.body.split_off(at);
            let at = parser.module.body.len();
            parser.loops += 1;
            parser.scoped(|parser| parser.statement(depth + 1))?;
            parser.loops -= 1;
            if !update.is_empty() {
                let mut nested = 0u32;
                for statement in parser.module.body.iter().skip(at) {
                    match statement {
                        Statement::Loop => nested += 1,
                        Statement::EndLoop => nested = nested.saturating_sub(1),
                        Statement::Continue if nested == 0 => {
                            return Err(parser.unknown("continue in a for loop with an update"));
                        }
                        _ => {}
                    }
                }
            }
            parser.module.body.extend(update);
            parser.emit(Statement::EndLoop);
            Ok(())
        })
    }

    fn simple(&mut self, end: &str) -> Result<()> {
        if self.is_local_declaration() {
            return self.local(end);
        }
        let prefix = if self.eat("++") {
            Some("++")
        } else if self.eat("--") {
            Some("--")
        } else {
            None
        };
        let left = self.expression()?;
        let operator = match prefix {
            Some(operator) => operator,
            None => self.next()?.text,
        };
        if operator == end {
            return Err(self.unknown("expression statement without assignment"));
        }
        let data = left.ty();
        let value = match operator {
            "++" | "--" => {
                let one = self.one(data)?;
                self.binary(if operator == "++" { "+" } else { "-" }, left.clone(), one)?
            }
            "=" => self.expression()?,
            "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" => {
                let right = self.expression()?;
                self.binary(operator.trim_end_matches('='), left.clone(), right)?
            }
            _ => return Err(self.unknown(format_args!("assignment operator {operator}"))),
        };
        self.require(end)?;
        let Value::Numeric {
            target: Some((place, components)),
            ..
        } = left
        else {
            return Err(self.bad("assignment requires a writable place"));
        };
        self.assign(place, components, data, value)
    }

    fn one(&self, data: DataType) -> Result<Value> {
        let DataType::Vector(ty) = data else {
            return Err(self.bad("increment requires numeric value"));
        };
        let one = match ty.scalar {
            Scalar::Float => Expr::float(1.0),
            Scalar::Int => Expr::int(1),
            Scalar::Uint => Expr::int(1).bits(Scalar::Uint),
        };
        Ok(Value::numeric(one.splat(usize::from(ty.width)), false))
    }

    fn emit(&mut self, statement: Statement) {
        self.module.body.push(statement);
    }

    fn scratch(&mut self, expr: Expr) -> Expr {
        let id = self.scratch;
        self.scratch += 1;
        let ty = expr.ty;
        self.emit(Statement::Let(id, expr));
        Expr::read(Place::Scratch(id), ty)
    }

    fn temp(&mut self, data: DataType) -> Result<Place> {
        let ty = data.ir().ok_or_else(|| self.unknown("temporary type"))?;
        let register = self.temp;
        self.temp += 1;
        Ok(Place::Temp {
            register,
            int: ty.scalar != Scalar::Float,
        })
    }

    fn assign(
        &mut self,
        place: Place,
        components: Vec<u8>,
        data: DataType,
        value: Value,
    ) -> Result<()> {
        if value.ty() != data && !expression::implicit_conversion(value.ty(), data) {
            return Err(self.bad(format_args!("cannot assign {:?} to {data:?}", value.ty())));
        }
        let mut value = value.expr(self.line())?;
        if place == Place::Eye {
            let mut inner = &value;
            while let ExprKind::Convert(next) | ExprKind::Bits(next) = &inner.kind {
                inner = next;
            }
            if inner.kind != ExprKind::Read(Place::Eye) {
                return Err(self.unknown("assignment to the writer's eye varying"));
            }
            return Ok(());
        }
        if let Some(ty) = data.ir()
            && ty.scalar != value.ty.scalar
        {
            value = value.convert(ty.scalar);
        }
        if matches!(
            place,
            Place::Temp { int: true, .. } | Place::Indexable { .. }
        ) {
            value = value.bits(Scalar::Int);
        }
        let mut permutation: Vec<_> = components.into_iter().enumerate().collect();
        permutation.sort_unstable_by_key(|(_, component)| *component);
        let components: Vec<_> = permutation
            .iter()
            .map(|(_, component)| *component)
            .collect();
        if components
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a == b))
        {
            return Err(self.bad("duplicate components in write mask"));
        }
        if !permutation
            .iter()
            .map(|(index, _)| *index)
            .eq(0..permutation.len())
        {
            let permute: Vec<_> = permutation
                .into_iter()
                .map(|(index, _)| index as u8)
                .collect();
            value = value.swizzle(&permute);
        }
        if matches!(place, Place::Temp { .. } | Place::Indexable { .. })
            && components.len() > 1
            && components.len() < 4
        {
            value = self.scratch(value);
        }
        // One IR assignment evaluates its complete right side before any lane is written.
        self.emit(Statement::Assign {
            place,
            components,
            value,
        });
        Ok(())
    }
}
