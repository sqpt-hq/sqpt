//! `run` と `show`: 証明の前提を実際のデータで確かめてから、データベースで実行する

use crate::duckdb::DuckDb;
use crate::postgres::Postgres;
use crate::render;
use crate::session::{Database, Existing, Row};
use crate::{ERROR, UNPROVEN};
use serde_json::Value;
use sqpt_core::NAME;
use sqpt_core::dialect::Dialect;
use sqpt_core::emit::Emitter;
use sqpt_core::ir::*;
use sqpt_syntax::{Diagnostic, SourceFile, Span};
use std::ffi::OsStr;

/// 違反の例として表示する行数
const EXAMPLES: usize = 5;
/// `show` で表示する行数
const ROWS: usize = 20;
/// 表示する値の長さ
const VALUE: usize = 60;

pub enum Failure {
    /// 実際のデータが、宣言や契約と合わない
    Violated,
    Error(String),
    /// 変更を確定するときのエラー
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

fn open(d: &dyn Dialect, database: &OsStr, readonly: bool) -> Result<Box<dyn Database>, String> {
    Ok(match d.name() {
        "postgres" => Box::new(Postgres::open(database, readonly)?),
        _ => Box::new(DuckDb::open(database, readonly)?),
    })
}

/// `run` と `show` が使える方言か
pub fn supports(d: &dyn Dialect) -> bool {
    matches!(d.name(), "duckdb" | "postgres")
}

/// ビューとテーブルを作る。途中で失敗したら、何も変えない
pub fn run(sql: &Emitter, database: &OsStr, files: &[SourceFile]) -> u8 {
    exit_code(create(sql, database, files), "the database was not changed")
}

/// モデルの結果を表示する。データベースは読み取り専用で開く
pub fn show(p: &Program, d: &dyn Dialect, model: RelId, database: &OsStr, files: &[SourceFile]) -> u8 {
    let sql = Emitter { p, d, schema: None };
    exit_code(show_rows(&sql, model, database, files), "no result is shown")
}

pub fn models(p: &Program) -> impl Iterator<Item = RelId> {
    (0..p.rels.len()).filter(|r| matches!(p.rels[*r].kind, RelKind::Model { .. }))
}

fn create(sql: &Emitter, database: &OsStr, files: &[SourceFile]) -> Result<(), Failure> {
    let p = sql.p;
    let mut db = open(sql.d, database, false)?;
    db.begin()?;
    same_name(p, sql.schema.unwrap_or(&db.default_schema()?))?;
    let sources: Vec<RelId> = (0..p.rels.len()).filter(|r| p.rels[*r].is_source()).collect();
    check_sources(&mut *db, sql, &sources, files)?;
    let old = existing(&mut *db, sql)?;
    db.drop_outdated(sql, &old)?;
    for r in models(p) {
        let (kind, name) = (kind(p, r), sql.physical(r));
        let failed = |e| format!("cannot create {} {name}\n{e}", label(kind));
        db.execute(&db.create_sql(sql, r)).map_err(failed)?;
        db.execute(&format!("comment on {kind} {name} is '{}'", mark())).map_err(failed)?;
    }
    let mut violated = false;
    let mut tests = 0;
    for r in models(p) {
        for t in sql.claim_tests(r) {
            tests += 1;
            let rows = violations(&mut *db, &t.sql).map_err(|e| format!("{}: cannot check the contract `{}`\n{e}", t.owner, t.text))?;
            if !rows.is_empty() {
                violated = true;
                report(
                    files,
                    t.span,
                    &format!("the data in {} does not satisfy the contract `{}`", t.owner, t.text),
                    &rows,
                );
            }
        }
    }
    if violated {
        return Err(Failure::Violated);
    }
    let place = db.place()?;
    db.execute("commit").map_err(Failure::Commit)?;
    if tests > 0 {
        println!("`tested` contracts that hold on the real data: {tests}");
    }
    println!("created in {place}:");
    for r in models(p) {
        println!("  {} {}", label(kind(p, r)), sql.physical(r));
    }
    if let Some(note) = db.note() {
        eprintln!("{note}");
    }
    Ok(())
}

/// 作るものの種類（SQL の言葉）
fn kind(p: &Program, r: RelId) -> &'static str {
    if p.rels[r].is_materialized() { "table" } else { "view" }
}

fn label(kind: &str) -> &'static str {
    match kind {
        "table" => "table",
        "view" => "view",
        _ => "object",
    }
}

fn show_rows(sql: &Emitter, model: RelId, database: &OsStr, files: &[SourceFile]) -> Result<(), Failure> {
    let p = sql.p;
    let mut db = open(sql.d, database, true)?;
    db.begin()?;
    let upstream = p.upstream(model);
    let sources: Vec<RelId> = upstream.iter().copied().filter(|r| p.rels[*r].is_source()).collect();
    check_sources(&mut *db, sql, &sources, files)?;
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

/// source の宣言（証明の前提）と、実際のデータを比べる
fn check_sources(db: &mut dyn Database, sql: &Emitter, sources: &[RelId], files: &[SourceFile]) -> Result<(), Failure> {
    let (mut violated, mut n) = (false, 0);
    for &r in sources {
        let rel = &sql.p.rels[r];
        let mut types_ok = true;
        // 型の検査が先に並ぶ。型が違えば、ほかの検査は実行できないことがある
        for t in sql.source_tests(r) {
            if !t.is_type && !types_ok {
                break;
            }
            n += 1;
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
                        sql.physical(r),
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
    println!("`source` declarations that match the real data: {n}");
    Ok(())
}

/// 違反の例と、続きがあるかを知るための1行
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

/// 自分が作ったビューとテーブルに付けるコメント
fn mark() -> String {
    format!("generated by {NAME}; do not edit")
}

/// 同じ名前ですでにあるもの。自分が作ったものでなければ止める
fn existing(db: &mut dyn Database, sql: &Emitter) -> Result<Vec<Existing>, String> {
    let mut out = vec![];
    for r in models(sql.p) {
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

/// モデルの出力先が、source の表そのものと重ならないかを調べる
fn same_name(p: &Program, schema: &str) -> Result<(), String> {
    let schema = schema.rsplit('.').next().unwrap_or(schema);
    for rel in &p.rels {
        let RelKind::Source { table, .. } = &rel.kind else { continue };
        let (name, parents) = table.split_last().expect("a table name");
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        // スキーマを書いていない表は、出力先と同じスキーマにあるとみなす
        if parents.last().is_some_and(|s| !same(s, schema)) {
            continue;
        }
        if let Some(m) = models(p).find(|m| same(&p.rels[*m].name, name)) {
            return Err(format!(
                "the output of model {} would have the same name as the table of source {}, {}. Rename one of them, or choose another schema with --schema",
                p.rels[m].name,
                rel.name,
                table.join(".")
            ));
        }
    }
    Ok(())
}
