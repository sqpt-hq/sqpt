//! Talks to the command of a database. Sends SQL statements one by one on a single connection and receives the results.
//!
//! On an error the command exits, and uncommitted changes are rolled back.

use serde_json::{Map, Value};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::RelId;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

pub type Row = Map<String, Value>;

/// Something that already exists with the same name
pub struct Existing {
    pub model: RelId,
    /// Its id in the database. Empty for databases that do not need one
    pub id: String,
    /// view or table, and other for anything else
    pub kind: String,
    pub comment: Option<String>,
}

/// What differs between the databases that `run` and `show` support
pub trait Database {
    /// Starts a transaction. From checking the assumptions to the end, it sees the data at one point in time
    fn begin(&mut self) -> Result<(), String>;
    fn execute(&mut self, sql: &str) -> Result<(), String>;
    /// The first rows. Values are strings, to be shown
    fn select(&mut self, sql: &str, limit: usize) -> Result<Vec<Row>, String>;
    /// The schema where views are created if none is given
    fn default_schema(&mut self) -> Result<String, String>;
    fn existing(&mut self, sql: &Emitter, model: RelId) -> Result<Vec<Existing>, String>;
    /// Drops previously created views and tables that cannot be replaced as they are
    fn drop_outdated(&mut self, sql: &Emitter, old: &[Existing]) -> Result<(), String>;
    /// SQL that creates the view or table
    fn create_sql(&self, sql: &Emitter, model: RelId) -> String {
        sql.create_sql(model)
    }
    /// The name of the database to show. Must not contain a password
    fn place(&mut self) -> Result<String, String>;
    /// A note to show after creating the models
    fn note(&self) -> Option<String> {
        None
    }
}

/// Marks the end of a result. JSON strings contain no line breaks, so data cannot look like this line
const END: &str = "@@sqpt-end";

pub struct Session {
    /// The name of the command
    name: &'static str,
    /// The command that prints a string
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

    /// Runs one statement and returns its raw output. Cannot be used after an error
    pub fn query(&mut self, sql: &str) -> Result<Vec<u8>, String> {
        self.send(&format!("{}\n;", sql.trim_end().trim_end_matches(';')))
    }

    pub fn send(&mut self, command: &str) -> Result<Vec<u8>, String> {
        if let Some(input) = &mut self.input {
            // If the command has already exited, writing fails. The reason is read below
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
    /// Closes the input and waits for the command to exit. Uncommitted changes are rolled back and locks are released
    fn drop(&mut self) {
        self.input = None;
        let _ = self.child.wait();
    }
}

/// An SQL string
pub fn text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
