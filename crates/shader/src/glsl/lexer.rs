use super::{limit, malformed};
use bundle_fairy_core::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Word,
    Number,
    Punctuation,
    Newline,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token<'a> {
    pub text: &'a str,
    pub kind: Kind,
    pub line: usize,
    pub offset: usize,
}

pub(super) fn lex(source: &str, budget: usize) -> Result<Vec<Token<'_>>> {
    let bytes = source.as_bytes();
    let (mut at, mut line) = (0, 1);
    let mut tokens = Vec::new();
    let mut comment = false;
    while let Some(&byte) = bytes.get(at) {
        let tail = bytes.get(at..).unwrap_or_default();
        let start = at;
        let kind = if tail.starts_with(b"\\\r\n") || tail.starts_with(b"\\\n") {
            at += if tail.starts_with(b"\\\r\n") { 3 } else { 2 };
            line += 1;
            continue;
        } else if byte == b'\n' {
            at += 1;
            Kind::Newline
        } else if comment {
            if tail.starts_with(b"*/") {
                comment = false;
                at += 2;
            } else {
                at += 1;
            }
            continue;
        } else if tail.starts_with(b"//") {
            at += tail.iter().position(|b| *b == b'\n').unwrap_or(tail.len());
            continue;
        } else if tail.starts_with(b"/*") {
            comment = true;
            at += 2;
            continue;
        } else if byte.is_ascii_whitespace() {
            at += 1;
            continue;
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            at += 1;
            while bytes
                .get(at)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                at += 1;
            }
            Kind::Word
        } else if byte.is_ascii_digit()
            || (byte == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit))
        {
            at += 1;
            let hex = tail.starts_with(b"0x") || tail.starts_with(b"0X");
            while let Some(&next) = bytes.get(at) {
                let exponent_sign = !hex
                    && matches!(next, b'+' | b'-')
                    && matches!(bytes.get(at - 1), Some(b'e' | b'E'));
                if !next.is_ascii_alphanumeric() && next != b'.' && !exponent_sign {
                    break;
                }
                at += 1;
            }
            Kind::Number
        } else if b"(){}[];.,:?~!+*/%<=>&|^-#".contains(&byte) {
            const OPERATORS: &[&[u8]] = &[
                b"<<=", b">>=", b"++", b"--", b"&&", b"||", b"^^", b"<<", b">>", b"==", b"!=",
                b"<=", b">=", b"+=", b"-=", b"*=", b"/=", b"%=", b"&=", b"|=", b"^=", b"##",
            ];
            at += OPERATORS
                .iter()
                .find(|op| tail.starts_with(op))
                .map_or(1, |op| op.len());
            Kind::Punctuation
        } else {
            return Err(malformed(
                line,
                format_args!("unexpected byte 0x{byte:02x}"),
            ));
        };
        if tokens.len() >= budget {
            return Err(limit("token count"));
        }
        let text = source
            .get(start..at)
            .ok_or_else(|| malformed(line, "invalid token"))?;
        tokens.push(Token {
            text,
            kind,
            line,
            offset: start,
        });
        if kind == Kind::Newline {
            line += 1;
        }
    }
    if comment {
        return Err(malformed(line, "unterminated comment"));
    }
    Ok(tokens)
}
