use crate::{Diagnostic, Result, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// ASCII を小文字に揃えた単語（予約語を含む）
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

const SYMBOLS: &[&str] = &["<=", ">=", "<>", "!=", "(", ")", ",", ".", ";", "=", "<", ">", "+", "-", "*", "/"];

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
                .ok_or_else(|| Diagnostic::new(span(i, i + 2), "コメントが閉じられていません"))?;
            if rest[2..end].contains("/*") {
                return Err(Diagnostic::new(span(i, i + 2), "入れ子のコメントには対応していません"));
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
                    return Err(Diagnostic::new(span(i, i + len + 1), "小数点の後に数字がありません"));
                }
                len += 1 + frac;
            }
            if rest[len..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
                return Err(Diagnostic::new(
                    span(i, i + len + 1),
                    "数値の書き方が正しくないか、対応していない形式です",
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
                    Some((_, '\0')) => return Err(Diagnostic::new(span(start, start + 1), "文字列に NUL は使えません")),
                    Some((_, c)) => s.push(c),
                    None => return Err(Diagnostic::new(span(start, start + 1), "文字列が閉じられていません")),
                }
            }
            Tok::Str(s)
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            i += s.len();
            Tok::Sym(if *s == "!=" { "<>" } else { s })
        } else {
            let msg = match c {
                '"' | '`' | '[' => "引用符で囲んだ名前には対応していません".to_string(),
                '{' => "テンプレート（Jinja など）には対応していません。他の表は source / model の名前で参照します".to_string(),
                _ => format!("対応していない文字 `{c}` です"),
            };
            return Err(Diagnostic::new(span(i, i + c.len_utf8()), msg));
        };
        out.push(Token { tok, span: span(start, i) });
    }
    out.push(Token {
        tok: Tok::Eof,
        span: span(src.len(), src.len()),
    });
    Ok(out)
}
