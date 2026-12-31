use super::*;

pub struct DuckDb;

impl Dialect for DuckDb {
    fn name(&self) -> &'static str {
        "duckdb"
    }
    fn verified(&self) -> bool {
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
        let scale = places.max(0);
        format!("cast(round({x}, {places}) as decimal({}, {scale}))", 20 + scale)
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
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
            Type::Decimal => format!("typeof({c}) like 'DECIMAL%'"),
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
