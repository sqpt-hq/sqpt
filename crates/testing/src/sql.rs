//! Creating tables and inserting data, for any database.

use sqpt_core::emit::Emitter;
use sqpt_core::eval::{Db, Value};
use sqpt_core::ir::*;
use sqpt_syntax::ast::Type;
use sqpt_syntax::time::format_timestamp;

/// Uses the time of the evaluator as the current time
pub fn at_fixed_time(sql: &str) -> String {
    let now = format_timestamp(sqpt_core::eval::NOW);
    sql.replace("now()", &format!("timestamptz '{now}+00:00'"))
}

/// A column as text. The text of a point in time depends on the connection, so show it in UTC
pub fn shown(e: &Emitter, c: &Col) -> String {
    let name = e.d.ident(&c.name);
    let zone = if c.ty == Type::TimestampTz { " at time zone 'UTC'" } else { "" };
    format!("({name}{zone})::varchar")
}

fn is_source(rel: &Rel) -> bool {
    matches!(rel.kind, RelKind::Source { .. })
}

/// Creates the tables of the sources, and the views and tables of the models
pub fn create_tables(e: &Emitter) -> String {
    let mut sql = String::new();
    for (r, rel) in e.p.rels.iter().enumerate() {
        if is_source(rel) {
            let cols: Vec<_> = rel
                .cols
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let ty = match c.ty {
                        Type::Int => "integer",
                        // Not always the same, so that DuckDB has to find a common type
                        Type::Decimal if i % 2 == 0 => "decimal(12, 3)",
                        Type::Decimal => "decimal(15, 5)",
                        Type::Text => "varchar",
                        Type::Date => "date",
                        Type::Timestamp => "timestamp",
                        Type::TimestampTz => "timestamptz",
                        _ => "boolean",
                    };
                    format!("{} {ty}", e.d.ident(&c.name))
                })
                .collect();
            sql += &format!(
                "drop table if exists {0} cascade; create table {0} ({1});\n",
                e.physical(r),
                cols.join(", ")
            );
        }
    }
    sql + &create_models(e)
}

/// Creates the views and tables of the models again
fn create_models(e: &Emitter) -> String {
    let mut sql = String::new();
    let models: Vec<_> = (0..e.p.rels.len())
        .filter(|r| matches!(e.p.rels[*r].kind, RelKind::Model { .. }))
        .collect();
    // PostgreSQL cannot drop a table that a view reads, so drop everything first
    for r in &models {
        let (kind, name) = (if e.p.rels[*r].is_materialized() { "table" } else { "view" }, e.physical(*r));
        sql += &format!("drop {kind} if exists {name} cascade;\n");
    }
    for r in &models {
        sql += &e.create_sql(*r);
    }
    sql
}

/// Replaces the rows of the sources
pub fn insert_rows(e: &Emitter, db: &Db) -> String {
    let literal = |v: &Value| match v {
        Value::Null => "null".into(),
        Value::Num(d) => d.to_string(),
        Value::Text(s) => e.d.string(s),
        Value::Date(s) => format!("date '{s}'"),
        Value::Timestamp(t) => format!("timestamp '{}'", format_timestamp(*t)),
        Value::TimestampTz(t) => format!("timestamptz '{}+00:00'", format_timestamp(*t)),
        Value::Bool(b) => b.to_string(),
        Value::Float(_) => unreachable!("a source has no float"),
    };
    let mut sql = String::new();
    for (r, _) in e.p.rels.iter().enumerate().filter(|(_, rel)| is_source(rel)) {
        let t = e.physical(r);
        sql += &format!("delete from {t};");
        let rows = db[r].as_ref().unwrap();
        if !rows.is_empty() {
            let v: Vec<_> = rows
                .iter()
                .map(|r| format!("({})", r.iter().map(literal).collect::<Vec<_>>().join(", ")))
                .collect();
            sql += &format!("insert into {t} values {};", v.join(", "));
        }
    }
    // Tables keep the data from when they were created, so create them again
    if e.p.rels.iter().any(Rel::is_materialized) {
        sql += &format!("\n{}", create_models(e));
    }
    sql
}

/// For each table, the model that owns it (itself unless it is a CTE)
pub fn owners(p: &Program) -> Vec<RelId> {
    let mut owner: Vec<RelId> = (0..p.rels.len()).collect();
    for (r, rel) in p.rels.iter().enumerate() {
        if let RelKind::Model { ctes, .. } = &rel.kind {
            ctes.iter().for_each(|c| owner[*c] = r);
        }
    }
    owner
}
