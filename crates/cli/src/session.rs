//! データベースのコマンドとの対話。1つの接続に SQL を順に送り、結果を受け取る。
//!
//! エラーになるとコマンドは終了する。確定していない変更は、そのとき取り消される。

use serde_json::{Map, Value};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::RelId;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

pub type Row = Map<String, Value>;

/// 同じ名前ですでにあるもの
pub struct Existing {
    pub model: RelId,
    /// データベースの中での番号。使わないデータベースでは空
    pub id: String,
    /// view か table。それ以外は other
    pub kind: String,
    pub comment: Option<String>,
}

/// `run` と `show` が使う、データベースごとの違い
pub trait Database {
    /// トランザクションを始める。前提の確認から最後まで、同じ時点のデータを見る
    fn begin(&mut self) -> Result<(), String>;
    fn execute(&mut self, sql: &str) -> Result<(), String>;
    /// 先頭の行。値は表示用に文字列で受け取る
    fn select(&mut self, sql: &str, limit: usize) -> Result<Vec<Row>, String>;
    /// スキーマを指定しないとき、ビューが作られるスキーマ
    fn default_schema(&mut self) -> Result<String, String>;
    fn existing(&mut self, sql: &Emitter, model: RelId) -> Result<Vec<Existing>, String>;
    /// 前に作ったもののうち、そのままでは置き換えられないものを消す
    fn drop_outdated(&mut self, sql: &Emitter, old: &[Existing]) -> Result<(), String>;
    /// ビューかテーブルを作る SQL
    fn create_sql(&self, sql: &Emitter, model: RelId) -> String {
        sql.create_sql(model)
    }
    /// 接続先の表示。パスワードを含めない
    fn place(&mut self) -> Result<String, String>;
    /// 作った後に示す注意
    fn note(&self) -> Option<String> {
        None
    }
}

/// 結果の終わりの目印。JSON の文字列は改行を含まないので、データとは混ざらない
const END: &str = "@@sqpt-end";

pub struct Session {
    /// コマンドの名前
    name: &'static str,
    /// 文字列を出力するコマンド
    echo: &'static str,
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    errors: Option<JoinHandle<String>>,
}

impl Session {
    pub fn start(name: &'static str, echo: &'static str, install: &str, command: &mut Command) -> Result<Session, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => format!("cannot find the `{name}` command. Install it from {install}"),
                _ => format!("cannot start the `{name}` command: {e}"),
            })?;
        let mut stderr = child.stderr.take().expect("stderr");
        let errors = std::thread::spawn(move || {
            let mut b = vec![];
            let _ = stderr.read_to_end(&mut b);
            String::from_utf8_lossy(&b).trim().to_string()
        });
        Ok(Session {
            name,
            echo,
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().expect("stdout")),
            errors: Some(errors),
            child,
        })
    }

    /// 1つの文を実行し、出力をそのまま返す。エラーの後は使えない
    pub fn query(&mut self, sql: &str) -> Result<Vec<u8>, String> {
        self.send(&format!("{}\n;", sql.trim_end().trim_end_matches(';')))
    }

    pub fn send(&mut self, command: &str) -> Result<Vec<u8>, String> {
        if let Some(input) = &mut self.input {
            // コマンドが先に終了していれば書き込めない。理由は下で読む
            let _ = write!(input, "{command}\n{} {END}\n", self.echo).and_then(|_| input.flush());
        }
        let mut text = vec![];
        loop {
            let start = text.len();
            match self.output.read_until(b'\n', &mut text) {
                Ok(0) => return Err(self.failure()),
                Err(e) => return Err(self.unreadable(e)),
                Ok(_) if text[start..].trim_ascii_end() == END.as_bytes() => {
                    text.truncate(start);
                    return Ok(text);
                }
                Ok(_) => {}
            }
        }
    }

    pub fn unreadable(&self, e: impl std::fmt::Display) -> String {
        format!("cannot read the output of `{}`: {e}", self.name)
    }

    fn failure(&mut self) -> String {
        self.input = None;
        let status = self.child.wait();
        let text = self.errors.take().and_then(|t| t.join().ok()).unwrap_or_default();
        match (text.is_empty(), status) {
            (false, _) => text,
            (true, Ok(s)) => format!("`{}` stopped unexpectedly ({s})", self.name),
            (true, Err(e)) => format!("`{}` stopped unexpectedly: {e}", self.name),
        }
    }
}

impl Drop for Session {
    /// 入力を閉じて終わるのを待つ。確定していない変更は取り消され、ロックも外れる
    fn drop(&mut self) {
        self.input = None;
        let _ = self.child.wait();
    }
}

/// SQL の文字列
pub fn text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
