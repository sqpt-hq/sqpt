use super::*;

pub struct Postgres;

impl Dialect for Postgres {
    fn name(&self) -> &'static str {
        "postgres"
    }
    fn verified(&self) -> bool {
        true
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("public")
    }
    fn create_table(&self, name: &str, select: &str) -> String {
        // PostgreSQL has no create or replace table. If other views read the table, fail instead of dropping them with cascade
        format!("begin;\ndrop table if exists {name};\ncreate table {name} as\n{select};\ncommit;\n")
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "bigint",
            Type::Decimal => "numeric",
            Type::Text => "text",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("{x} ~ '^({pattern})$'")
    }
    fn convert_text(&self, x: &str, to: Type) -> String {
        let cast = format!("cast({x} as {})", self.cast_type(to));
        if to == Type::Date {
            // Needs PostgreSQL 16
            format!("case when pg_input_is_valid({x}, 'date') then {cast} end")
        } else {
            cast
        }
    }
    /// The text of a plain cast depends on the setting `datestyle`
    fn date_text(&self, x: &str) -> String {
        format!("to_char({x}, 'YYYY-MM-DD')")
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("double precision")
    }
    fn max_name(&self) -> usize {
        63
    }
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        Some(("bool_and", "bool_or"))
    }
    /// Combining two untyped NULLs gives text, which then cannot be combined with a number in the third SELECT
    fn null(&self, ty: Type) -> String {
        let name = match ty {
            Type::Int => "integer",
            Type::Decimal => "numeric",
            Type::Text => "text",
            Type::Date => "date",
            Type::Timestamp => "timestamp",
            Type::TimestampTz => "timestamptz",
            Type::Bool => "boolean",
            Type::Float => "double precision",
        };
        format!("cast(null as {name})")
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type, digits: Option<(u32, u32)>) -> String {
        let names: &[&str] = match ty {
            Type::Int => &["smallint", "integer", "bigint"],
            Type::Decimal => &["numeric"],
            Type::Text => &["text", "character varying"],
            Type::Date => &["date"],
            Type::Timestamp => &["timestamp without time zone"],
            Type::TimestampTz => &["timestamp with time zone"],
            Type::Bool => &["boolean"],
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        let mut ok = format!("pg_typeof({c})::text in ({})", one_of(names));
        if ty == Type::Decimal {
            // numeric can also be NaN or infinity. Proofs about ranges assume that these do not occur
            ok += &format!(" and ({c} is null or {c}::text not in ('NaN', 'Infinity', '-Infinity'))");
            if let Some((all, places)) = digits {
                ok += &format!(
                    " and ({c} is null or ({c} = round({c}, {places}) and abs({c}) < 1e{}))",
                    all - places
                );
            }
        }
        format!("select pg_typeof({c})::text as actual_type, {c} as actual_value from {from} where not ({ok}) limit 1")
    }
}
