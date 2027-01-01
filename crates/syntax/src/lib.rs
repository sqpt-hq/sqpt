//! The lexer, the parser and the syntax tree with positions.
//!
//! Only supported syntax is accepted. Anything else is always an error.

pub mod ast;
mod dec;
mod lexer;
mod parser;
pub mod time;

pub use dec::{Dec, Round};
pub use parser::{parse, valid_date};
pub use time::nearest;

/// One source file.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub name: String,
    pub text: String,
}

/// A range in a file, in bytes.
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

/// An error to show to the user.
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
