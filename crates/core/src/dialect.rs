//! One adapter for each SQL dialect.
//!
//! An adapter must reproduce the semantics below exactly in the SQL of its dialect.
//! Syntax that it cannot reproduce is an error in `check`. The assumed semantics are:
//!
//! - Divisions and avg return floating point. Dividing two integers does not truncate
//! - Additions, subtractions, products and sums of int and decimal are exact (overflow is a runtime error).
//!   Some dialects round the product of two decimals. `product_scale` tells this to the prover
//! - Constants such as `1.5` are decimal
//! - `cast` of a text accepts only the forms in `text_form`, and gives NULL for the rest. Databases accept more, such as `' 12 '` or `today`
//! - Dates are from year 1 to 9999
//! - Names are case-insensitive (only the names of tables in the database are passed on as written)
//!
//! To add a dialect, implement `Dialect` in a new file in `dialect/` and add it to `ALL`.

use crate::eval::CAST_SCALE;
use crate::ir::*;
use sqpt_syntax::ast::{BinOp, SetOp, Type};
use sqpt_syntax::{Dec, Diagnostic};

mod bigquery;
mod check;
mod duckdb;
mod postgres;
mod snowflake;

pub use bigquery::BigQuery;
pub use check::{check, warnings};
pub use duckdb::DuckDb;
pub use postgres::Postgres;
pub use snowflake::Snowflake;

pub trait Dialect: Sync {
    fn name(&self) -> &'static str;

    /// Whether it was run on a real database and matched the semantics of the prover
    fn verified(&self) -> bool;

    /// The schema where views are created if none is given
    fn default_schema(&self) -> Option<&'static str> {
        None
    }

    /// Whether a schema for the views must be given
    fn requires_schema(&self) -> bool {
        false
    }

    /// A name, quoted if necessary
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) {
            format!("\"{}\"", name.to_ascii_lowercase())
        } else {
            name.into()
        }
    }

    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    /// An exact decimal constant
    fn decimal(&self, v: Dec) -> String {
        if v.is_int() { format!("{v}.0") } else { v.to_string() }
    }

    /// How to write a `union`, `except` or `intersect` that removes duplicates
    fn set_op(&self, op: SetOp) -> &'static str {
        op.name()
    }
    fn string_agg(&self, x: &str, separator: &str, order: &str) -> String {
        format!("string_agg({x}, {separator} order by {order})")
    }

    /// Whether an aggregate function accepts any `nulls first` and `nulls last` in its order.
    /// If not, it has to accept those that put NULLs where the smallest values are
    fn places_nulls_in_aggregates(&self) -> bool {
        true
    }

    /// Whether `group by f(a)` allows `f(a)` in `having` and inside other expressions. If not, it needs `unnest` and `struct`
    fn finds_keys_in_expressions(&self) -> bool {
        true
    }

    /// Whether it has `qualify`
    fn has_qualify(&self) -> bool {
        false
    }

    /// A column of a union that is only NULL
    fn null(&self, _: Type) -> String {
        "null".into()
    }

    /// Whether it has this type
    fn supports(&self, _: Type) -> bool {
        true
    }

    /// The type to convert to in a `cast`
    fn cast_type(&self, ty: Type) -> &'static str;

    /// The type of a column of a table that is created from a file
    fn column_type(&self, ty: Type, digits: Option<(u32, u32)>) -> String {
        match (ty, digits) {
            (Type::Bool, _) => "boolean".into(),
            (Type::Decimal, Some((all, places))) => {
                let name = self.cast_type(ty);
                format!("{}({all}, {places})", name.split('(').next().unwrap_or(name))
            }
            _ => self.cast_type(ty).into(),
        }
    }

    /// A text from a file. The commands of some databases change line breaks inside a string, so they are written as numbers
    fn text_value(&self, s: &str) -> String {
        let mut parts = vec![];
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                parts.push("chr(10)".to_string());
            }
            for (i, part) in line.split('\r').enumerate() {
                if i > 0 {
                    parts.push("chr(13)".into());
                }
                if !part.is_empty() {
                    parts.push(self.string(part));
                }
            }
        }
        if parts.is_empty() { self.string("") } else { parts.join(" || ") }
    }

    /// What to read in `from` to get rows of constants. The columns are names and types
    fn values(&self, columns: &[(String, String)], rows: &[String], name: &str) -> String {
        let names: Vec<_> = columns.iter().map(|c| c.0.as_str()).collect();
        let rows: Vec<_> = rows.iter().map(|r| format!("  ({r})")).collect();
        format!("(values\n{}\n) as {name} ({})", rows.join(",\n"), names.join(", "))
    }

    /// Whether the whole text matches a regular expression
    fn matches(&self, x: &str, pattern: &str) -> String;

    /// Converts a text that has the right form. A date that does not exist must give NULL, not an error
    fn convert_text(&self, x: &str, to: Type) -> String;

    /// Writes a date as `YYYY-MM-DD`
    fn date_text(&self, x: &str) -> String {
        format!("cast({x} as {})", self.cast_type(Type::Text))
    }

    /// A conversion with the same result in every dialect
    fn cast(&self, x: &str, from: Type, to: Type) -> String {
        match (from, to) {
            (Type::Text, _) => {
                let mut form = self.matches(x, &text_form(to));
                if to == Type::Date {
                    form += &format!(" and {x} not like '0000%'");
                }
                format!("case when {form} then {} end", self.convert_text(x, to))
            }
            (Type::Date, Type::Text) => self.date_text(x),
            _ => format!("cast({x} as {})", self.cast_type(to)),
        }
    }

    /// The type that makes divisions and avg floating point. None if they are floating point without a cast
    fn float_type(&self) -> Option<&'static str>;

    /// If `avg` of decimals rounds the result, a type with more decimal places to convert them to first
    fn wide_average(&self) -> Option<&'static str> {
        None
    }

    /// Rounds a decimal half away from zero
    fn round(&self, x: &str, places: i64) -> String {
        format!("round({x}, {places})")
    }

    /// If combining decimals can silently drop decimal places, a type with this number of places that has room for all of them.
    /// See `digits`
    fn wide_decimal(&self, _places: u32) -> Option<String> {
        None
    }

    /// Functions to use where min / max do not accept bool
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        None
    }

    /// The number of decimal places to which the product of two decimals may be rounded. None if it is exact
    fn product_scale(&self) -> Option<u32> {
        None
    }

    /// The number of decimal places allowed in a decimal constant
    fn max_scale(&self) -> u32 {
        18
    }

    /// The maximum length of a table name in bytes. Dialects that silently cut longer names could give two models the same name
    fn max_name(&self) -> usize {
        usize::MAX
    }

    /// A statement that saves the result of a SELECT as a table, replacing an existing one
    fn create_table(&self, name: &str, select: &str) -> String {
        format!("create or replace table {name} as\n{select};\n")
    }

    /// SQL that returns rows if a column does not have the declared type. `table` is the name of the table, `from` is how the SQL refers to it,
    /// `digits` is the declared number of digits and decimal places of a decimal
    fn type_test(&self, table: &[String], from: &str, column: &str, ty: Type, digits: Option<(u32, u32)>) -> String;
}

/// The available dialects. The first one is the default
pub const ALL: [&dyn Dialect; 4] = [&DuckDb, &Postgres, &BigQuery, &Snowflake];

/// The names of the dialects, to show to people
pub fn names() -> String {
    ALL.map(|d| d.name()).join(" / ")
}

pub fn find(name: &str) -> Option<&'static dyn Dialect> {
    ALL.into_iter().find(|d| d.name() == name)
}

/// Words that need quotes as names in at least one dialect. Quoting them in the other dialects does no harm
const RESERVED: &str = " unique trailing to summarize some returning primary placing pivot_wider pivot array variadic initially default \
unpivot desc null analyse column fetch pivot_longer both collate constraint do foreign create cast describe check leading asymmetric \
asc for deferrable symmetric references only show analyze into lambda tuple unpack tablesample verbose struct similar semi overlaps \
positional collation map isnull try_cast authorization glob generated asof freeze notnull columns at binary concurrently anti xmltable \
xmlnamespaces xmlforest xmlexists trim xmlparse xmlconcat timestamp substring setof row time precision position bit overlay xmlelement \
out numeric interval nullif grouping_id values integer nchar struct national varchar grouping treat int char inout decimal dec \
xmlserialize xmlattributes float xmlpi character real none extract bigint smallint xmlroot boolean coalesce user current_date \
current_time current_timestamp localtime localtimestamp current_user session_user current_role current_schema current_catalog date text \
table system_user merge_action json json_array json_object json_scalar json_serialize json_table json_query json_value json_exists normalize \
greatest least \
assert_rows_modified contains cube current define enum escape exclude following groups hash if ignore lookup merge new no nulls of \
partition preceding proto range recursive respect rollup rows set unbounded unnest within \
account alter connect connection database delete drop grant gscluster increment insert issue minus organization raise regexp revoke \
rlike sample schema start trigger update view whenever ";

fn needs_quote(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || RESERVED.split(' ').any(|w| w == lower)
}

fn one_of(names: &[&str]) -> String {
    names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")
}

/// The texts that can be converted. The evaluator has the same rules
fn text_form(to: Type) -> String {
    match to {
        Type::Int => "-?[0-9]{1,18}".into(),
        Type::Decimal => format!("-?[0-9]{{1,18}}([.][0-9]{{1,{CAST_SCALE}}})?"),
        Type::Date => "[0-9]{4}-[0-9]{2}-[0-9]{2}".into(),
        _ => unreachable!("checked when resolving"),
    }
}
