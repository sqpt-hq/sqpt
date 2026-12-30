//! 字句解析、構文解析、位置情報付きの構文木。
//!
//! 対応する構文だけを受け付け、それ以外は必ずエラーにする。

pub mod ast;
mod dec;
mod lexer;
mod parser;

pub use dec::{Dec, Round};
pub use parser::parse;

/// 1つのソースファイル。
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub name: String,
    pub text: String,
}

/// ファイル内の範囲（バイト位置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub file: usize,
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn to(self, other: Span) -> Span {
        Span {
            file: self.file,
            start: self.start,
            end: other.end.max(self.end),
        }
    }
}

/// 利用者に見せるエラー。
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub span: Span,
    pub message: String,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            span,
            message: message.into(),
            notes: vec![],
        }
    }
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

pub type Result<T> = std::result::Result<T, Diagnostic>;
