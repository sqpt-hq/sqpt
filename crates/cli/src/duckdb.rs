//! `duckdb` コマンドとの対話。1つの接続に SQL を順に送り、結果を受け取る。
//!
//! エラーになると `duckdb` は終了する（`-bail`）。確定していない変更は、そのとき取り消される。

use serde_json::{Map, Value};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

/// 結果の終わりの目印。JSON の文字列は改行を含まないので、データとは混ざらない
const END: &str = "@@sqpt-end";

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

pub type Row = Map<String, Value>;

pub struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    errors: Option<JoinHandle<String>>,
}

impl Session {
    pub fn open(database: &Path, readonly: bool) -> Result<Session, String> {
        // `duckdb` は、ないファイルを黙って作る。書き間違いに気付けるようにする
        let database = std::fs::canonicalize(database).map_err(|e| match e.kind() {
            ErrorKind::NotFound => format!("database {} does not exist", database.display()),
            _ => format!("database {}: {e}", database.display()),
        })?;
        let mut command = Command::new("duckdb");
        // 利用者の設定ファイルや、AI 向けの表示の設定に左右されないようにする
        command.env("DUCKDB_AGENT_MODE", "0").args(["-no-init", "-batch", "-bail", "-json"]);
        if readonly {
            command.arg("-readonly");
        }
        let mut child = command
            .arg(database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => "cannot find the `duckdb` command. Install it from https://duckdb.org/install/".into(),
                _ => format!("cannot start the `duckdb` command: {e}"),
            })?;
        let mut stderr = child.stderr.take().expect("stderr");
        let errors = std::thread::spawn(move || {
            let mut b = vec![];
            let _ = stderr.read_to_end(&mut b);
            String::from_utf8_lossy(&b).trim().to_string()
        });
        let mut s = Session {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().expect("stdout")),
            errors: Some(errors),
            child,
        };
        // 古い版にない名前を渡すとエラーになるので、あるものだけを切る
        let names = FAULTY_OPTIMIZERS.map(|n| format!("'{n}'")).join(", ");
        let found = s.query(&format!("select name from duckdb_optimizers() where name in ({names})"))?;
        let found: Vec<_> = found.iter().filter_map(|r| r["name"].as_str()).collect();
        s.query(&format!("set disabled_optimizers = '{}'", found.join(",")))?;
        Ok(s)
    }

    /// 1つの文を実行し、結果の行を返す。エラーの後は使えない
    pub fn query(&mut self, sql: &str) -> Result<Vec<Row>, String> {
        let sql = sql.trim_end().trim_end_matches(';');
        if let Some(input) = &mut self.input {
            // `duckdb` が先に終了していれば書き込めない。理由は下で読む
            let _ = write!(input, "{sql}\n;\n.print {END}\n").and_then(|_| input.flush());
        }
        let mut text = vec![];
        loop {
            let start = text.len();
            match self.output.read_until(b'\n', &mut text) {
                Ok(0) => return Err(self.failure()),
                Err(e) => return Err(format!("cannot read the output of `duckdb`: {e}")),
                Ok(_) if text[start..].trim_ascii_end() == END.as_bytes() => {
                    text.truncate(start);
                    break;
                }
                Ok(_) => {}
            }
        }
        if text.trim_ascii().is_empty() {
            return Ok(vec![]);
        }
        serde_json::from_slice(&text).map_err(|e| format!("cannot read the output of `duckdb`: {e}"))
    }

    fn failure(&mut self) -> String {
        self.input = None;
        let status = self.child.wait();
        let text = self.errors.take().and_then(|t| t.join().ok()).unwrap_or_default();
        match (text.is_empty(), status) {
            (false, _) => text,
            (true, Ok(s)) => format!("`duckdb` stopped unexpectedly ({s})"),
            (true, Err(e)) => format!("`duckdb` stopped unexpectedly: {e}"),
        }
    }
}

impl Drop for Session {
    /// 入力を閉じて終わるのを待つ。確定していない変更は取り消され、ファイルのロックも外れる
    fn drop(&mut self) {
        self.input = None;
        let _ = self.child.wait();
    }
}
