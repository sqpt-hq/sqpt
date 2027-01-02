//! Name resolution, type checking, the prover, the counterexample search and SQL output.

pub mod csv;
pub mod dialect;
pub mod digits;
pub mod emit;
pub mod eval;
pub mod full;
pub mod ir;
pub mod prove;
mod resolve;
pub mod search;

pub use ir::sql_name;
pub use resolve::{resolve, resolve_project};

/// Short for SQL Proof Tool
pub const NAME: &str = "sqpt";
/// The extensions of source files, which are written in SQPL (Structured Query and Proof Language). They mean the same.
/// There are two, so that people can choose if another tool uses one of them. `init` suggests the first one
pub const EXTENSIONS: [&str; 2] = ["sqpl", "sqpt"];
