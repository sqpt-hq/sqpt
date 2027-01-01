use crate::{Diagnostic, Result, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// A word with its ASCII letters in lower case (includes reserved words)
    Word(String),
    Number(String),
    Str(String),
    Sym(&'static str),
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

const SYMBOLS: &[&str] = &[
    "<=", ">=", "<>", "!=", "(", ")", ",", ".", ";", "=", "<", ">", "+", "-", "*", "/", "||", "%",
];

pub fn lex(file: usize, src: &str) -> Result<Vec<Token>> {
    let mut out = vec![];
    let mut i = 0;
    let span = |start, end| Span { file, start, end };
    while let Some(c) = src[i..].chars().next() {
        let rest = &src[i..];
        let start = i;
        if c.is_whitespace() || (i == 0 && c == '\u{feff}') {
            i += c.len_utf8();
            continue;
        }
        if rest.starts_with("--") {
            i += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with("/*") {
            let end = rest
                .find("*/")
                .ok_or_else(|| Diagnostic::new(span(i, i + 2), "this comment is not closed"))?;
            if rest[2..end].contains("/*") {
                return Err(Diagnostic::new(span(i, i + 2), "nested comments are not supported"));
            }
            i += end + 2;
            continue;
        }
        let tok = if c.is_alphabetic() || c == '_' {
            let len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
            i += len;
            Tok::Word(rest[..len].to_ascii_lowercase())
        } else if c.is_ascii_digit() {
            let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let mut len = digits(rest);
            if rest[len..].starts_with('.') {
                let frac = digits(&rest[len + 1..]);
                if frac == 0 {
                    return Err(Diagnostic::new(span(i, i + len + 1), "there are no digits after the decimal point"));
                }
                len += 1 + frac;
            }
            if rest[len..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
                return Err(Diagnostic::new(
                    span(i, i + len + 1),
                    "this number is malformed or in an unsupported format",
                ));
            }
            i += len;
            Tok::Number(rest[..len].to_string())
        } else if c == '\'' {
            let mut s = String::new();
            let mut it = rest.char_indices().skip(1).peekable();
            loop {
                match it.next() {
                    Some((_, '\'')) if matches!(it.peek(), Some((_, '\''))) => {
                        it.next();
                        s.push('\'');
                    }
                    Some((k, '\'')) => {
                        i += k + 1;
                        break;
                    }
                    Some((_, '\0')) => return Err(Diagnostic::new(span(start, start + 1), "a string cannot contain NUL")),
                    Some((_, c)) => s.push(c),
                    None => return Err(Diagnostic::new(span(start, start + 1), "this string is not closed")),
                }
            }
            Tok::Str(s)
        } else if rest.starts_with("==") {
            return Err(Diagnostic::new(span(i, i + 2), "`==` is not supported. Write `=`"));
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            i += s.len();
            Tok::Sym(if *s == "!=" { "<>" } else { s })
        } else {
            let (len, msg) = match c {
                '"' | '`' | '[' => (1, "quoted names are not supported".to_string()),
                '{' => (
                    1,
                    "templates are not supported. Refer to other tables by their source / model name".to_string(),
                ),
                ':' if rest.starts_with("::") => (2, "`::` is not supported".to_string()),
                '~' => (1, "regular expressions are not supported".to_string()),
                _ => (c.len_utf8(), format!("unsupported character `{c}`")),
            };
            let d = Diagnostic::new(span(i, i + len), msg);
            return Err(match c {
                '"' => d.note("write the name without quotes. A text has single quotes, such as 'paid'"),
                '`' => d.note("write the name without quotes"),
                ':' => d.note("write `cast(value as date)`, or `date '2026-01-31'` for a constant"),
                '~' => d.note("for simple patterns, write `like`, such as `email like '%@example.com'`"),
                '!' => d.note("write `not`"),
                '&' => d.note("write `and`"),
                '|' => d.note("write `or`"),
                _ => d,
            });
        };
        out.push(Token { tok, span: span(start, i) });
    }
    out.push(Token {
        tok: Tok::Eof,
        span: span(src.len(), src.len()),
    });
    Ok(out)
}
