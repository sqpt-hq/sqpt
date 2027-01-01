use super::*;
use crate::digits::{DEFAULT_PLACES, ROUNDED};

pub struct DuckDb;

impl Dialect for DuckDb {
    fn name(&self) -> &'static str {
        "duckdb"
    }
    fn verified(&self) -> bool {
        true
    }
    fn has_qualify(&self) -> bool {
        true
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("main")
    }
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) { format!("\"{name}\"") } else { name.into() }
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "bigint",
            Type::Decimal => "decimal(38, 9)",
            Type::Text => "varchar",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("regexp_full_match({x}, '{pattern}')")
    }
    fn convert_text(&self, x: &str, to: Type) -> String {
        format!("try_cast({x} as {})", self.cast_type(to))
    }
    fn float_type(&self) -> Option<&'static str> {
        None
    }
    /// The result of `round` can have up to 38 digits before the decimal point. In a `union` or `coalesce` with a decimal that has
    /// decimal places, the common type would then have no room for them, and DuckDB would drop them without an error
    fn round(&self, x: &str, places: i64) -> String {
        let scale = places.max(0) as u32;
        format!("cast(round({x}, {places}) as decimal({}, {scale}))", ROUNDED + scale)
    }
    fn wide_decimal(&self, places: u32) -> Option<String> {
        Some(format!("decimal(38, {places})"))
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type, digits: Option<(u32, u32)>) -> String {
        let ok = match ty {
            Type::Int => format!(
                "typeof({c}) in ({})",
                one_of(&[
                    "TINYINT",
                    "SMALLINT",
                    "INTEGER",
                    "BIGINT",
                    "HUGEINT",
                    "UTINYINT",
                    "USMALLINT",
                    "UINTEGER",
                    "UBIGINT",
                    "UHUGEINT"
                ])
            ),
            // The type is written as `DECIMAL(12,2)`
            Type::Decimal => {
                let part = |n: u32| format!("try_cast(regexp_extract(typeof({c}), '([0-9]+),([0-9]+)', {n}) as int)");
                let (all, places) = (part(1), part(2));
                match digits {
                    None => format!("typeof({c}) like 'DECIMAL%' and {places} <= {DEFAULT_PLACES}"),
                    Some((n, s)) => format!("typeof({c}) like 'DECIMAL%' and {places} <= {s} and {all} - {places} <= {}", n - s),
                }
            }
            Type::Text => format!("typeof({c}) = 'VARCHAR'"),
            Type::Date => format!("typeof({c}) = 'DATE'"),
            Type::Timestamp => format!("typeof({c}) = 'TIMESTAMP'"),
            Type::TimestampTz => format!("typeof({c}) = 'TIMESTAMP WITH TIME ZONE'"),
            Type::Bool => format!("typeof({c}) = 'BOOLEAN'"),
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        format!("select typeof({c}) as actual_type from {from} where not ({ok}) limit 1")
    }
}
