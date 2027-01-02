//! The editor server (Language Server Protocol). Exchanges JSON-RPC messages on standard input and output.
//!
//! The main thread receives messages and another thread runs the proofs. Proofs start once typing stops, so they never block it.
//! Go to definition and hover use the last result that could be parsed, and only for files whose text has not changed since then.

use crate::project::{self, Input};
use crate::report::{self, Finding};
use serde_json::{Value, json};
use sqpt_core::dialect::{self, Dialect};
use sqpt_core::prove::{self, Outcome, Proof};
use sqpt_core::{EXTENSION, NAME, ir::*};
use sqpt_syntax::{SourceFile, Span};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The time from the last input to the start of a proof
const QUIET: Duration = Duration::from_millis(200);

/// The open files
#[derive(Clone)]
struct Doc {
    uri: String,
    text: String,
    version: Value,
}

/// A project that could be parsed
struct Analysis {
    paths: Vec<PathBuf>,
    files: Vec<SourceFile>,
    program: Program,
    proof: Proof,
    /// The proof of each function
    functions: Vec<Proof>,
}

struct State {
    docs: HashMap<PathBuf, Doc>,
    /// The directories of the projects, which are checked separately
    projects: Vec<PathBuf>,
    dialect: &'static dyn Dialect,
    /// Increases on each change. If it changes during a proof, the result is discarded
    generation: u64,
    analyses: BTreeMap<PathBuf, Analysis>,
    /// The files for which problems are shown
    published: BTreeSet<PathBuf>,
}

type Shared = Arc<Mutex<State>>;

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn main() -> ExitCode {
    let state = Arc::new(Mutex::new(State {
        docs: HashMap::new(),
        projects: vec![],
        dialect: dialect::ALL[0],
        generation: 0,
        analyses: BTreeMap::new(),
        published: BTreeSet::new(),
    }));
    let (changed, changes) = channel();
    let mut worker = Some((state.clone(), changes));
    let mut input = io::stdin().lock();
    let mut shutdown = false;
    loop {
        let message = match read(&mut input) {
            Ok(Some(m)) => m,
            Ok(None) => return ExitCode::from(if shutdown { 0 } else { 1 }),
            Err(e) => {
                eprintln!("{NAME} lsp: unreadable message: {e}");
                return ExitCode::from(1);
            }
        };
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let reply = match method {
            "exit" => return ExitCode::from(if shutdown { 0 } else { 1 }),
            "shutdown" => {
                shutdown = true;
                Ok(Value::Null)
            }
            "initialize" => {
                let result = initialize(&mut lock(&state), params);
                if let (Ok(_), Some((state, changes))) = (&result, worker.take()) {
                    let thread = std::thread::Builder::new().stack_size(crate::STACK);
                    thread.spawn(move || work(state, changes)).expect("spawn a thread");
                }
                result
            }
            "textDocument/hover" => Ok(hover(&lock(&state), params).unwrap_or(Value::Null)),
            "textDocument/definition" => Ok(definition(&lock(&state), params).unwrap_or(Value::Null)),
            _ => {
                if notified(&mut lock(&state), method, params) {
                    let _ = changed.send(());
                }
                Err((-32601, format!("`{method}` is not supported")))
            }
        };
        // A message without an id is a notification, so it gets no reply
        if let Some(id) = message.get("id").filter(|_| message.get("method").is_some()) {
            send(&match reply {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
            });
        }
    }
}

// ---------------------------------------------------------------- Messages

fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            length = Some(v.trim().parse::<usize>().map_err(|_| bad("Content-Length is not a number"))?);
        }
    }
    let mut body = vec![0; length.ok_or_else(|| bad("Content-Length is missing"))?];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn send(message: &Value) {
    let body = message.to_string();
    let mut out = io::stdout().lock();
    // Sending may fail if the editor exits first
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| out.flush());
}

fn notify(method: &str, params: Value) {
    send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
}

// ---------------------------------------------------------------- Positions

/// Turns a `file://` URI into a path. None for other kinds, such as unsaved files
fn to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = &rest[rest.find('/')?..];
    let mut bytes = vec![];
    let mut it = rest.bytes();
    while let Some(b) = it.next() {
        if b == b'%' {
            let hex = [it.next()?, it.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    let s = String::from_utf8(bytes).ok()?;
    // `/c:/...` on Windows
    let drive = s.as_bytes().get(2) == Some(&b':');
    Some(PathBuf::from(if drive { &s[1..] } else { &s[..] }))
}

/// Removes `.` and `..`. Otherwise the editor would treat it as a different file
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

fn to_uri(path: &Path) -> String {
    let mut s = String::from("file://");
    let text = path.to_string_lossy().replace('\\', "/");
    if !text.starts_with('/') {
        s.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s += &format!("%{b:02X}");
        }
    }
    s
}

/// From a byte offset to a line and a UTF-16 column
fn position(text: &str, at: usize) -> Value {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    json!({
        "line": text[..at].matches('\n').count(),
        "character": text[start..at].encode_utf16().count(),
    })
}

fn range(text: &str, span: Span) -> Value {
    json!({ "start": position(text, span.start), "end": position(text, span.end) })
}

/// From a line and a UTF-16 column to a byte offset
fn offset(text: &str, position: &Value) -> Option<usize> {
    let line = position["line"].as_u64()? as usize;
    let character = position["character"].as_u64()? as usize;
    let start = if line == 0 {
        0
    } else {
        text.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let mut units = 0;
    for (i, c) in text[start..].char_indices() {
        if units >= character || c == '\n' {
            return Some(start + i);
        }
        units += c.len_utf16();
    }
    Some(text.len())
}

// ---------------------------------------------------------------- Receiving

fn initialize(s: &mut State, params: &Value) -> Result<Value, (i32, String)> {
    let mut roots: Vec<PathBuf> = params["workspaceFolders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| to_path(f["uri"].as_str()?))
        .collect();
    if roots.is_empty() {
        roots.extend(params["rootUri"].as_str().and_then(to_path));
    }
    let options = &params["initializationOptions"];
    if let Some(name) = options["dialect"].as_str() {
        s.dialect = dialect::find(name).ok_or((-32602, format!("there is no dialect `{name}`")))?;
    }
    let listed: Vec<&str> = options["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if listed.is_empty() {
        s.projects = roots;
    } else {
        for root in &roots {
            for name in &listed {
                // `examples/*` makes each directory directly below it a project
                let Some(parent) = name.strip_suffix("/*").or((*name == "*").then_some("")) else {
                    s.projects.push(normalize(&root.join(name)));
                    continue;
                };
                let entries = std::fs::read_dir(normalize(&root.join(parent))).into_iter().flatten().flatten();
                s.projects.extend(entries.map(|e| e.path()).filter(|p| p.is_dir()));
            }
        }
        s.projects.retain(|p| p.is_dir());
        s.projects.sort();
        s.projects.dedup();
    }
    Ok(json!({
        "capabilities": {
            "positionEncoding": "utf-16",
            "textDocumentSync": { "openClose": true, "change": 1, "save": true },
            "hoverProvider": true,
            "definitionProvider": true,
        },
        "serverInfo": { "name": NAME, "version": env!("CARGO_PKG_VERSION") },
    }))
}

/// Applies a notification. True if the proofs must run again
fn notified(s: &mut State, method: &str, params: &Value) -> bool {
    let doc = &params["textDocument"];
    let path = doc["uri"].as_str().and_then(to_path);
    match (method, path) {
        ("textDocument/didOpen", Some(path)) => {
            s.docs.insert(
                path,
                Doc {
                    uri: doc["uri"].as_str().unwrap_or_default().into(),
                    text: doc["text"].as_str().unwrap_or_default().into(),
                    version: doc["version"].clone(),
                },
            );
        }
        ("textDocument/didChange", Some(path)) => {
            // The server asked to receive the whole text
            let text = params["contentChanges"].as_array().and_then(|c| c.last()?["text"].as_str());
            let (Some(d), Some(text)) = (s.docs.get_mut(&path), text) else {
                return false;
            };
            d.text = text.into();
            d.version = doc["version"].clone();
        }
        ("textDocument/didClose", Some(path)) => {
            s.docs.remove(&path);
        }
        ("initialized" | "textDocument/didSave" | "workspace/didChangeWatchedFiles", _) => {}
        _ => return false,
    }
    s.generation += 1;
    true
}

// ---------------------------------------------------------------- Proofs

fn work(state: Shared, changes: Receiver<()>) {
    while changes.recv().is_ok() {
        loop {
            match changes.recv_timeout(QUIET) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let run = std::panic::AssertUnwindSafe(|| refresh(&state));
        if std::panic::catch_unwind(run).is_err() {
            notify(
                "window/logMessage",
                json!({ "type": 1, "message": "sqpt hit an internal error during the proof. The results shown are from the previous proof" }),
            );
        }
    }
}

/// The projects to check: the listed ones, those with `sqpt.toml` that contain an open file, and the directories of files in no project
fn projects(projects: &[PathBuf], docs: &HashMap<PathBuf, Doc>) -> BTreeSet<PathBuf> {
    let mut all: BTreeSet<PathBuf> = projects.iter().map(|p| project::root(p).unwrap_or(p.clone())).collect();
    for d in docs.keys() {
        if let Some(root) = project::root(d) {
            all.insert(root);
        } else if !projects.iter().any(|p| d.starts_with(p)) {
            all.extend(d.parent().map(Path::to_path_buf));
        }
    }
    all
}

/// The same files as `check directory`. Open files use their unsaved text
fn load(dir: &Path, docs: &HashMap<PathBuf, Doc>) -> Result<Input, String> {
    let read = |p: &Path| match docs.get(p) {
        Some(d) => Ok(d.text.clone()),
        None => std::fs::read_to_string(p),
    };
    let new = docs
        .keys()
        .filter(|d| d.starts_with(dir) && d.extension().is_some_and(|x| x == EXTENSION) && !d.exists());
    if project::is_project(dir) {
        return project::load(dir, &read, &new.cloned().collect::<Vec<_>>());
    }
    let mut paths = vec![];
    // Projects inside this directory are separate. They are checked when one of their files is open
    project::walk(dir, &mut paths, &mut vec![]).map_err(|e| format!("{}: {e}", dir.display()))?;
    paths.extend(new.filter(|d| project::root(d).is_none()).cloned());
    let files = paths.iter().map(|p| {
        let text = read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(SourceFile {
            name: p.strip_prefix(dir).unwrap_or(p).display().to_string(),
            text,
        })
    });
    let files = files.collect::<Result<_, String>>()?;
    let mut input = Input::new(paths, files);
    input.read_data(None);
    Ok(input)
}

/// Checks in the same order as `check` in the CLI, and stops at the same points
fn check(input: &Input, d: &'static dyn Dialect) -> (Vec<Finding>, Option<(Program, Proof)>) {
    let error = |d| Finding::new("error", d);
    let program = match input.compile() {
        Ok(p) => p,
        Err(errors) => return (errors.into_iter().map(error).collect(), None),
    };
    let exact = prove::prove(&program);
    if !exact.missing_grain.is_empty() {
        let missing = exact
            .missing_grain
            .iter()
            .map(|(r, c)| error(report::missing_grain(&program, *r, c)));
        return (missing.collect(), Some((program.clone(), exact)));
    }
    let errors = dialect::check(&program, d, input.output.schema.as_deref());
    let proof = prove::prove_for(&program, d.product_scale());
    if !errors.is_empty() {
        return (errors.into_iter().map(error).collect(), Some((program, proof)));
    }
    let units = report::units(&program, d);
    let mut found: Vec<Finding> = units
        .iter()
        .flat_map(|u| report::findings(u.program, &u.proof, &u.exact, d))
        .collect();
    found.extend(dialect::warnings(&program, d).into_iter().map(|w| Finding::new("warning", w)));
    (found, Some((program, proof)))
}

fn refresh(state: &Shared) {
    let (docs, dirs, dialect, generation) = {
        let s = lock(state);
        (s.docs.clone(), projects(&s.projects, &s.docs), s.dialect, s.generation)
    };
    let mut all: BTreeMap<PathBuf, Vec<Value>> = BTreeMap::new();
    let mut analyses = vec![];
    for dir in &dirs {
        let input = match load(dir, &docs) {
            Ok(x) => x,
            Err(e) => {
                notify(
                    "window/logMessage",
                    json!({ "type": 1, "message": format!("cannot read the files: {e}") }),
                );
                continue;
            }
        };
        if input.files.is_empty() {
            continue;
        }
        // The settings of a project have priority over those of the editor
        let dialect = input.output.dialect.unwrap_or(dialect);
        let (found, checked) = check(&input, dialect);
        let Input { paths, files, .. } = input;
        for f in &found {
            let path = &paths[f.diagnostic.span.file];
            all.entry(path.clone()).or_default().push(to_lsp(f, &paths, &files, &docs));
        }
        if let Some((program, proof)) = checked {
            analyses.push((
                dir.clone(),
                Analysis {
                    paths,
                    files,
                    functions: program
                        .functions
                        .iter()
                        .map(|f| prove::prove_for(&f.program, dialect.product_scale()))
                        .collect(),
                    program,
                    proof,
                },
            ));
        }
    }
    let mut s = lock(state);
    if s.generation != generation {
        // Something changed during the proof. Leave it to the next one
        return;
    }
    s.analyses.retain(|d, _| dirs.contains(d));
    s.analyses.extend(analyses);
    // Send an empty list for files that are now fine, to clear their problems
    let now: BTreeSet<PathBuf> = all.keys().cloned().chain(docs.keys().cloned()).collect();
    let before = std::mem::replace(&mut s.published, all.keys().cloned().collect());
    for path in now.union(&before) {
        let mut params = json!({
            "uri": uri(path, &docs),
            "diagnostics": all.remove(path).unwrap_or_default(),
        });
        if let Some(d) = docs.get(path) {
            params["version"] = d.version.clone();
        }
        notify("textDocument/publishDiagnostics", params);
    }
}

fn uri(path: &Path, docs: &HashMap<PathBuf, Doc>) -> String {
    docs.get(path).map_or_else(|| to_uri(path), |d| d.uri.clone())
}

fn to_lsp(f: &Finding, paths: &[PathBuf], files: &[SourceFile], docs: &HashMap<PathBuf, Doc>) -> Value {
    let d = &f.diagnostic;
    let mut message = d.message.clone();
    for n in &d.notes {
        message += &format!("\n- {n}");
    }
    for p in f.places.iter().filter(|p| !p.advice.is_empty()) {
        message += &format!("\n\n{}", p.advice.trim_end());
    }
    if !f.example.is_empty() {
        message += &format!("\n\n{}", f.example.trim_end());
    }
    let related: Vec<Value> = f
        .places
        .iter()
        .map(|p| {
            json!({
                "location": {
                    "uri": uri(&paths[p.span.file], docs),
                    "range": range(&files[p.span.file].text, p.span),
                },
                "message": p.message,
            })
        })
        .collect();
    json!({
        "range": range(&files[d.span.file].text, d.span),
        "severity": if f.is_note() { 3 } else if f.is_warning() { 2 } else { 1 },
        "source": NAME,
        "message": message,
        "relatedInformation": related,
    })
}

// ---------------------------------------------------------------- At the cursor

/// What is under the cursor
enum Target {
    Rel(RelId, Span),
    Claim(RelId, usize),
    /// A function name or call
    Function(usize, Span),
    FunctionClaim(usize, usize),
}

fn contains(span: Span, file: usize, at: usize) -> bool {
    span.file == file && span.start <= at && at <= span.end
}

/// Whether the text is still the same as when it was parsed
fn fresh(s: &State, a: &Analysis, file: usize) -> bool {
    s.docs.get(&a.paths[file]).is_none_or(|d| d.text == a.files[file].text)
}

fn word(text: &str, at: usize) -> Span {
    let part = |c: &char| c.is_alphanumeric() || *c == '_';
    let len = |c: char| c.len_utf8();
    Span {
        file: 0,
        start: at - text[..at].chars().rev().take_while(part).map(len).sum::<usize>(),
        end: at + text[at..].chars().take_while(part).map(len).sum::<usize>(),
    }
}

fn target<'a>(s: &'a State, params: &Value) -> Option<(&'a Analysis, usize, Target)> {
    let path = to_path(params["textDocument"]["uri"].as_str()?)?;
    let (a, file) = s
        .analyses
        .values()
        .find_map(|a| Some((a, a.paths.iter().position(|p| *p == path)?)))?;
    if !fresh(s, a, file) {
        return None;
    }
    let text = &a.files[file].text;
    let at = offset(text, &params["position"])?;
    let p = &a.program;
    if let Some((span, f)) = p.calls.iter().find(|(s, _)| contains(*s, file, at)) {
        return Some((a, file, Target::Function(*f, *span)));
    }
    for (i, f) in p.functions.iter().enumerate() {
        if contains(f.span, file, at) {
            return Some((a, file, Target::Function(i, f.span)));
        }
        if let Some(n) = f.program.rels[1].claims.iter().position(|c| contains(c.span, file, at)) {
            return Some((a, file, Target::FunctionClaim(i, n)));
        }
    }
    for (r, rel) in p.rels.iter().enumerate() {
        if !rel.is_part() && contains(rel.span, file, at) {
            return Some((a, file, Target::Rel(r, rel.span)));
        }
        let tables = rel.written().into_iter().flat_map(|q| &q.tables);
        if let Some(t) = tables.into_iter().find(|t| contains(t.span, file, at)) {
            return Some((a, file, Target::Rel(t.rel, t.span)));
        }
        let Some(n) = rel.claims.iter().position(|c| contains(c.span, file, at)) else {
            continue;
        };
        // The orders in `sum(orders.amount)`, and the table after `references` or `covers`
        let w = word(text, at);
        if let Some(t) = rel.claims[n].kind.other()
            && text[w.start..w.end].eq_ignore_ascii_case(p.rels[t].short_name())
        {
            return Some((a, file, Target::Rel(t, Span { file, ..w })));
        }
        return Some((a, file, Target::Claim(r, n)));
    }
    None
}

fn definition(s: &State, params: &Value) -> Option<Value> {
    let (a, _, target) = target(s, params)?;
    let span = match target {
        Target::Rel(r, _) => a.program.rels[r].span,
        Target::Function(f, _) => a.program.functions[f].span,
        Target::Claim(..) | Target::FunctionClaim(..) => return None,
    };
    if !fresh(s, a, span.file) {
        return None;
    }
    Some(json!({
        "uri": uri(&a.paths[span.file], &s.docs),
        "range": range(&a.files[span.file].text, span),
    }))
}

fn hover(s: &State, params: &Value) -> Option<Value> {
    let (a, file, target) = target(s, params)?;
    let (span, text) = match target {
        Target::Rel(r, span) => (span, describe(a, r)),
        Target::Claim(r, n) => (a.program.rels[r].claims[n].span, status(&a.program, &a.proof, r, n)),
        Target::Function(f, span) => (span, describe_function(&a.program.functions[f], &a.functions[f])),
        Target::FunctionClaim(f, n) => {
            let p = &a.program.functions[f].program;
            (p.rels[1].claims[n].span, status(p, &a.functions[f], 1, n))
        }
    };
    Some(json!({
        "contents": { "kind": "markdown", "value": text },
        "range": range(&a.files[file].text, span),
    }))
}

fn mark(o: &Outcome) -> &'static str {
    match o {
        Outcome::Proven(d) if d.is_empty() => "proven",
        Outcome::Proven(_) => "conditional",
        Outcome::Tested => "tested",
        Outcome::Unproven(_) => "unproven",
    }
}

fn status(p: &Program, proof: &Proof, r: RelId, n: usize) -> String {
    let o = &proof.outcomes[r][n];
    let mut s = format!("**{}** `{}`", mark(o), p.claim_text(r, &p.rels[r].claims[n]));
    match o {
        Outcome::Proven(deps) if !deps.is_empty() => {
            s += "\n\nHolds only if these tests pass:\n";
            for (t, m) in deps {
                s += &format!("\n- `{}`: `{}`", report::full_name(p, *t), p.claim_text(*t, &p.rels[*t].claims[*m]));
            }
        }
        Outcome::Tested => s += "\n\nNot proven. The test SQL written by `build` checks it on the real data.",
        _ => {}
    }
    s
}

fn describe_function(f: &Function, proof: &Proof) -> String {
    let params: Vec<_> = f.params.iter().map(|c| format!("{} {}", c.name, c.ty.name())).collect();
    let mut s = format!("**function** `{}({}) returns {}`\n\n", f.name, params.join(", "), f.returns.name());
    for (c, o) in f.program.rels[1].claims.iter().zip(&proof.outcomes[1]) {
        s += &format!("- {}: `{}`\n", mark(o), f.program.claim_text(1, c));
    }
    s
}

fn describe(a: &Analysis, r: RelId) -> String {
    let p = &a.program;
    let rel = &p.rels[r];
    let mut s = format!(
        "**{}** `{}`{}\n",
        report::kind_name(p, r),
        report::full_name(p, r),
        report::storage(p, r)
    );
    s.extend(rel.docs.table.iter().map(|d| format!("\n{d}\n")));
    let about = |c: usize| rel.docs.column(c).unwrap_or("").replace('|', "\\|").replace(['\n', '\r'], " ");
    if let RelKind::Source {
        table,
        grain,
        not_null,
        references,
        ..
    } = &rel.kind
    {
        let grain = grain
            .as_ref()
            .map(|g| g.iter().map(|c| rel.cols[*c].name.as_str()).collect::<Vec<_>>().join(", "));
        let from = match rel.csv() {
            Some(f) => format!("file `{}` (rows: {})", f.path, f.rows.len()),
            None => format!("table `{}`", table.join(".")),
        };
        s += &format!("\n{from}, grain `{}`\n", grain.unwrap_or("unknown".into()));
        s += "\n| column | type | | |\n|---|---|---|---|\n";
        for (i, ((c, n), x)) in rel.cols.iter().zip(not_null).zip(references).enumerate() {
            let mut notes: Vec<String> = n.then(|| "not null".into()).into_iter().collect();
            notes.extend(x.map(|(t, _)| format!("references `{}`", p.rels[t].name)));
            s += &format!("| `{}` | {} | {} | {} |\n", c.name, rel.type_text(i), notes.join(", "), about(i));
        }
        return s;
    }
    s += "\n| column | type | |\n|---|---|---|\n";
    for (i, c) in rel.cols.iter().enumerate() {
        s += &format!("| `{}` | {} | {} |\n", c.name, c.ty.name(), about(i));
    }
    s += "\n";
    for (c, o) in rel.claims.iter().zip(&a.proof.outcomes[r]) {
        s += &format!("- {}: `{}`\n", mark(o), p.claim_text(r, c));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_use_utf16() {
        let text = "a\nあ𠮷b\n";
        let b = text.find('b').unwrap();
        let p = position(text, b);
        assert_eq!(p, json!({ "line": 1, "character": 3 }));
        assert_eq!(offset(text, &p), Some(b));
        // A column past the end of the line means the end of the line
        assert_eq!(offset(text, &json!({ "line": 0, "character": 99 })), Some(1));
        assert_eq!(offset(text, &json!({ "line": 9, "character": 0 })), None);
    }

    #[test]
    fn uris() {
        let p = PathBuf::from("/tmp/売上 #1/a.sqpt");
        assert_eq!(to_path(&to_uri(&p)), Some(p));
        assert_eq!(to_path("file:///a%20b.sqpt"), Some("/a b.sqpt".into()));
        assert_eq!(normalize(Path::new("/a/./b/../c")).to_str(), Some("/a/c"));
        assert_eq!(to_path("untitled:Untitled-1"), None);
    }

    /// Unfinished text must not crash the server or take a long time
    #[test]
    fn half_written_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let mut paths = vec![];
        project::walk(&root, &mut paths, &mut vec![]).unwrap();
        assert!(paths.len() >= 6);
        std::thread::scope(|scope| {
            for path in &paths {
                scope.spawn(move || {
                    let text = std::fs::read_to_string(path).unwrap();
                    let ends = text.char_indices().map(|(i, _)| i);
                    let mut cases: Vec<String> = ends.clone().map(|i| text[..i].to_string()).collect();
                    // Remove one word
                    let starts = ends.filter(|i| word(&text, *i).start == *i && word(&text, *i).end > *i);
                    cases.extend(starts.map(|i| format!("{}{}", &text[..i], &text[word(&text, i).end..])));
                    for text in cases {
                        let files = [SourceFile {
                            name: "a".into(),
                            text: text.clone(),
                        }];
                        let start = std::time::Instant::now();
                        let (found, _) = check(&Input::new(vec![], files.to_vec()), dialect::ALL[0]);
                        for f in &found {
                            to_lsp(f, std::slice::from_ref(path), &files, &HashMap::new());
                        }
                        let time = start.elapsed();
                        assert!(time < Duration::from_secs(5), "{time:?}\n{text}");
                    }
                });
            }
        });
    }
}
