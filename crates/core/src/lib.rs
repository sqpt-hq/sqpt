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
/// The extension of source files
pub const EXTENSION: &str = "sqpt";
