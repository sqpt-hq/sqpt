mod duckdb;
mod exec;
mod lsp;
mod render;
mod report;

use sqpt_core::dialect::{self, Dialect};
use sqpt_core::emit::{self, Emitter};
use sqpt_core::{EXTENSION, NAME, ir::*, prove, resolve};
use sqpt_syntax::{Diagnostic, SourceFile, parse};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// 終了コード
const UNPROVEN: u8 = 1;
const ERROR: u8 = 2;

/// 証明を行うスレッドのスタックの大きさ
const STACK: usize = 64 << 20;

#[derive(PartialEq)]
enum Mode {
    Check,
    Build,
    Run,
    /// 表示するモデルの名前
    Show(String),
}

struct Args {
    mode: Mode,
    strict: bool,
    /// `--dialect all` なら全方言。build では1つだけ
    dialects: Vec<&'static dyn Dialect>,
    schema: Option<String>,
    out: PathBuf,
    /// `run` と `show` で使うデータベースのファイル
    database: PathBuf,
    paths: Vec<PathBuf>,
}

fn usage() -> String {
    format!(
        "使い方:
  {NAME} check [オプション] [パス...]  契約を証明する
  {NAME} build [オプション] [パス...]  すべて証明できたら SQL を出力する
  {NAME} run --database FILE [オプション] [パス...]
                                      すべて証明できたら、データが source の宣言と合うことを確かめ、ビューやテーブルを作る
  {NAME} show --database FILE [オプション] モデル [パス...]
                                      同じことを確かめ、モデルの結果を表示する（データベースは変えない）
  {NAME} lsp                          エディタ用のサーバーを標準入出力で動かす

パスには .{EXTENSION} ファイルかディレクトリを指定する（省略時は今のディレクトリ）
  --database FILE DuckDB のファイル（run と show だけ。必須）
  --strict        `tested` の契約が1件でもあれば失敗にする
  --dialect NAME  SQL の方言: {}（省略時は {}）
                  check では `all` も使え、方言ごとの違いを比べる
  --schema NAME   ビューやテーブルを作るスキーマ（BigQuery ではデータセット。build に必須）
  --out DIR       出力先（build だけ。省略時は {NAME}-out）

`run` と `show` には `duckdb` コマンドが必要で、今は DuckDB だけに対応している

終了コード: 0 成功 / 1 未証明、またはデータが宣言や契約と合わない / 2 構文・型・データベースなどのエラー",
        dialect_names(),
        dialect::ALL[0].name()
    )
}

fn dialect_names() -> String {
    dialect::ALL.map(|d| d.name()).join(" / ")
}

fn valid_schema(s: &str) -> bool {
    s.split('.').count() <= 2
        && s.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args_os().skip(1);
    let command = match it.next().as_ref().and_then(|s| s.to_str()) {
        Some(c @ ("check" | "build" | "run" | "show")) => c.to_string(),
        Some("--help" | "-h" | "help") => {
            println!("{}", usage());
            std::process::exit(0);
        }
        _ => return Err(usage()),
    };
    let (build, executes) = (command == "build", matches!(command.as_str(), "run" | "show"));
    let mut database = None;
    let mut a = Args {
        mode: Mode::Check,
        strict: false,
        dialects: vec![dialect::ALL[0]],
        schema: None,
        out: format!("{NAME}-out").into(),
        database: PathBuf::new(),
        paths: vec![],
    };
    while let Some(s) = it.next() {
        match s.to_str() {
            Some("--strict") => a.strict = true,
            Some("--dialect") => {
                let name = it.next().and_then(|s| s.into_string().ok()).unwrap_or_default();
                a.dialects = match dialect::find(&name) {
                    Some(d) if executes && d.name() != "duckdb" => return Err(format!("`{command}` は、今は duckdb だけに対応しています")),
                    Some(d) => vec![d],
                    None if name == "all" && command == "check" => dialect::ALL.to_vec(),
                    None if name == "all" => return Err("`--dialect all` は check だけで使えます".into()),
                    None => return Err(format!("方言 `{name}` はありません。使える方言: {}", dialect_names())),
                };
            }
            Some("--schema") if command != "show" => {
                let name = it.next().and_then(|s| s.into_string().ok()).unwrap_or_default();
                if !valid_schema(&name) {
                    return Err(format!("--schema の `{name}` は、スキーマの名前として使えません"));
                }
                a.schema = Some(name);
            }
            Some("--out") if build => a.out = it.next().ok_or("--out には出力先が必要です")?.into(),
            Some("--database") if executes => database = Some(it.next().ok_or("--database にはファイルが必要です")?.into()),
            Some(o) if o.starts_with('-') => return Err(format!("オプション `{o}` はありません\n\n{}", usage())),
            _ => a.paths.push(s.into()),
        }
    }
    if executes {
        a.database = database.ok_or(format!("{command} には、--database で DuckDB のファイルを指定してください"))?;
    }
    a.mode = match command.as_str() {
        "build" => Mode::Build,
        "run" => Mode::Run,
        "show" if a.paths.is_empty() => return Err("show には、表示するモデルの名前が必要です".into()),
        "show" => Mode::Show(a.paths.remove(0).display().to_string()),
        _ => Mode::Check,
    };
    if a.paths.is_empty() {
        a.paths.push(".".into());
    }
    Ok(a)
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some_and(|a| a == "lsp") {
        return lsp::main();
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(ERROR);
        }
    };
    // 式をたどる処理は再帰なので、深い式でもあふれない大きさにする
    let code = std::thread::scope(|s| {
        let thread = std::thread::Builder::new().stack_size(STACK);
        thread.spawn_scoped(s, || run(&args)).expect("スレッドを作る").join()
    });
    // 内部エラーのときも、下で古い SQL を消す
    let code = code.unwrap_or(ERROR);
    if args.mode == Mode::Build && code != 0 {
        // 古い SQL が実行されるのを防ぐ
        match clean(&args.out) {
            Ok(0) => eprintln!("SQL は出力していません"),
            Ok(n) => eprintln!(
                "SQL は出力していません。以前に生成した {n} ファイルを {} から消しました",
                args.out.display()
            ),
            Err(e) => {
                eprintln!("以前に生成した SQL を消せませんでした。古い SQL が残っています: {e}");
                return ExitCode::from(ERROR);
            }
        }
    }
    ExitCode::from(code)
}

fn run(args: &Args) -> u8 {
    let files = match load(&args.paths) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("エラー: {e}");
            return ERROR;
        }
    };
    let program = match compile(&files) {
        Ok(p) => p,
        Err(errors) => {
            for d in &errors {
                eprintln!("{}", render::diagnostic("エラー", &files, d));
            }
            eprintln!("エラー {} 件", errors.len());
            return ERROR;
        }
    };
    if let Mode::Show(name) = &args.mode
        && find_model(&program, name).is_none()
    {
        let models: Vec<_> = exec::models(&program).map(|r| program.rels[r].name.as_str()).collect();
        eprintln!("エラー: モデル `{name}` はありません。あるモデル: {}", models.join(", "));
        return ERROR;
    }
    let proof = prove::prove(&program);
    if !proof.missing_grain.is_empty() {
        for (r, candidates) in &proof.missing_grain {
            eprintln!(
                "{}",
                render::diagnostic("エラー", &files, &report::missing_grain(&program, *r, candidates))
            );
        }
        eprintln!("エラー {} 件", proof.missing_grain.len());
        return ERROR;
    }
    let schema = args.schema.as_deref();
    if let [d] = args.dialects[..] {
        let mut errors = dialect::check(&program, d, schema);
        errors.sort_by_key(|d| (d.span.file, d.span.start));
        if !errors.is_empty() {
            for d in &errors {
                eprintln!("{}", render::diagnostic("エラー", &files, d));
            }
            eprintln!("エラー {} 件", errors.len());
            return ERROR;
        }
        if args.mode == Mode::Build && d.requires_schema() && schema.is_none() {
            eprintln!(
                "エラー: {} では、ビューやテーブルを作る場所を --schema で指定してください",
                d.name()
            );
            return ERROR;
        }
        let summary = report::print(&report::units(&program, d), d, &files, !matches!(args.mode, Mode::Show(_)));
        for w in dialect::warnings(&program, d) {
            eprintln!("{}", render::diagnostic("警告", &files, &w));
        }
        if summary.unproven > 0 {
            return UNPROVEN;
        }
        if args.strict && summary.tested > 0 {
            return strict_failure(summary.tested);
        }
    } else {
        // 誤差のない意味での結果を示してから、方言ごとの違いを比べる
        let exact = dialect::ALL[0];
        let summary = report::print(&report::units(&program, exact), exact, &files, true);
        let (unproven, errors) = report::compare(&program, &args.dialects, schema, &files);
        if errors {
            return ERROR;
        }
        if unproven || summary.unproven > 0 {
            return UNPROVEN;
        }
        if args.strict && summary.tested > 0 {
            return strict_failure(summary.tested);
        }
    }
    let sql = Emitter {
        p: &program,
        d: args.dialects[0],
        schema,
    };
    match &args.mode {
        Mode::Check => return 0,
        Mode::Run => return exec::run(&sql, &args.database, &files),
        Mode::Show(name) => {
            let model = find_model(&program, name).expect("上で確かめた");
            return exec::show(&program, sql.d, model, &args.database, &files);
        }
        Mode::Build => {}
    }
    let (models, tests) = match write_sql(&sql, &args.out) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("エラー: SQL を出力できませんでした: {e}");
            return ERROR;
        }
    };
    println!(
        "{} に SQL を出力しました（モデル {models} 件、テスト {tests} 件）",
        args.out.display()
    );
    if sql.d.name() == "duckdb" {
        eprintln!("{}", duckdb::optimizer_note());
    }
    if !sql.d.verified() {
        eprintln!(
            "注意: {} 向けの出力は公式文書をもとに作ったもので、実際のデータベースではまだ動かしていません",
            sql.d.name()
        );
    }
    0
}

fn find_model(p: &Program, name: &str) -> Option<RelId> {
    exec::models(p).find(|r| p.rels[*r].name == name)
}

fn strict_failure(tested: usize) -> u8 {
    eprintln!("--strict: 証明されていない（tested の）契約が {tested} 件あるので失敗にします");
    UNPROVEN
}

fn compile(files: &[SourceFile]) -> Result<Program, Vec<Diagnostic>> {
    let (mut items, mut errors) = (vec![], vec![]);
    for (i, f) in files.iter().enumerate() {
        match parse(i, &f.text) {
            Ok(v) => items.extend(v),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() { resolve(items) } else { Err(errors) }
}

fn load(paths: &[PathBuf]) -> Result<Vec<SourceFile>, String> {
    let mut found = vec![];
    for p in paths {
        let meta = fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if meta.is_dir() {
            walk(p, &mut found).map_err(|e| format!("{}: {e}", p.display()))?;
        } else {
            found.push(p.clone());
        }
    }
    // 同じファイルを2回読まない
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    if found.is_empty() {
        return Err(format!(".{EXTENSION} ファイルが見つかりません"));
    }
    found
        .into_iter()
        .map(|p| {
            let text = fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            Ok(SourceFile {
                name: p.strip_prefix("./").unwrap_or(&p).display().to_string(),
                text,
            })
        })
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if e.file_type()?.is_dir() {
            walk(&path, out)?;
        } else if path.extension().is_some_and(|x| x == EXTENSION) {
            out.push(path);
        }
    }
    Ok(())
}

const SUBDIRS: [&str; 2] = ["models", "tests"];

fn is_generated(path: &Path) -> std::io::Result<bool> {
    if path.extension().is_none_or(|x| x != "sql") {
        return Ok(false);
    }
    let text = fs::read(path)?;
    Ok(text.split(|b| *b == b'\n').next() == Some(emit::header().as_bytes()))
}

/// 自分が付けたヘッダーのあるファイルだけを消す
fn clean(out: &Path) -> std::io::Result<usize> {
    let mut n = 0;
    for sub in SUBDIRS {
        let entries = match fs::read_dir(out.join(sub)) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for e in entries {
            let e = e?;
            if e.file_type()?.is_file() && is_generated(&e.path())? {
                fs::remove_file(e.path())?;
                n += 1;
            }
        }
    }
    Ok(n)
}

fn write_sql(sql: &Emitter, out: &Path) -> std::io::Result<(usize, usize)> {
    let p = sql.p;
    clean(out)?;
    for sub in SUBDIRS {
        fs::create_dir_all(out.join(sub))?;
    }
    let write = |sub: &str, name: String, body: String| {
        // ヘッダーのない同名ファイルは利用者のものなので、上書きしない
        let mut f =
            fs::File::create_new(out.join(sub).join(&name)).map_err(|e| std::io::Error::new(e.kind(), format!("{sub}/{name}: {e}")))?;
        std::io::Write::write_all(&mut f, format!("{}\n{body}", emit::header()).as_bytes())
    };
    let (mut models, mut tests) = (0, 0);
    for (r, rel) in p.rels.iter().enumerate() {
        match &rel.kind {
            RelKind::Source { .. } => {
                for t in sql.source_tests(r) {
                    tests += 1;
                    write(
                        "tests",
                        format!("source_{}__{}.sql", rel.name, t.name),
                        format!("-- 証明の前提: source {} の {}\n-- 0行なら合格\n{};\n", rel.name, t.text, t.sql),
                    )?;
                }
            }
            RelKind::Cte { .. } | RelKind::Part { .. } => {}
            RelKind::Model { .. } => {
                models += 1;
                // 番号順に実行すれば、参照先が先に作られる
                write("models", format!("{models:03}_{}.sql", rel.name), sql.create_sql(r))?;
                for t in sql.claim_tests(r) {
                    tests += 1;
                    write(
                        "tests",
                        format!("model_{}__{}.sql", t.owner, t.number),
                        format!("-- {}: {}\n-- 0行なら合格\n{};\n", t.owner, t.text, t.sql),
                    )?;
                }
            }
        }
    }
    Ok((models, tests))
}
