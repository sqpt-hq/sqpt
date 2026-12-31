//! `duckdb` コマンドで DuckDB のファイルを開く

use crate::session::{Database, Existing, Row, Session, text};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::RelId;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

/// 結果を変える不具合のある最適化（README の「DuckDB bugs」）
const FAULTY_OPTIMIZERS: [&str; 3] = ["statistics_propagation", "common_subplan", "outer_join_simplification"];

/// 出力した SQL や、作ったビューを、ほかのツールで使う人への注意
pub fn optimizer_note() -> String {
    format!(
        "note: DuckDB 2.0.1 has bugs that change the results of correct SQL. To avoid them, run this first in connections that run the generated SQL or read the views:\n  \
         set disabled_optimizers = '{}';\n  \
         See \"DuckDB bugs\" in the README",
        FAULTY_OPTIMIZERS.join(",")
    )
}

pub struct DuckDb {
    session: Session,
    place: String,
}

impl DuckDb {
    pub fn open(database: &OsStr, readonly: bool) -> Result<DuckDb, String> {
        let place = Path::new(database).display().to_string();
        // `duckdb` は、ないファイルを黙って作る。書き間違いに気付けるようにする
        let path = std::fs::canonicalize(database).map_err(|e| match e.kind() {
            ErrorKind::NotFound => format!("database {place} does not exist"),
            _ => format!("database {place}: {e}"),
        })?;
        let mut command = Command::new("duckdb");
        // 利用者の設定ファイルや、AI 向けの表示の設定に左右されないようにする
        command.env("DUCKDB_AGENT_MODE", "0").args(["-no-init", "-batch", "-bail", "-json"]);
        if readonly {
            command.arg("-readonly");
        }
        let session = Session::start("duckdb", ".print", "https://duckdb.org/install/", command.arg(path))?;
        let mut db = DuckDb { session, place };
        // 古い版にない名前を渡すとエラーになるので、あるものだけを切る
        let names = FAULTY_OPTIMIZERS.map(text).join(", ");
        let found = db.rows(&format!("select name from duckdb_optimizers() where name in ({names})"))?;
        let found: Vec<_> = found.iter().filter_map(|r| r["name"].as_str()).collect();
        db.execute(&format!("set disabled_optimizers = '{}'", found.join(",")))?;
        Ok(db)
    }

    fn rows(&mut self, sql: &str) -> Result<Vec<Row>, String> {
        let text = self.session.query(sql)?;
        if text.trim_ascii().is_empty() {
            return Ok(vec![]);
        }
        serde_json::from_slice(&text).map_err(|e| self.session.unreadable(e))
    }
}

impl Database for DuckDb {
    fn begin(&mut self) -> Result<(), String> {
        self.execute("begin")
    }
    fn execute(&mut self, sql: &str) -> Result<(), String> {
        self.session.query(sql).map(|_| ())
    }
    fn select(&mut self, sql: &str, limit: usize) -> Result<Vec<Row>, String> {
        self.rows(&format!("select columns(*)::varchar from (\n{sql}\n) limit {limit}"))
    }
    fn default_schema(&mut self) -> Result<String, String> {
        Ok("main".into())
    }
    fn existing(&mut self, sql: &Emitter, model: RelId) -> Result<Vec<Existing>, String> {
        let (catalog, schema) = match sql.schema.map(|s| s.split_once('.').unwrap_or(("", s))) {
            None => ("current_database()".into(), "current_schema()".into()),
            Some(("", s)) => ("current_database()".into(), text(s)),
            Some((c, s)) => (text(c), text(s)),
        };
        let name = text(&sql.p.rels[model].name);
        let find = |kind: &str| {
            format!(
                "select '{kind}' as kind, comment from duckdb_{kind}s() where lower(database_name) = lower({catalog}) \
                 and lower(schema_name) = lower({schema}) and lower({kind}_name) = lower({name})"
            )
        };
        let found = self.rows(&format!("{} union all {}", find("view"), find("table")))?;
        Ok(found
            .iter()
            .map(|row| Existing {
                model,
                id: String::new(),
                kind: row["kind"].as_str().unwrap_or_default().into(),
                comment: row["comment"].as_str().map(Into::into),
            })
            .collect())
    }
    /// ビューとテーブルの間は、置き換えでは変えられない
    fn drop_outdated(&mut self, sql: &Emitter, old: &[Existing]) -> Result<(), String> {
        for e in old {
            if (e.kind == "table") != sql.p.rels[e.model].is_materialized() {
                self.execute(&format!("drop {} {}", e.kind, sql.physical(e.model)))?;
            }
        }
        Ok(())
    }
    fn place(&mut self) -> Result<String, String> {
        Ok(self.place.clone())
    }
    fn note(&self) -> Option<String> {
        Some(optimizer_note())
    }
}
