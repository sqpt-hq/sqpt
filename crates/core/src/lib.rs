//! 名前解決、型検査、証明器、反例探索、SQL 出力。

pub mod dialect;
pub mod emit;
pub mod eval;
pub mod ir;
pub mod prove;
mod resolve;
pub mod search;

pub use resolve::resolve;

/// SQL Proof Tool の略
pub const NAME: &str = "sqpt";
/// ソースファイルの拡張子
pub const EXTENSION: &str = "sqpt";
