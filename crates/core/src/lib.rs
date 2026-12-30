//! 名前解決、型検査、証明器、反例探索、SQL 出力。

pub mod dialect;
pub mod emit;
pub mod eval;
pub mod ir;
pub mod prove;
mod resolve;
pub mod search;

pub use resolve::resolve;

/// 仮の名前。変えるときは、ここと Cargo.toml のクレート名を変える。
pub const NAME: &str = "ensuresql";
/// 仮の拡張子。
pub const EXTENSION: &str = "esql";
