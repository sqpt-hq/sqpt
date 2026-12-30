//! エディタ用のサーバー（Language Server Protocol）。標準入出力で JSON-RPC をやり取りする。
//!
//! 受信は主スレッド、証明は別スレッドで行う。入力が落ち着いてから証明するので、打鍵を待たせない。
//! 定義への移動とカーソルを合わせたときの表示は、最後に解析できた結果のうち、今の文字と一致するファイルだけに使う。

use crate::report::{self, Finding};
use crate::{compile, walk};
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

/// 最後の入力から証明を始めるまでの時間
const QUIET: Duration = Duration::from_millis(200);

/// 開いているファイル
#[derive(Clone)]
struct Doc {
    uri: String,
    text: String,
    version: Value,
}

/// 解析できたプロジェクト
struct Analysis {
    paths: Vec<PathBuf>,
    files: Vec<SourceFile>,
    program: Program,
    proof: Proof,
    /// 関数ごとの証明
    functions: Vec<Proof>,
}

struct State {
    docs: HashMap<PathBuf, Doc>,
    /// 別々に扱うプロジェクトのディレクトリ
    projects: Vec<PathBuf>,
    dialect: &'static dyn Dialect,
    /// 変更のたびに増やす。証明の途中で変わったら、結果を捨てる
    generation: u64,
    analyses: BTreeMap<PathBuf, Analysis>,
    /// 問題を表示しているファイル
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
        // id のないものは通知なので、返事をしない
        if let Some(id) = message.get("id").filter(|_| message.get("method").is_some()) {
            send(&match reply {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
            });
        }
    }
}

// ---------------------------------------------------------------- 通信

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
    // エディタが先に終了したときは、送れなくてよい
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| out.flush());
}

fn notify(method: &str, params: Value) {
    send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
}

// ---------------------------------------------------------------- 場所の変換

/// `file://` の URI をパスにする。ほかの種類（保存していないファイルなど）は None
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
    // Windows の `/c:/...`
    let drive = s.as_bytes().get(2) == Some(&b':');
    Some(PathBuf::from(if drive { &s[1..] } else { &s[..] }))
}

/// `.` と `..` を除く。残すと、エディタが別のファイルとみなす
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

/// バイト位置から、行と UTF-16 での桁へ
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

/// 行と UTF-16 での桁から、バイト位置へ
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

// ---------------------------------------------------------------- 受信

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
                // `examples/*` は、すぐ下のディレクトリをそれぞれ1つのプロジェクトにする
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

/// 通知を反映する。証明し直しが必要なら true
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
            // 全文で受け取ると宣言してある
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

// ---------------------------------------------------------------- 証明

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

/// このファイルが入るプロジェクト。どれにも入らなければ、そのファイルのディレクトリ
fn projects(projects: &[PathBuf], docs: &HashMap<PathBuf, Doc>) -> BTreeSet<PathBuf> {
    let mut all: BTreeSet<PathBuf> = projects.iter().cloned().collect();
    for d in docs.keys() {
        if !projects.iter().any(|p| d.starts_with(p)) {
            all.extend(d.parent().map(Path::to_path_buf));
        }
    }
    all
}

/// `check ディレクトリ` と同じファイル。開いているものは、保存前の文字を使う
fn load(dir: &Path, docs: &HashMap<PathBuf, Doc>) -> io::Result<(Vec<PathBuf>, Vec<SourceFile>)> {
    let mut paths = vec![];
    walk(dir, &mut paths)?;
    let new = docs
        .keys()
        .filter(|d| d.starts_with(dir) && d.extension().is_some_and(|x| x == EXTENSION));
    for d in new {
        if !paths.contains(d) && !d.exists() {
            paths.push(d.clone());
        }
    }
    let files = paths.iter().map(|p| {
        let text = match docs.get(p) {
            Some(d) => d.text.clone(),
            None => std::fs::read_to_string(p).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))?,
        };
        Ok(SourceFile {
            name: p.strip_prefix(dir).unwrap_or(p).display().to_string(),
            text,
        })
    });
    let files = files.collect::<io::Result<_>>()?;
    Ok((paths, files))
}

/// CLI の `check` と同じ順に調べ、同じところで止める
fn check(files: &[SourceFile], d: &'static dyn Dialect) -> (Vec<Finding>, Option<(Program, Proof)>) {
    let error = |d| Finding::new("error", d);
    let program = match compile(files) {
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
    let errors = dialect::check(&program, d, None);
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
        let (paths, files) = match load(dir, &docs) {
            Ok(x) => x,
            Err(e) => {
                notify(
                    "window/logMessage",
                    json!({ "type": 1, "message": format!("cannot read this file: {e}") }),
                );
                continue;
            }
        };
        if files.is_empty() {
            continue;
        }
        let (found, checked) = check(&files, dialect);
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
        // 途中で変わった。次の証明に任せる
        return;
    }
    s.analyses.retain(|d, _| dirs.contains(d));
    s.analyses.extend(analyses);
    // 直ったファイルには、空の一覧を送って表示を消す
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
        "severity": if f.is_warning() { 2 } else { 1 },
        "source": NAME,
        "message": message,
        "relatedInformation": related,
    })
}

// ---------------------------------------------------------------- カーソルの位置

/// カーソルの下にあるもの
enum Target {
    Rel(RelId, Span),
    Claim(RelId, usize),
    /// 関数の名前か呼び出し
    Function(usize, Span),
    FunctionClaim(usize, usize),
}

fn contains(span: Span, file: usize, at: usize) -> bool {
    span.file == file && span.start <= at && at <= span.end
}

/// 今の文字が、解析したときと同じか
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
        let tables = rel.query().into_iter().flat_map(|q| &q.tables);
        if let Some(t) = tables.into_iter().find(|t| contains(t.span, file, at)) {
            return Some((a, file, Target::Rel(t.rel, t.span)));
        }
        let Some(n) = rel.claims.iter().position(|c| contains(c.span, file, at)) else {
            continue;
        };
        // `sum(orders.amount)` の orders
        let w = word(text, at);
        if let ClaimKind::SumEq(_, t, _) = rel.claims[n].kind
            && text[w.start..w.end].eq_ignore_ascii_case(&p.rels[t].name)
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
    let mut s = format!("**{}** `{}`\n", report::kind_name(p, r), report::full_name(p, r));
    if let RelKind::Source {
        table, grain, not_null, ..
    } = &rel.kind
    {
        let grain = grain
            .as_ref()
            .map(|g| g.iter().map(|c| rel.cols[*c].name.as_str()).collect::<Vec<_>>().join(", "));
        s += &format!("\ntable `{}`, grain `{}`\n", table.join("."), grain.unwrap_or("unknown".into()));
        s += "\n| column | type | |\n|---|---|---|\n";
        for (c, n) in rel.cols.iter().zip(not_null) {
            s += &format!("| `{}` | {} | {} |\n", c.name, c.ty.name(), if *n { "not null" } else { "" });
        }
        return s;
    }
    s += "\n| column | type |\n|---|---|\n";
    for c in &rel.cols {
        s += &format!("| `{}` | {} |\n", c.name, c.ty.name());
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
        // 行の長さを超えた桁は、行末にする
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

    /// 書きかけの内容でも、落ちたり長く待たせたりしない
    #[test]
    fn half_written_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let mut paths = vec![];
        walk(&root, &mut paths).unwrap();
        assert!(paths.len() >= 6);
        std::thread::scope(|scope| {
            for path in &paths {
                scope.spawn(move || {
                    let text = std::fs::read_to_string(path).unwrap();
                    let ends = text.char_indices().map(|(i, _)| i);
                    let mut cases: Vec<String> = ends.clone().map(|i| text[..i].to_string()).collect();
                    // 単語を1つ抜く
                    let starts = ends.filter(|i| word(&text, *i).start == *i && word(&text, *i).end > *i);
                    cases.extend(starts.map(|i| format!("{}{}", &text[..i], &text[word(&text, i).end..])));
                    for text in cases {
                        let files = [SourceFile {
                            name: "a".into(),
                            text: text.clone(),
                        }];
                        let start = std::time::Instant::now();
                        let (found, _) = check(&files, dialect::ALL[0]);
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
