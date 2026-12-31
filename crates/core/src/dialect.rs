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
//! To add a dialect, implement `Dialect` and add it to `ALL`.

use crate::eval::CAST_SCALE;
use crate::ir::*;
use sqpt_syntax::ast::{BinOp, Type};
use sqpt_syntax::{Dec, Diagnostic};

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

    /// How to write the `union` that removes duplicates
    fn union_distinct(&self) -> &'static str {
        "union"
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

    /// SQL that returns rows if a column does not have the declared type. `table` is the name of the table, `from` is how the SQL refers to it
    fn type_test(&self, table: &[String], from: &str, column: &str, ty: Type) -> String;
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
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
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
        }
        format!("select pg_typeof({c})::text as actual_type, {c} as actual_value from {from} where not ({ok}) limit 1")
    }
}

pub struct BigQuery;

impl Dialect for BigQuery {
    fn union_distinct(&self) -> &'static str {
        "union distinct"
    }
    fn name(&self) -> &'static str {
        "bigquery"
    }
    fn verified(&self) -> bool {
        false
    }
    fn supports(&self, ty: Type) -> bool {
        !matches!(ty, Type::Timestamp | Type::TimestampTz)
    }
    /// References inside a view need the dataset name
    fn requires_schema(&self) -> bool {
        true
    }
    fn ident(&self, name: &str) -> String {
        // Table names are case-sensitive, so keep them as they are
        if needs_quote(name) { format!("`{name}`") } else { name.into() }
    }
    fn string(&self, s: &str) -> String {
        let s = s
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        format!("'{s}'")
    }
    /// `1.5` would be floating point
    fn decimal(&self, v: Dec) -> String {
        format!("numeric '{v}'")
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "int64",
            Type::Decimal => "numeric",
            Type::Text => "string",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("regexp_contains({x}, r'^({pattern})$')")
    }
    fn convert_text(&self, x: &str, to: Type) -> String {
        format!("safe_cast({x} as {})", self.cast_type(to))
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("float64")
    }
    /// NUMERIC has at most 9 decimal places
    fn product_scale(&self) -> Option<u32> {
        Some(9)
    }
    fn max_scale(&self) -> u32 {
        9
    }
    fn type_test(&self, table: &[String], _: &str, c: &str, ty: Type) -> String {
        let like = match ty {
            Type::Int => "INT64",
            Type::Decimal => "NUMERIC%",
            Type::Text => "STRING%",
            Type::Date => "DATE",
            Type::Timestamp | Type::TimestampTz => unreachable!("not supported"),
            Type::Bool => "BOOL",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        let (name, dataset) = table.split_last().expect("at least one name");
        let dataset: String = dataset.iter().map(|p| self.ident(p) + ".").collect();
        format!(
            "select data_type as actual_type from {dataset}INFORMATION_SCHEMA.COLUMNS where table_name = {} and lower(column_name) = {} and data_type not like '{like}'",
            self.string(name),
            self.string(c.trim_matches('`'))
        )
    }
}

pub struct Snowflake;

impl Dialect for Snowflake {
    fn name(&self) -> &'static str {
        "snowflake"
    }
    fn verified(&self) -> bool {
        false
    }
    fn supports(&self, ty: Type) -> bool {
        !matches!(ty, Type::Timestamp | Type::TimestampTz)
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("public")
    }
    /// Unquoted names become upper case, so quoted names use upper case too
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) {
            format!("\"{}\"", name.to_ascii_uppercase())
        } else {
            name.into()
        }
    }
    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "number(38, 0)",
            Type::Decimal => "number(38, 9)",
            Type::Text => "varchar",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    /// Always compares the whole text
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("regexp_like({x}, '{pattern}')")
    }
    /// The date formats that a plain cast accepts depend on the session
    fn convert_text(&self, x: &str, to: Type) -> String {
        if to == Type::Date {
            format!("try_to_date({x}, 'YYYY-MM-DD')")
        } else {
            format!("try_cast({x} as {})", self.cast_type(to))
        }
    }
    fn date_text(&self, x: &str) -> String {
        format!("to_varchar({x}, 'YYYY-MM-DD')")
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("double")
    }
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        Some(("booland_agg", "boolor_agg"))
    }
    /// A product has the sum of both scales or 12 decimal places, whichever is smaller (or the larger scale, if one is over 12)
    fn product_scale(&self) -> Option<u32> {
        Some(12)
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
        let like = match ty {
            Type::Int => "NUMBER(%,0)%",
            Type::Decimal => "NUMBER(%",
            Type::Text => "VARCHAR%",
            Type::Date => "DATE%",
            Type::Timestamp | Type::TimestampTz => unreachable!("not supported"),
            Type::Bool => "BOOLEAN%",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        format!(
            "select system$typeof({c}) as actual_type from {from} where {c} is not null and system$typeof({c}) not like '{like}' limit 1"
        )
    }
}

/// Whether this dialect can express SQL with the same meaning as the proofs
pub fn check(p: &Program, d: &dyn Dialect, schema: Option<&str>) -> Vec<Diagnostic> {
    let mut errors = vec![];
    let target = schema.or(d.default_schema());
    for rel in &p.rels {
        let mut exprs: Vec<&Expr> = vec![];
        for c in &rel.claims {
            for e in &c.kind.conditions() {
                errors.extend(problems(e, d).into_iter().map(|m| Diagnostic::new(c.span, m)));
            }
        }
        if matches!(rel.kind, RelKind::Model { .. }) && rel.sql_name().len() > d.max_name() {
            errors.push(Diagnostic::new(
                rel.span,
                format!(
                    "model `{}`: {} names can have at most {} bytes",
                    rel.sql_name(),
                    d.name(),
                    d.max_name()
                ),
            ));
        }
        match &rel.kind {
            RelKind::Source { table, checks, .. } => {
                for c in rel.cols.iter().filter(|c| !d.supports(c.ty)) {
                    let m = format!("column `{}` of source `{}`: {}", c.name, rel.name, type_error(d, c.ty));
                    errors.push(Diagnostic::new(rel.span, m));
                }
                for m in checks.iter().flat_map(|e| problems(e, d)) {
                    errors.push(Diagnostic::new(rel.span, format!("check of source `{}`: {m}", rel.name)));
                }
                if d.requires_schema() && table.len() < 2 {
                    errors.push(
                        Diagnostic::new(
                            rel.span,
                            format!("{} needs a dataset name for the table of source `{}`", d.name(), rel.name),
                        )
                        .note("write `source name from dataset.table (...)`"),
                    );
                }
                let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
                if let [.., s, t] = &table[..]
                    && target.is_some_and(|x| same(x, s))
                    && let Some(m) = p
                        .rels
                        .iter()
                        .find(|m| matches!(m.kind, RelKind::Model { .. }) && same(&m.sql_name(), t))
                {
                    errors.push(Diagnostic::new(
                        m.span,
                        format!(
                            "the output of model `{}` would have the same name as the table of source `{}`, {s}.{t}",
                            m.name, rel.name
                        ),
                    ));
                }
            }
            _ => {
                // For a union, the SELECTs in it are checked instead
                let Some(query) = rel.query() else { continue };
                exprs.extend(query.tables.iter().filter_map(|t| t.on.as_ref()));
                exprs.extend(query.items.iter().chain(&query.where_).chain(&query.group_by).chain(&query.having));
                for e in exprs {
                    for m in problems(e, d) {
                        errors.push(Diagnostic::new(rel.span, format!("`{}`, `{}`: {m}", rel.name, p.show(query, e))));
                    }
                }
            }
        }
    }
    errors
}

fn scale_error(d: &dyn Dialect) -> String {
    format!(
        "{} decimals have at most {} decimal places, so this constant cannot be represented exactly",
        d.name(),
        d.max_scale()
    )
}

fn type_error(d: &dyn Dialect, ty: Type) -> String {
    format!("the type {} is not supported for {} yet", ty.name(), d.name())
}

fn problems(e: &Expr, d: &dyn Dialect) -> Vec<String> {
    let mut v: Vec<String> = e.children().into_iter().flat_map(|c| problems(c, d)).collect();
    match e {
        Expr::Num { value, .. } if value.scale() > d.max_scale() => v.push(scale_error(d)),
        Expr::Trunc(..) | Expr::Today(_) | Expr::AddDays(..) | Expr::AddMonths(..) | Expr::StartOfDay(..)
            if !d.supports(Type::Timestamp) =>
        {
            let what = match e {
                Expr::Trunc(..) => "`date_trunc`",
                Expr::Today(_) => "`today`",
                Expr::StartOfDay(..) => "`start_of_day`",
                Expr::AddMonths(..) => "`interval`",
                _ => "adding days to a date",
            };
            v.push(format!("{what} is not supported for {} yet", d.name()));
        }
        Expr::Timestamp(_) if !d.supports(Type::Timestamp) => v.push(type_error(d, Type::Timestamp)),
        Expr::TimestampTz(_) if !d.supports(Type::TimestampTz) => v.push(type_error(d, Type::TimestampTz)),
        _ => {}
    }
    v
}

/// Places where the results may differ in this dialect even though the contracts hold
pub fn warnings(p: &Program, d: &dyn Dialect) -> Vec<Diagnostic> {
    let Some(scale) = d.product_scale() else { return vec![] };
    let mut out = vec![];
    for rel in &p.rels {
        let Some(q) = rel.query() else { continue };
        let ty = p.query_col_ty(q);
        let rounds = |e: &&Expr| rounded_product(e, &ty);
        let mut places: Vec<String> = q
            .items
            .iter()
            .zip(&rel.cols)
            .filter(|(e, _)| rounds(e))
            .map(|(_, c)| format!("the values of column `{}`", c.name))
            .collect();
        let conditions = q
            .tables
            .iter()
            .filter_map(|t| t.on.as_ref())
            .chain(&q.where_)
            .chain(&q.group_by)
            .chain(&q.having);
        places.extend(conditions.filter(rounds).map(|e| format!("the rows decided by `{}`", p.show(q, e))));
        if !places.is_empty() {
            out.push(
                Diagnostic::new(
                    rel.span,
                    format!("on {}, some results of `{}` may change: {}", d.name(), rel.name, places.join(", ")),
                )
                .note(format!("the product of two decimals may be rounded to {scale} decimal places"))
                .note("proven contracts still hold, because the proofs take this rounding into account"),
            );
        }
    }
    out
}

/// Whether it contains a product of two decimals
fn rounded_product(e: &Expr, ty: &impl Fn(usize, usize) -> Type) -> bool {
    let decimal = |x: &Expr| x.ty(ty) == Some(Type::Decimal);
    matches!(e, Expr::Bin(BinOp::Mul, a, b) if decimal(a) && decimal(b)) || e.children().into_iter().any(|c| rounded_product(c, ty))
}
