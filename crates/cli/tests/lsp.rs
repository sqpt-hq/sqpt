//! Starts the server and talks to it like an editor.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

mod common;

const SOURCE: &str = "source orders from raw.orders (id int not null, amount int) grain id;\n";

struct Client {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
    next: u64,
    /// The current diagnostics of each file
    shown: BTreeMap<String, Vec<Value>>,
}

fn uri(p: &Path) -> String {
    format!("file://{}", p.display())
}

fn dir(name: &str) -> PathBuf {
    common::empty_dir(&format!("lsp_{name}"))
}

impl Client {
    fn start(root: &Path, options: Value) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, messages) = channel();
        std::thread::spawn(move || {
            loop {
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if out.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        length = n.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                out.read_exact(&mut body).unwrap();
                let _ = tx.send(serde_json::from_slice(&body).unwrap());
            }
        });
        let input = child.stdin.take().unwrap();
        let mut c = Client {
            child,
            input,
            messages,
            next: 0,
            shown: BTreeMap::new(),
        };
        let r = c.request("initialize", json!({ "rootUri": uri(root), "initializationOptions": options }));
        assert!(r["result"]["capabilities"].is_object(), "{r}");
        c.notify("initialized", json!({}));
        c
    }
    fn send(&mut self, v: Value) {
        let s = v.to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{s}", s.len()).unwrap();
    }
    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }
    fn receive(&mut self) -> Value {
        let m = self.messages.recv_timeout(Duration::from_secs(20)).expect("no reply");
        if m["method"] == "textDocument/publishDiagnostics" {
            let p = &m["params"];
            self.shown
                .insert(p["uri"].as_str().unwrap().into(), p["diagnostics"].as_array().unwrap().clone());
        }
        m
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let m = self.receive();
            if m["id"] == id {
                return m;
            }
        }
    }
    fn open(&mut self, path: &Path, text: &str) {
        let doc = json!({ "uri": uri(path), "languageId": "sqpt", "version": 1, "text": text });
        self.notify("textDocument/didOpen", json!({ "textDocument": doc }));
    }
    fn change(&mut self, path: &Path, version: u64, text: &str) {
        let doc = json!({ "uri": uri(path), "version": version });
        self.notify(
            "textDocument/didChange",
            json!({ "textDocument": doc, "contentChanges": [{ "text": text }] }),
        );
    }
    /// Waits for the diagnostics of this version
    fn wait(&mut self, path: &Path, version: u64) -> Vec<Value> {
        loop {
            let m = self.receive();
            if m["params"]["uri"] == uri(path) && m["params"]["version"] == version {
                return self.shown[&uri(path)].clone();
            }
        }
    }
    fn at(&mut self, method: &str, path: &Path, text: &str, needle: &str) -> Value {
        let at = text.find(needle).unwrap();
        let line = text[..at].matches('\n').count();
        let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let position = json!({ "line": line, "character": text[start..at].encode_utf16().count() });
        self.request(method, json!({ "textDocument": { "uri": uri(path) }, "position": position }))["result"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn first_line(d: &Value) -> String {
    d["message"].as_str().unwrap().lines().next().unwrap().to_string()
}

#[test]
fn same_findings_as_check() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples").canonicalize().unwrap();
    let mut c = Client::start(examples.parent().unwrap(), json!({ "projects": ["./examples/*"] }));
    // An open file without problems gets an empty list. The results of all projects arrive together
    let ok = examples.join("ok/sales.sqpt");
    c.open(&ok, &fs::read_to_string(&ok).unwrap());
    assert!(c.wait(&ok, 1).is_empty());
    // This reply does not arrive until all diagnostics have been sent
    c.at("textDocument/hover", &ok, "x", "x");
    let mut total = 0;
    // Next to the examples, there is a README
    let all = fs::read_dir(&examples).unwrap().map(|e| e.unwrap().path());
    for path in all.filter(|p| p.is_dir()) {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt")).arg("check").arg(&path).output().unwrap();
        let mut want: Vec<String> = String::from_utf8(o.stderr)
            .unwrap()
            .lines()
            .filter_map(|l| {
                let (level, message) = l.split_once(": ")?;
                let severity = match level {
                    "violated" | "unproven" | "error" => 1,
                    "warning" => 2,
                    _ => return None,
                };
                Some(format!("{severity} {message}"))
            })
            .collect();
        let mut got: Vec<String> = c
            .shown
            .iter()
            .filter(|(u, _)| u.starts_with(&format!("{}/", uri(&path))))
            .flat_map(|(_, d)| d.iter().map(|d| format!("{} {}", d["severity"], first_line(d))))
            .collect();
        want.sort();
        got.sort();
        assert_eq!(got, want, "{}", path.display());
        total += got.len();
    }
    assert!(total >= 4, "{total}");
}

#[test]
fn diagnostics_follow_edits() {
    let d = dir("edits");
    let path = d.join("a.sqpt");
    let good = format!("{SOURCE}model m grain id as select id, amount from orders;");
    let bad = good.replace("model m grain id", "model m grain amount");
    fs::write(&path, &good).unwrap();
    let mut c = Client::start(&d, Value::Null);
    // Checks the open text, not the saved text
    c.open(&path, &bad);
    let shown = c.wait(&path, 1);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["range"]["start"], json!({ "line": 1, "character": 8 }));
    assert_eq!(shown[0]["range"]["end"], json!({ "line": 1, "character": 20 }));
    assert!(
        shown[0]["message"]
            .as_str()
            .unwrap()
            .contains("example data that breaks the contract")
    );
    // Versions in the middle of typing may be skipped, but the last one always arrives
    for v in 2..20 {
        c.change(&path, v, &bad[..bad.len() - v as usize]);
    }
    c.change(&path, 20, &good);
    assert!(c.wait(&path, 20).is_empty());
    // A syntax error
    c.change(&path, 21, &good.replace("from orders;", "from orders order by id;"));
    assert!(first_line(&c.wait(&path, 21)[0]).contains("ORDER BY"));
    // After closing, the saved text is used again
    c.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri(&path) } }));
    while !c.shown[&uri(&path)].is_empty() {
        c.receive();
    }
}

#[test]
fn hover_and_definition_across_files() {
    let d = dir("hover");
    let (a, b) = (d.join("a.sqpt"), d.join("b.sqpt"));
    let model =
        "/* あ𠮷 */ model m grain id ensures id is not null\nensures sum(amount) = sum(orders.amount) as\nselect id, amount from orders o;"
            .replace("/* あ𠮷 */ ", "-- あ𠮷\n");
    fs::write(&a, SOURCE).unwrap();
    fs::write(&b, &model).unwrap();
    let mut c = Client::start(&d, Value::Null);
    c.open(&b, &model);
    assert!(c.wait(&b, 1).is_empty());

    let there = json!({ "uri": uri(&a), "range": {
        "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 13 },
    }});
    assert_eq!(c.at("textDocument/definition", &b, &model, "orders o;"), there);
    assert_eq!(c.at("textDocument/definition", &b, &model, "orders.amount"), there);
    assert_eq!(c.at("textDocument/definition", &b, &model, "select"), Value::Null);

    let h = c.at("textDocument/hover", &b, &model, "orders o;");
    let text = h["contents"]["value"].as_str().unwrap();
    assert!(text.contains("grain `id`") && text.contains("| `id` | int | not null |"), "{text}");
    let h = c.at("textDocument/hover", &b, &model, "id is not null");
    assert_eq!(h["contents"]["value"], "**proven** `ensures id is not null`");
    let h = c.at("textDocument/hover", &b, &model, "m grain");
    assert!(h["contents"]["value"].as_str().unwrap().contains("- proven: `grain id`"), "{h}");

    // While there is a syntax error, positions may be wrong, so there is no answer
    let broken = model.replace("select id", "select id id id");
    c.change(&b, 2, &broken);
    assert_eq!(c.wait(&b, 2).len(), 1);
    assert_eq!(c.at("textDocument/hover", &b, &broken, "orders o;"), Value::Null);
}

#[test]
fn places_and_unknown_methods() {
    let d = dir("places");
    let path = d.join("a.sqpt");
    let text = include_str!("../../../examples/grain/grain.sqpt");
    let mut c = Client::start(&d, Value::Null);
    // A file that has not been saved yet
    c.open(&path, text);
    let shown = c.wait(&path, 1);
    let related = &shown[0]["relatedInformation"][0];
    assert_eq!(related["location"]["range"]["start"], json!({ "line": 20, "character": 10 }));
    assert!(shown[0]["message"].as_str().unwrap().contains("with payments_by_order_id"));
    assert_eq!(c.request("textDocument/rename", json!({}))["error"]["code"], -32601);
    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    assert!(c.child.wait().unwrap().success());
}

#[test]
fn functions_in_the_editor() {
    let d = dir("functions");
    let path = d.join("a.sqpt");
    let text = "source o from raw.o (id int not null) grain id;
function plus(a int) returns int
ensures a >= 0 implies result >= 1
ensures result is not null
as a + 1;
model m grain id as select id, plus(id) as x from o;";
    let mut c = Client::start(&d, Value::Null);
    c.open(&path, text);
    let shown = c.wait(&path, 1);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["range"]["start"], json!({ "line": 3, "character": 8 }));
    let to = c.at("textDocument/definition", &path, text, "plus(id)");
    assert_eq!(to["range"]["start"], json!({ "line": 1, "character": 9 }));
    let h = c.at("textDocument/hover", &path, text, "plus(id)");
    let h = h["contents"]["value"].as_str().unwrap();
    assert!(
        h.contains("plus(a int) returns int") && h.contains("proven") && h.contains("unproven"),
        "{h}"
    );
    let h = c.at("textDocument/hover", &path, text, "a >= 0 implies");
    assert!(h["contents"]["value"].as_str().unwrap().starts_with("**proven**"), "{h}");
}

#[test]
fn projects_with_namespaces() {
    // The project is inside the open folder, next to files that belong to no project
    let d = dir("project");
    let write = |path: &str, text: &str| {
        let p = d.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    };
    write("other.sqpt", SOURCE);
    let settings = write("p/sqpt.toml", "");
    let source = write("p/sqls/sources/a.sqpt", SOURCE);
    let model = "model orders grain id ensures sum(amount) = sum(../sources/orders.amount) as select id, amount from ../sources/orders;";
    let facts = write("p/sqls/facts/a.sqpt", model);
    let mut c = Client::start(&d, Value::Null);
    c.open(&facts, model);
    assert_eq!(c.wait(&facts, 1), Vec::<Value>::new());
    let there = json!({ "uri": uri(&source), "range": {
        "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 13 },
    }});
    assert_eq!(c.at("textDocument/definition", &facts, model, "orders;"), there);
    assert_eq!(c.at("textDocument/definition", &facts, model, "orders.amount"), there);
    let h = c.at("textDocument/hover", &facts, model, "orders grain");
    assert!(h["contents"]["value"].as_str().unwrap().contains("`/facts/orders`"), "{h}");

    // The dialect of the project is used, not the one of the editor
    let long = model.replace("model orders", &format!("model {}", "x".repeat(60)));
    fs::write(&settings, "dialect = \"postgres\"").unwrap();
    c.change(&facts, 2, &long);
    assert!(first_line(&c.wait(&facts, 2)[0]).contains("at most 63 bytes"));

    // A problem in the settings is shown there
    fs::write(&settings, "nope = 1").unwrap();
    c.change(&facts, 3, model);
    c.wait(&facts, 3);
    while c.shown.get(&uri(&settings)).is_none_or(Vec::is_empty) {
        c.receive();
    }
    assert!(first_line(&c.shown[&uri(&settings)][0]).contains("no setting `nope`"));
}

#[test]
fn problems_in_csv_files() {
    let d = dir("csv");
    let path = d.join("a.sqpt");
    let text = "source t from 't.csv' (a int not null) grain a; model m grain a as select a from t;";
    fs::write(&path, text).unwrap();
    let data = d.join("t.csv");
    fs::write(&data, "a\n1\nx\n").unwrap();
    let mut c = Client::start(&d, Value::Null);
    c.open(&path, text);
    while c.shown.get(&uri(&data)).is_none_or(Vec::is_empty) {
        c.receive();
    }
    let found = &c.shown[&uri(&data)][0];
    assert!(
        first_line(found).contains("not int: 'x'") && found["range"]["start"]["line"] == 2,
        "{found}"
    );
    fs::write(&data, "a\n1\n").unwrap();
    c.notify(
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [{ "uri": uri(&data), "type": 2 }] }),
    );
    while !c.shown[&uri(&data)].is_empty() {
        c.receive();
    }
    let h = c.at("textDocument/hover", &path, text, "t from");
    assert!(h["contents"]["value"].as_str().unwrap().contains("file `t.csv` (rows: 1)"), "{h}");
}

#[test]
fn contracts_that_need_no_test_are_information() {
    let d = dir("needs_no_test");
    let path = d.join("a.sqpt");
    let text = format!("{SOURCE}model m grain id tested because 'x' as select id from orders;");
    fs::write(&path, &text).unwrap();
    let mut c = Client::start(&d, Value::Null);
    c.open(&path, &text);
    let shown = c.wait(&path, 1);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["severity"], 3);
    assert!(
        shown[0]["message"].as_str().unwrap().contains("write `grain id` instead"),
        "{shown:?}"
    );
}

#[test]
fn files_can_have_either_extension() {
    let root = dir("either_extension");
    fs::write(root.join("a.sqpt"), SOURCE).unwrap();
    let mut c = Client::start(&root, json!({}));
    // Not saved yet
    let new = root.join("b.sqpl");
    let model = "model m grain id as select id from orders;";
    c.open(&new, model);
    assert!(c.wait(&new, 1).is_empty());
    let hover = c.at("textDocument/hover", &new, model, "orders");
    assert!(hover["contents"]["value"].as_str().unwrap().contains("raw.orders"), "{hover}");
    c.change(&new, 2, &model.replace("select id", "select nope"));
    assert!(first_line(&c.wait(&new, 2)[0]).contains("`nope`"));
}

#[test]
fn files_with_the_other_extension_are_left_out() {
    let root = dir("choose_extension");
    fs::create_dir(root.join("sqls")).unwrap();
    fs::write(root.join("sqpt.toml"), "extension = \"sqpt\"").unwrap();
    fs::write(root.join("sqls/a.sqpt"), SOURCE).unwrap();
    let mut c = Client::start(&root, json!({}));
    // Neither saved nor new files of another tool get errors
    let (saved, new) = (root.join("sqls/saved.sqpl"), root.join("sqls/new.sqpl"));
    fs::write(&saved, "name: another tool").unwrap();
    for path in [saved, new] {
        c.open(&path, "name: another tool");
        assert!(c.wait(&path, 1).is_empty());
    }
    let wrong = root.join("sqls/b.sqpt");
    c.open(&wrong, "model m grain id as select nope from orders;");
    assert!(!c.wait(&wrong, 1).is_empty());
}
