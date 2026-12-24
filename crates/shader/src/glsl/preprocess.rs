use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::Result;

use super::lexer::{Kind, Token};
use super::{DEPTH, limit, malformed, unsupported};

struct Macro<'a> {
    parameters: Option<Vec<&'a str>>,
    body: Vec<Token<'a>>,
}

struct Branch {
    parent: bool,
    matched: bool,
    active: bool,
    seen_else: bool,
}

pub(super) struct StageSource<'a> {
    pub tokens: Vec<Token<'a>>,
    pub version: u32,
    pub multiview: bool,
}

pub(super) fn stage<'a>(
    source: &[Token<'a>],
    name: &'static str,
    budget: usize,
) -> Result<StageSource<'a>> {
    let mut state = Preprocessor {
        macros: BTreeMap::from([(
            name,
            Macro {
                parameters: None,
                body: vec![synthetic("1", 1)],
            },
        )]),
        branches: Vec::new(),
        fuel: budget,
        version: None,
        multiview: false,
    };
    let mut tokens = Vec::new();
    let mut pending = Vec::new();
    for line in source.split(|token| token.kind == Kind::Newline) {
        if let Some((first, rest)) = line.split_first()
            && first.text == "#"
        {
            tokens.extend(state.expand(&pending, 0)?);
            pending.clear();
            state.directive(rest, first.line)?;
        } else if state.active() {
            pending.extend_from_slice(line);
        }
    }
    tokens.extend(state.expand(&pending, 0)?);
    if !state.branches.is_empty() {
        return Err(malformed(0, "unterminated preprocessor conditional"));
    }
    let version = state
        .version
        .ok_or_else(|| malformed(0, "missing #version"))?;
    Ok(StageSource {
        tokens,
        version,
        multiview: state.multiview,
    })
}

fn synthetic(text: &'static str, line: usize) -> Token<'static> {
    Token {
        text,
        kind: Kind::Number,
        line,
        offset: 0,
    }
}

struct Preprocessor<'a> {
    macros: BTreeMap<&'a str, Macro<'a>>,
    branches: Vec<Branch>,
    fuel: usize,
    version: Option<u32>,
    multiview: bool,
}

impl<'a> Preprocessor<'a> {
    fn active(&self) -> bool {
        self.branches.last().is_none_or(|branch| branch.active)
    }

    fn spend(&mut self, count: usize) -> Result<()> {
        self.fuel = self
            .fuel
            .checked_sub(count)
            .ok_or_else(|| limit("macro expansion"))?;
        Ok(())
    }

    fn directive(&mut self, line: &[Token<'a>], number: usize) -> Result<()> {
        let Some((kind, args)) = line.split_first() else {
            return Ok(());
        };
        match kind.text {
            "if" | "ifdef" | "ifndef" => {
                if self.branches.len() >= DEPTH {
                    return Err(limit("preprocessor nesting"));
                }
                let parent = self.active();
                let active = match kind.text {
                    "ifdef" | "ifndef" => {
                        let name = one_word(args, number)?;
                        parent && (self.macros.contains_key(name) == (kind.text == "ifdef"))
                    }
                    _ => parent && self.condition(args, number)?,
                };
                self.branches.push(Branch {
                    parent,
                    matched: active,
                    active,
                    seen_else: false,
                });
            }
            "elif" | "else" => {
                let branch = self
                    .branches
                    .last()
                    .ok_or_else(|| malformed(number, "unmatched conditional"))?;
                if branch.seen_else || (kind.text == "else" && !args.is_empty()) {
                    return Err(malformed(number, "invalid conditional continuation"));
                }
                let active = branch.parent
                    && !branch.matched
                    && (kind.text == "else" || self.condition(args, number)?);
                if let Some(branch) = self.branches.last_mut() {
                    branch.active = active;
                    branch.matched |= active;
                    branch.seen_else = kind.text == "else";
                }
            }
            "endif" => {
                if !args.is_empty() || self.branches.pop().is_none() {
                    return Err(malformed(number, "invalid #endif"));
                }
            }
            _ if !self.active() => {}
            "define" => self.define(args, number)?,
            "undef" => {
                self.macros.remove(one_word(args, number)?);
            }
            "version" => {
                let version = match args {
                    [v, es] if v.text == "300" && es.text == "es" => 300,
                    [v, es] if v.text == "310" && es.text == "es" => 310,
                    _ => return Err(unsupported(number, "GLSL ES version")),
                };
                if self.version.replace(version).is_some() {
                    return Err(malformed(number, "multiple GLSL versions"));
                }
            }
            "extension" => {
                let [name, colon, behavior] = args else {
                    return Err(malformed(number, "invalid #extension"));
                };
                if colon.text != ":"
                    || !matches!(behavior.text, "require" | "enable" | "warn" | "disable")
                {
                    return Err(malformed(number, "invalid #extension"));
                }
                match name.text {
                    "GL_OVR_multiview2" => self.multiview = behavior.text != "disable",
                    "GL_EXT_shader_texture_lod" => {}
                    _ => return Err(unsupported(number, format_args!("extension {}", name.text))),
                }
            }
            _ => return Err(unsupported(number, format_args!("directive {}", kind.text))),
        }
        Ok(())
    }

    fn define(&mut self, args: &[Token<'a>], line: usize) -> Result<()> {
        let (name, mut body) = args
            .split_first()
            .filter(|(name, _)| name.kind == Kind::Word)
            .ok_or_else(|| malformed(line, "missing macro name"))?;
        let mut parameters = None;
        if let Some(open) = body.first()
            && open.text == "("
            && open.offset == name.offset + name.text.len()
        {
            let mut params = Vec::new();
            let mut names = BTreeSet::new();
            let (_, mut rest) = body
                .split_first()
                .ok_or_else(|| malformed(line, "macro parameters"))?;
            if rest.first().is_some_and(|token| token.text != ")") {
                loop {
                    let (param, next) = rest
                        .split_first()
                        .filter(|(param, _)| param.kind == Kind::Word)
                        .ok_or_else(|| malformed(line, "invalid macro parameter"))?;
                    if !names.insert(param.text) {
                        return Err(malformed(line, "duplicate macro parameter"));
                    }
                    params.push(param.text);
                    rest = next;
                    if let Some((comma, next)) = rest.split_first()
                        && comma.text == ","
                    {
                        rest = next;
                    } else {
                        break;
                    }
                }
            }
            let (_, rest) = rest
                .split_first()
                .filter(|(close, _)| close.text == ")")
                .ok_or_else(|| malformed(line, "unterminated macro parameters"))?;
            body = rest;
            parameters = Some(params);
        }
        if body.iter().any(|token| matches!(token.text, "#" | "##")) {
            return Err(unsupported(line, "macro stringification or token pasting"));
        }
        self.macros.insert(
            name.text,
            Macro {
                parameters,
                body: body.to_vec(),
            },
        );
        Ok(())
    }

    fn expand(&mut self, input: &[Token<'a>], depth: usize) -> Result<Vec<Token<'a>>> {
        if depth > DEPTH {
            return Err(limit("macro nesting"));
        }
        self.spend(input.len())?;
        let mut out = Vec::new();
        let mut input = input;
        while let Some((token, rest)) = input.split_first() {
            input = rest;
            let Some(definition) = self.macros.get(token.text) else {
                out.push(*token);
                continue;
            };
            let body = if let Some(parameters) = &definition.parameters {
                if input.first().is_none_or(|next| next.text != "(") {
                    out.push(*token);
                    continue;
                }
                let (mut args, remaining) = arguments(input, token.line)?;
                input = remaining;
                if parameters.is_empty()
                    && args.len() == 1
                    && args.first().is_some_and(|arg| arg.is_empty())
                {
                    args.clear();
                }
                if args.len() != parameters.len() {
                    return Err(malformed(token.line, "macro arity"));
                }
                let mut body = Vec::new();
                for part in &definition.body {
                    if let Some(index) = parameters.iter().position(|p| *p == part.text)
                        && let Some(arg) = args.get(index)
                    {
                        if body.len().saturating_add(arg.len()) > self.fuel {
                            return Err(limit("macro substitution"));
                        }
                        body.extend_from_slice(arg);
                    } else {
                        if body.len() >= self.fuel {
                            return Err(limit("macro substitution"));
                        }
                        body.push(Token {
                            line: token.line,
                            ..*part
                        });
                    }
                }
                body
            } else {
                if definition.body.len() > self.fuel {
                    return Err(limit("macro substitution"));
                }
                definition
                    .body
                    .iter()
                    .map(|part| Token {
                        line: token.line,
                        ..*part
                    })
                    .collect()
            };
            let expanded = self.expand(&body, depth + 1)?;
            // An object macro can name a function macro called by the following tokens.
            if let Some(last) = expanded.last()
                && self
                    .macros
                    .get(last.text)
                    .is_some_and(|def| def.parameters.is_some())
                && input.first().is_some_and(|next| next.text == "(")
            {
                let (_, remaining) = arguments(input, token.line)?;
                let consumed = input.len() - remaining.len();
                let mut call = vec![*last];
                call.extend(input.iter().take(consumed).copied());
                out.extend(expanded.iter().take(expanded.len() - 1).copied());
                out.extend(self.expand(&call, depth + 1)?);
                input = remaining;
            } else {
                out.extend(expanded);
            }
        }
        Ok(out)
    }

    fn condition(&mut self, args: &[Token<'a>], line: usize) -> Result<bool> {
        let mut tokens = Vec::new();
        let mut rest = args;
        while let Some((token, tail)) = rest.split_first() {
            rest = tail;
            if token.text != "defined" {
                tokens.push(*token);
                continue;
            }
            let parens = rest.first().is_some_and(|token| token.text == "(");
            if parens {
                rest = rest.get(1..).unwrap_or_default();
            }
            let (ident, next) = rest
                .split_first()
                .filter(|(ident, _)| ident.kind == Kind::Word)
                .ok_or_else(|| malformed(line, "invalid defined operand"))?;
            rest = next;
            if parens {
                let (_, next) = rest
                    .split_first()
                    .filter(|(token, _)| token.text == ")")
                    .ok_or_else(|| malformed(line, "unclosed defined operand"))?;
                rest = next;
            }
            tokens.push(synthetic(
                if self.macros.contains_key(ident.text) {
                    "1"
                } else {
                    "0"
                },
                line,
            ));
        }
        let expanded = self.expand(&tokens, 0)?;
        let mut cursor = expanded.as_slice();
        let value = integer_expr(&mut cursor, 0, 0, true, line)?;
        if !cursor.is_empty() {
            return Err(malformed(line, "trailing tokens in #if"));
        }
        Ok(value != 0)
    }
}

fn one_word<'a>(tokens: &[Token<'a>], line: usize) -> Result<&'a str> {
    match tokens {
        [word] if word.kind == Kind::Word => Ok(word.text),
        _ => Err(malformed(line, "expected a macro name")),
    }
}

fn arguments<'t, 'a>(
    tokens: &'t [Token<'a>],
    line: usize,
) -> Result<(Vec<&'t [Token<'a>]>, &'t [Token<'a>])> {
    let mut args = Vec::new();
    let (mut depth, mut start) = (0usize, 1);
    for (index, token) in tokens.iter().enumerate().skip(1) {
        match token.text {
            "(" => depth += 1,
            ")" | "," if depth == 0 => {
                args.push(tokens.get(start..index).unwrap_or_default());
                start = index + 1;
                if token.text == ")" {
                    return Ok((args, tokens.get(start..).unwrap_or_default()));
                }
            }
            ")" => depth -= 1,
            _ => {}
        }
    }
    Err(malformed(line, "unterminated macro call"))
}

pub(super) fn integer(text: &str) -> Option<u32> {
    let text = text.trim_end_matches(['u', 'U']);
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if text.len() > 1 && text.starts_with('0') {
        u32::from_str_radix(text, 8).ok()
    } else {
        text.parse().ok()
    }
}

fn integer_expr(
    tokens: &mut &[Token<'_>],
    minimum: u8,
    depth: usize,
    eval: bool,
    line: usize,
) -> Result<i32> {
    if depth > DEPTH {
        return Err(limit("preprocessor expression nesting"));
    }
    let (token, rest) = tokens
        .split_first()
        .ok_or_else(|| malformed(line, "missing #if operand"))?;
    *tokens = rest;
    let mut left = match token.text {
        "(" => {
            let value = integer_expr(tokens, 0, depth + 1, eval, line)?;
            let (_, rest) = tokens
                .split_first()
                .filter(|(token, _)| token.text == ")")
                .ok_or_else(|| malformed(line, "unclosed #if expression"))?;
            *tokens = rest;
            value
        }
        "!" | "~" | "-" | "+" => {
            let value = integer_expr(tokens, 12, depth + 1, eval, line)?;
            match token.text {
                "!" => i32::from(value == 0),
                "~" => !value,
                "-" => value.wrapping_neg(),
                _ => value,
            }
        }
        _ if token.kind == Kind::Word => 0,
        _ => integer(token.text).ok_or_else(|| malformed(line, "invalid #if integer"))? as i32,
    };
    while let Some((op, rest)) = tokens.split_first() {
        let Some(precedence) = super::precedence(op.text) else {
            break;
        };
        if precedence < minimum {
            break;
        }
        *tokens = rest;
        let right_eval = eval && (op.text != "&&" || left != 0) && (op.text != "||" || left == 0);
        let right = integer_expr(tokens, precedence + 1, depth + 1, right_eval, line)?;
        if eval {
            left = match op.text {
                "||" => i32::from(left != 0 || right != 0),
                "^^" => i32::from((left != 0) ^ (right != 0)),
                "&&" => i32::from(left != 0 && right != 0),
                "|" => left | right,
                "^" => left ^ right,
                "&" => left & right,
                "==" => i32::from(left == right),
                "!=" => i32::from(left != right),
                "<" => i32::from(left < right),
                "<=" => i32::from(left <= right),
                ">" => i32::from(left > right),
                ">=" => i32::from(left >= right),
                "<<" => left.wrapping_shl(right as u32),
                ">>" => left.wrapping_shr(right as u32),
                "+" => left.wrapping_add(right),
                "-" => left.wrapping_sub(right),
                "*" => left.wrapping_mul(right),
                "/" if right != 0 => left.wrapping_div(right),
                "%" if right != 0 => left.wrapping_rem(right),
                _ => return Err(malformed(line, "invalid #if arithmetic")),
            };
        }
    }
    Ok(left)
}
