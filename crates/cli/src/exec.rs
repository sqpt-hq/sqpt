//! `run` and `show`: check the assumptions of the proofs on the real data, and then run on the database

use crate::duckdb::{self, DuckDb};
use crate::postgres::Postgres;
use crate::render;
use crate::report::GOOD;
use crate::session::{Database, Existing, Row};
use crate::{ERROR, UNPROVEN};
use serde_json::Value;
use sqpt_core::NAME;
use sqpt_core::dialect::Dialect;
use sqpt_core::emit::{Emitter, SourceTest};
use sqpt_core::ir::*;
use sqpt_syntax::{Diagnostic, SourceFile, Span};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::time::{Duration, Instant};

/// The number of rows shown as examples of a violation
const EXAMPLES: usize = 5;
/// The number of rows shown by `show`
const ROWS: usize = 20;
/// The maximum length of a shown value
const VALUE: usize = 60;

pub enum Failure {
    /// The real data does not match a declaration or contract
    Violated,
    Error(String),
    /// An error while committing the changes
    Commit(String),
}

impl From<String> for Failure {
    fn from(e: String) -> Failure {
        Failure::Error(e)
    }
}

fn exit_code(r: Result<(), Failure>, unchanged: &str) -> u8 {
    let code = match r {
        Err(Failure::Commit(e)) => {
            eprintln!("error: cannot tell whether the changes were committed. Check the views and tables\n{e}");
            return ERROR;
        }
        Ok(()) => return 0,
        Err(Failure::Violated) => UNPROVEN,
        Err(Failure::Error(e)) => {
            eprintln!("error: {e}");
            ERROR
        }
    };
    eprintln!("{unchanged}");
    code
}

/// Opens a database, read-only or not
type Open = fn(&OsStr, bool) -> Result<Box<dyn Database>, String>;

/// A database that sqpt can connect to
struct Connector {
    /// The name of its dialect
    dialect: &'static str,
    open: Open,
    /// What people should know before they run the generated SQL
    sql_note: Option<fn() -> String>,
}

/// To support another database, implement `Database` and add it here
const CONNECTORS: [Connector; 2] = [
    Connector {
        dialect: "duckdb",
        open: |database, readonly| Ok(Box::new(DuckDb::open(database, readonly)?)),
        sql_note: Some(duckdb::optimizer_note),
    },
    Connector {
        dialect: "postgres",
        open: |database, readonly| Ok(Box::new(Postgres::open(database, readonly)?)),
        sql_note: None,
    },
];

fn connector(d: &dyn Dialect) -> Result<&'static Connector, String> {
    CONNECTORS.iter().find(|c| c.dialect == d.name()).ok_or_else(|| {
        format!(
            "`run` and `show` do not support {} yet, only {}",
            d.name(),
            supported().join(" and ")
        )
    })
}

/// The dialects that `run` and `show` support
pub fn supported() -> [&'static str; CONNECTORS.len()] {
    CONNECTORS.map(|c| c.dialect)
}

pub fn sql_note(d: &dyn Dialect) -> Option<String> {
    connector(d).ok()?.sql_note.map(|note| note())
}

/// Finds mistakes that are clear before connecting. The message leaves out the connection, because it may contain a password
pub fn check_database(d: &dyn Dialect, database: &OsStr) -> Result<(), String> {
    let postgres = database.to_str().is_some_and(|s| s.starts_with("postgres") && s.contains("://"));
    if connector(d)?.dialect == "duckdb" && postgres {
        return Err("--database is a PostgreSQL connection, so add `--dialect postgres`".into());
    }
    Ok(())
}

fn open(d: &dyn Dialect, database: &OsStr, readonly: bool) -> Result<Box<dyn Database>, String> {
    (connector(d)?.open)(database, readonly)
}

/// Creates the views and tables. If anything fails, nothing changes
/// `verify` also checks the proven contracts on the real data. `combine` checks single rows of a source in one query
pub fn run(sql: &Emitter, database: &OsStr, verify: bool, combine: bool, files: &[SourceFile]) -> u8 {
    exit_code(create(sql, database, verify, combine, files), "the database was not changed")
}

/// Shows the result of a model. Opens the database read-only
pub fn show(sql: &Emitter, model: RelId, database: &OsStr, combine: bool, files: &[SourceFile]) -> u8 {
    exit_code(show_rows(sql, model, database, combine, files), "no result is shown")
}

pub fn models(p: &Program) -> impl Iterator<Item = RelId> {
    (0..p.rels.len()).filter(|r| matches!(p.rels[*r].kind, RelKind::Model { .. }))
}

/// What `run` creates: the tables of files, and then the models that can read them
fn created(p: &Program) -> impl Iterator<Item = RelId> {
    (0..p.rels.len()).filter(|r| p.rels[*r].csv().is_some()).chain(models(p))
}

fn create(sql: &Emitter, database: &OsStr, verify: bool, combine: bool, files: &[SourceFile]) -> Result<(), Failure> {
    let p = sql.p;
    let start = Instant::now();
    let mut db = open(sql.d, database, false)?;
    db.begin()?;
    same_name(p, sql.schema.unwrap_or(&db.default_schema()?))?;
    let sources: Vec<RelId> = (0..p.rels.len()).filter(|r| p.rels[*r].is_source()).collect();
    check_sources(&mut *db, sql, &sources, combine, files)?;
    let old = existing(&mut *db, sql)?;
    println!("creating in {}:", db.place()?);
    db.drop_outdated(sql, &old)?;
    let shown = |r: RelId| format!("{} {}", label(kind(p, r)), sql.physical(r));
    let width = created(p).map(|r| render::width(&shown(r))).max().unwrap_or(0);
    for r in created(p) {
        let start = Instant::now();
        let (kind, name) = (kind(p, r), sql.physical(r));
        let failed = |e| format!("cannot create {} {name}\n{e}", label(kind));
        db.execute(&db.create_sql(sql, r)).map_err(failed)?;
        db.execute(&format!("comment on {kind} {name} is '{}'", mark())).map_err(failed)?;
        let shown = shown(r);
        let space = " ".repeat(width - render::width(&shown));
        println!("  {shown}{space}  {:>8}", time(start.elapsed()));
    }
    let tested_from = Instant::now();
    let tested = check_contracts(&mut *db, sql, true, files)?;
    if tested > 0 {
        let time = time(tested_from.elapsed());
        println!("{GOOD} `tested` contracts that hold on the real data: {tested} ({time})");
    }
    // The proofs rely on the `tested` contracts, so this comes after them
    if verify {
        let start = Instant::now();
        let proven = check_contracts(&mut *db, sql, false, files)?;
        let time = time(start.elapsed());
        println!("{GOOD} proven contracts that also hold on the real data: {proven} ({time})");
    }
    db.execute("commit").map_err(Failure::Commit)?;
    println!("saved the changes. Total time: {}", time(start.elapsed()));
    if let Some(note) = db.note() {
        eprintln!("{note}");
    }
    Ok(())
}

/// Checks the `tested` contracts, or the proven ones, on the created models. Returns how many it checked
fn check_contracts(db: &mut dyn Database, sql: &Emitter, tested: bool, files: &[SourceFile]) -> Result<usize, Failure> {
    let (mut violated, mut n) = (false, 0);
    for t in models(sql.p).flat_map(|r| sql.claim_tests(r, tested)) {
        n += 1;
        let rows = violations(db, &t.sql).map_err(|e| format!("{}: cannot check the contract `{}`\n{e}", t.owner, t.text))?;
        if !rows.is_empty() {
            violated = true;
            let proven = if tested { "" } else { "proven " };
            let message = format!("the data in {} does not satisfy the {proven}contract `{}`", t.owner, t.text);
            report(files, t.span, &message, &rows);
        }
    }
    if violated && !tested {
        eprintln!(
            "note: a proven contract should always hold. This is a bug in {NAME} or {}, or a source gives different data each time it is read",
            sql.d.name()
        );
    }
    if violated { Err(Failure::Violated) } else { Ok(n) }
}

/// A time to show to people
fn time(t: Duration) -> String {
    // Rounded first, so that 59.99 seconds are a minute
    let tenths = (t.as_secs_f64() * 10.0).round() as u64;
    match tenths {
        0..100 => format!("{:.2} s", t.as_secs_f64()),
        100..600 => format!("{:.1} s", t.as_secs_f64()),
        _ => {
            let seconds = t.as_secs_f64().round() as u64;
            format!("{} min {} s", seconds / 60, seconds % 60)
        }
    }
}

/// What to create, as the SQL keyword
fn kind(p: &Program, r: RelId) -> &'static str {
    if p.rels[r].is_created_as_table() { "table" } else { "view" }
}

fn label(kind: &str) -> &'static str {
    match kind {
        "table" => "table",
        "view" => "view",
        _ => "object",
    }
}

fn show_rows(sql: &Emitter, model: RelId, database: &OsStr, combine: bool, files: &[SourceFile]) -> Result<(), Failure> {
    let p = sql.p;
    let mut db = open(sql.d, database, true)?;
    db.begin()?;
    let upstream = p.upstream(model);
    let sources: Vec<RelId> = upstream.iter().copied().filter(|r| p.rels[*r].is_source()).collect();
    check_sources(&mut *db, sql, &sources, combine, files)?;
    let name = &p.rels[model].name;
    let mut rows = db
        .select(&sql.calculation_sql(model), ROWS + 1)
        .map_err(|e| format!("cannot calculate {name}\n{e}"))?;
    let more = rows.len() > ROWS;
    rows.truncate(ROWS);
    let header: Vec<_> = p.rels[model].cols.iter().map(|c| c.name.as_str()).collect();
    println!("{name}\n{}", render::table(&header, &cells(&rows)));
    if more {
        println!("  only the first {ROWS} rows are shown");
    }
    Ok(())
}

/// Compares the declarations of the sources, which the proofs assume, with the real data
fn check_sources(db: &mut dyn Database, sql: &Emitter, sources: &[RelId], combine: bool, files: &[SourceFile]) -> Result<(), Failure> {
    let start = Instant::now();
    let (mut violated, mut n) = (false, 0);
    for &r in sources {
        let rel = &sql.p.rels[r];
        let mut types_ok = true;
        // The type checks come first. If a type is wrong, the other checks may not even run
        // The tables of files do not exist yet, so the tests use the values instead
        let inline = Emitter { schema: None, ..*sql };
        let mut tests = inline.source_tests(r);
        for t in &mut tests {
            let files: Vec<_> = [r].into_iter().chain(t.other.filter(|x| *x != r)).collect();
            t.sql.insert_str(0, &inline.with_files(&files));
        }
        let combined = inline.combined_source_test(r, &tests).filter(|_| combine);
        let combined = combined.map(|s| inline.with_files(&[r]) + &s);
        // The names of the tests that the combined query found to pass
        let mut passed: Option<HashSet<&str>> = None;
        for t in &tests {
            if !t.is_type && !types_ok {
                break;
            }
            n += 1;
            if let Some(all) = &combined
                && t.violated.is_some()
            {
                if passed.is_none() {
                    passed = Some(
                        passing(db, all, &tests)
                            .map_err(|e| format!("source {}: cannot check the `not null` and `check` declarations\n{e}", rel.name))?,
                    );
                }
                if passed.as_ref().is_some_and(|p| p.contains(t.name.as_str())) {
                    continue;
                }
                // Read the table again only to show the rows
            }
            let rows =
                violations(db, &t.sql).map_err(|e| format!("source {}: cannot check the declaration `{}`\n{e}", rel.name, t.text))?;
            if !rows.is_empty() {
                violated = true;
                types_ok &= !t.is_type;
                report(
                    files,
                    rel.span,
                    &format!(
                        "the data in {} does not match the declaration in source {}: `{}`",
                        rel.csv().map_or_else(|| sql.physical(r), |f| f.path.clone()),
                        rel.name,
                        t.text
                    ),
                    &rows,
                );
            }
        }
    }
    if violated {
        return Err(Failure::Violated);
    }
    // `check` already compared the files
    if n > 0 {
        let time = time(start.elapsed());
        println!("{GOOD} `source` declarations that match the real data: {n} ({time})");
    }
    Ok(())
}

/// Runs the combined query and returns the names of the tests that pass
fn passing<'a>(db: &mut dyn Database, combined: &str, tests: &'a [SourceTest]) -> Result<HashSet<&'a str>, String> {
    let rows = db.select(combined, 1)?;
    let names = tests.iter().filter(|t| t.violated.is_some()).map(|t| t.name.as_str());
    Ok(match rows.first() {
        None => names.collect(),
        Some(counts) => names
            .zip(counts.values())
            .filter(|(_, n)| n.as_str() == Some("0"))
            .map(|(name, _)| name)
            .collect(),
    })
}

/// Examples of a violation, and one more row to know whether there are others
fn violations(db: &mut dyn Database, sql: &str) -> Result<Vec<Row>, String> {
    db.select(sql, EXAMPLES + 1)
}

fn cells(rows: &[Row]) -> Vec<Vec<String>> {
    let cell = |v: &Value| match v {
        Value::String(s) => {
            let s: String = s
                .chars()
                .flat_map(|c| if c.is_control() { c.escape_default().collect() } else { vec![c] })
                .collect();
            match s.char_indices().nth(VALUE) {
                Some((i, _)) => s[..i].to_string() + "…",
                None => s,
            }
        }
        Value::Null => "NULL".into(),
        v => v.to_string(),
    };
    rows.iter().map(|r| r.values().map(cell).collect()).collect()
}

fn report(files: &[SourceFile], span: Span, message: &str, rows: &[Row]) {
    let mut d = Diagnostic::new(span, message);
    d.notes = vec!["examples of rows that do not match are shown below".into()];
    let shown = &rows[..rows.len().min(EXAMPLES)];
    let header: Vec<_> = rows[0].keys().map(String::as_str).collect();
    eprintln!(
        "{}{}",
        render::diagnostic("violated", files, &d),
        render::table(&header, &cells(shown))
    );
    if rows.len() > EXAMPLES {
        eprintln!("  there are more");
    }
    eprintln!();
}

/// The comment put on the views and tables that sqpt created
fn mark() -> String {
    format!("generated by {NAME}; do not edit")
}

/// What already exists with the same names. Fails if sqpt did not create it
fn existing(db: &mut dyn Database, sql: &Emitter) -> Result<Vec<Existing>, String> {
    let mut out = vec![];
    for r in created(sql.p) {
        let found = db.existing(sql, r)?;
        if let Some(other) = found.iter().find(|e| e.comment.as_deref() != Some(&mark())) {
            return Err(format!(
                "{} {} already exists and was not created by {NAME} run, so it is not replaced. If you want to replace it, drop it first",
                label(&other.kind),
                sql.physical(r)
            ));
        }
        out.extend(found);
    }
    Ok(out)
}

/// Checks that no model would be created in the place of the table of a source
fn same_name(p: &Program, schema: &str) -> Result<(), String> {
    let schema = schema.rsplit('.').next().unwrap_or(schema);
    for rel in &p.rels {
        let RelKind::Source { table, .. } = &rel.kind else { continue };
        let Some((name, parents)) = table.split_last() else { continue };
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        // A table without a schema is assumed to be in the output schema
        if parents.last().is_some_and(|s| !same(s, schema)) {
            continue;
        }
        if let Some(m) = created(p).find(|m| same(&p.rels[*m].sql_name(), name)) {
            return Err(format!(
                "the output of {} would have the same name as the table of source {}, {}. Rename one of them, or choose another schema with --schema",
                p.rels[m].name,
                rel.name,
                table.join(".")
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (ms, text) in [
            (4, "0.00 s"),
            (812, "0.81 s"),
            (9_940, "9.94 s"),
            (9_999, "10.0 s"),
            (59_900, "59.9 s"),
            (59_990, "1 min 0 s"),
            (125_400, "2 min 5 s"),
        ] {
            assert_eq!(time(Duration::from_millis(ms)), text);
        }
    }
}
