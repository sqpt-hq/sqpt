mod catalog;
mod docs;
mod duckdb;
mod exec;
mod lsp;
mod postgres;
mod project;
mod render;
mod report;
mod session;

use catalog::Catalog;
use project::{Env, Input, Output};
use sqpt_core::dialect::{self, Dialect};
use sqpt_core::emit::{self, Emitter, SourceTest};
use sqpt_core::{EXTENSION, NAME, ir::*, prove};
use sqpt_syntax::SourceFile;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Exit codes
const UNPROVEN: u8 = 1;
const ERROR: u8 = 2;

/// The stack size of the thread that runs the proofs
const STACK: usize = 64 << 20;

#[derive(PartialEq)]
enum Mode {
    Check,
    Build,
    Docs,
    Run,
    /// The name of the model to show
    Show(String),
}

struct Args {
    mode: Mode,
    strict: bool,
    /// Also check proven contracts on the real data
    verify: bool,
    /// Do the checks of a source that look at single rows in one query
    combine: bool,
    /// All dialects for `--dialect all`, and empty without the option
    dialects: Vec<&'static dyn Dialect>,
    schema: Option<String>,
    /// The name of an environment in `sqpt.toml`
    env: Option<String>,
    out: PathBuf,
    /// The title of the documentation
    title: Option<String>,
    /// The database for `run` and `show`: a file for DuckDB, or what to pass to `psql -d` for PostgreSQL
    database: OsString,
    /// The directory with `sqpt.toml`. If there is one, `paths` is not used
    project: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

fn usage() -> String {
    format!(
        "Usage:
  {NAME} init [directory]             create the files of a new project
  {NAME} check [options] [path...]  prove the contracts
  {NAME} build [options] [path...]  write SQL if every contract is proven
  {NAME} docs [options] [path...]   write a website about the tables and columns
                                    if every contract is proven
  {NAME} run --database DB [options] [path...]
                                    if every contract is proven, check that the data matches
                                    the source declarations, and create the views and tables
  {NAME} show --database DB [options] MODEL [path...]
                                    do the same checks and show the result of a model
                                    (does not change the database)
  {NAME} lsp                          run the editor server on standard input and output
  {NAME} --version                    show the version

Each path is a .{EXTENSION} file or a directory (default: the current directory)
In a project (a directory with {}), all of its files are used together. Run the command
anywhere inside it without a path, or give the directory of the project
  --database DB   database to use (run and show only, required)
                  duckdb: a file. postgres: a database name or a connection, as in `psql -d`
  --strict        fail if there is any `tested` contract
  --verify        also check the proven contracts on the real data (run only, slower)
  --combine-checks
                  check `not null` and `check` of each source in one query, so that the table
                  is read fewer times (not with check or docs)
  --dialect NAME  SQL dialect: {} (default: {})
                  check also accepts `all`, which compares the dialects
  --schema NAME   schema for the views and tables (a dataset on BigQuery, where build requires it)
  --env NAME      environment in {}, which gives the schemas
  --out DIR       output directory (default: {NAME}-out for build, {NAME}-out/docs for docs)
  --title TEXT    title of the website (docs only, default: the name of the project directory)

`run` and `show` support duckdb and postgres, and need the `duckdb` or `psql` command

Exit codes: 0 success / 1 a contract is unproven, or the data does not match a declaration or contract /
            2 an error in syntax, types, the database and so on",
        project::CONFIG,
        dialect_names(),
        dialect::ALL[0].name(),
        project::CONFIG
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
        Some(c @ ("check" | "build" | "docs" | "run" | "show")) => c.to_string(),
        Some("--help" | "-h" | "help") => {
            println!("{}", usage());
            std::process::exit(0);
        }
        Some("--version" | "-V") => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        _ => return Err(usage()),
    };
    let (writes, executes) = (
        matches!(command.as_str(), "build" | "docs"),
        matches!(command.as_str(), "run" | "show"),
    );
    let (mut database, mut out) = (None, None);
    let mut a = Args {
        mode: Mode::Check,
        strict: false,
        verify: false,
        combine: false,
        dialects: vec![],
        schema: None,
        env: None,
        out: PathBuf::new(),
        title: None,
        database: OsString::new(),
        project: None,
        paths: vec![],
    };
    while let Some(s) = it.next() {
        match s.to_str() {
            Some("--strict") => a.strict = true,
            Some("--verify") if command == "run" => a.verify = true,
            Some("--combine-checks") if !matches!(command.as_str(), "check" | "docs") => a.combine = true,
            Some("--dialect") => {
                let name = it.next().and_then(|s| s.into_string().ok()).unwrap_or_default();
                a.dialects = match dialect::find(&name) {
                    Some(d) => vec![d],
                    None if name == "all" && command == "check" => dialect::ALL.to_vec(),
                    None if name == "all" => return Err("`--dialect all` works only with check".into()),
                    None => return Err(format!("there is no dialect `{name}`. Available dialects: {}", dialect_names())),
                };
            }
            Some("--schema") if command != "show" => {
                let name = it.next().and_then(|s| s.into_string().ok()).unwrap_or_default();
                if !valid_schema(&name) {
                    return Err(format!("--schema: `{name}` cannot be used as a schema name"));
                }
                a.schema = Some(name);
            }
            Some("--env") => {
                a.env = Some(it.next().and_then(|s| s.into_string().ok()).ok_or("--env needs a name")?);
            }
            Some("--out") if writes => out = Some(it.next().ok_or("--out needs a directory")?),
            Some("--title") if command == "docs" => {
                a.title = Some(it.next().and_then(|s| s.into_string().ok()).ok_or("--title needs a text")?);
            }
            Some("--database") if executes => database = Some(it.next().ok_or("--database needs a file or a connection")?),
            Some(o) if o.starts_with('-') => return Err(format!("there is no option `{o}`\n\n{}", usage())),
            _ => a.paths.push(s.into()),
        }
    }
    if executes {
        a.database = database.ok_or(format!("{command} needs a database. Give it with --database"))?;
    }
    a.mode = match command.as_str() {
        "build" => Mode::Build,
        "docs" => Mode::Docs,
        "run" => Mode::Run,
        "show" if a.paths.is_empty() => return Err("show needs the name of a model".into()),
        "show" => Mode::Show(a.paths.remove(0).display().to_string()),
        _ => Mode::Check,
    };
    if a.paths.is_empty() {
        a.project = project::root_from(Path::new("."));
        a.paths.push(".".into());
    }
    for p in &a.paths {
        // Checking only some files of a project would miss the files they refer to
        match project::root_from(p) {
            Some(_) if a.project.is_some() => {}
            Some(_) if a.paths.len() == 1 && project::is_project(p) => a.project = Some(p.clone()),
            Some(root) => {
                return Err(format!(
                    "{} is in a project, where all files are used together. Give only the directory of the project: {}",
                    p.display(),
                    root.display()
                ));
            }
            None => {}
        }
    }
    if a.env.is_some() && a.project.is_none() {
        return Err(format!("--env needs a project, with the environments in {}", project::CONFIG));
    }
    let mut default = PathBuf::from(format!("{NAME}-out"));
    if a.mode == Mode::Docs {
        default.push("docs");
    }
    a.out = match (out, &a.project) {
        (Some(o), _) => o.into(),
        (None, Some(root)) if root != Path::new(".") => root.join(default),
        _ => default,
    };
    Ok(a)
}

/// The dialects, the schema and the environment to use. Options have priority over the settings of the project
#[allow(clippy::type_complexity)]
fn output<'a>(args: &'a Args, settings: &'a Output) -> Result<(Vec<&'static dyn Dialect>, Option<&'a str>, Option<&'a Env>), String> {
    let dialects = match args.dialects[..] {
        [] => vec![settings.dialect.unwrap_or(dialect::ALL[0])],
        _ => args.dialects.clone(),
    };
    let executes = matches!(args.mode, Mode::Run | Mode::Show(_));
    if executes && !exec::supports(dialects[0]) {
        return Err(format!(
            "`run` and `show` do not support {} yet, only duckdb and postgres",
            dialects[0].name()
        ));
    }
    // Do not print the connection, because it may contain a password
    if executes
        && dialects[0].name() == "duckdb"
        && args
            .database
            .to_str()
            .is_some_and(|s| s.starts_with("postgres") && s.contains("://"))
    {
        return Err("--database is a PostgreSQL connection, so add `--dialect postgres`".into());
    }
    let known = || settings.envs.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
    let env = match &args.env {
        None => None,
        Some(_) if settings.envs.is_empty() => return Err(format!("there are no environments in {}", project::CONFIG)),
        Some(e) => match settings.envs.get(e) {
            None => return Err(format!("there is no environment `{e}`. Available environments: {}", known())),
            found => found,
        },
    };
    let schema = match (&args.schema, env) {
        // The result of a model does not depend on where it would be saved
        _ if matches!(args.mode, Mode::Show(_)) => None,
        (Some(s), _) => Some(s.as_str()),
        (None, Some(e)) => Some(e.schema.as_str()),
        (None, None) => settings.schema.as_deref(),
    };
    if schema.is_none() && !settings.envs.is_empty() && matches!(args.mode, Mode::Build | Mode::Run) {
        return Err(format!(
            "choose an environment with --env ({}), because {} has no `schema` for all of them",
            known(),
            project::CONFIG
        ));
    }
    Ok((dialects, schema, env))
}

fn init() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let dir = match &args[..] {
        [] => Path::new(""),
        [d] if !d.to_string_lossy().starts_with('-') => Path::new(d),
        _ => {
            eprintln!("{}", usage());
            return ExitCode::from(if args.iter().any(|a| a == "--help" || a == "-h") {
                0
            } else {
                ERROR
            });
        }
    };
    match project::init(dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(ERROR)
        }
    }
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some_and(|a| a == "lsp") {
        return lsp::main();
    }
    if std::env::args_os().nth(1).is_some_and(|a| a == "init") {
        return init();
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(ERROR);
        }
    };
    // Expressions are processed recursively, so use a stack that is large enough for deep ones
    let code = std::thread::scope(|s| {
        let thread = std::thread::Builder::new().stack_size(STACK);
        thread.spawn_scoped(s, || run(&args)).expect("spawn a thread").join()
    });
    // After an internal error, still remove the old SQL below
    let code = code.unwrap_or(ERROR);
    if args.mode == Mode::Build && code != 0 {
        // Prevents old SQL from being run
        match clean(&args.out) {
            Ok(0) => eprintln!("no SQL was written"),
            Ok(n) => eprintln!(
                "no SQL was written. Removed {n} previously generated files from {}",
                args.out.display()
            ),
            Err(e) => {
                eprintln!("cannot remove the previously generated SQL. Old SQL files remain: {e}");
                return ExitCode::from(ERROR);
            }
        }
    }
    ExitCode::from(code)
}

fn run(args: &Args) -> u8 {
    let loaded = match &args.project {
        Some(root) => project::load(root, &|p| fs::read_to_string(p), &[]).and_then(|i| {
            if i.files.is_empty() {
                Err(format!("the project has no .{EXTENSION} files yet"))
            } else {
                Ok(i)
            }
        }),
        None => load(&args.paths),
    };
    let input = match loaded {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {e}");
            return ERROR;
        }
    };
    let files = &input.files;
    let mut program = match input.compile() {
        Ok(p) => p,
        Err(errors) => {
            for d in &errors {
                eprintln!("{}", render::diagnostic("error", files, d));
            }
            eprintln!("errors: {}", errors.len());
            return ERROR;
        }
    };
    let chosen = match input.output.unknown_source(&program) {
        Some(e) => Err(e),
        None => output(args, &input.output),
    };
    let (dialects, schema, env) = match chosen {
        Ok(x) => x,
        Err(e) => {
            eprintln!("error: {e}");
            return ERROR;
        }
    };
    if let Some(env) = env {
        env.apply(&mut program);
        for (from, to) in &env.sources {
            eprintln!("note: sources read the schema {to} instead of {from}");
        }
    }
    if let Mode::Show(name) = &args.mode
        && find_model(&program, name).is_none()
    {
        let models: Vec<_> = exec::models(&program).map(|r| program.rels[r].name.as_str()).collect();
        eprintln!("error: there is no model `{name}`. Available models: {}", models.join(", "));
        return ERROR;
    }
    let proof = prove::prove(&program);
    if !proof.missing_grain.is_empty() {
        for (r, candidates) in &proof.missing_grain {
            eprintln!(
                "{}",
                render::diagnostic("error", files, &report::missing_grain(&program, *r, candidates))
            );
        }
        eprintln!("errors: {}", proof.missing_grain.len());
        return ERROR;
    }
    if let [d] = dialects[..] {
        let mut errors = dialect::check(&program, d, schema);
        errors.sort_by_key(|d| (d.span.file, d.span.start));
        if !errors.is_empty() {
            for d in &errors {
                eprintln!("{}", render::diagnostic("error", files, d));
            }
            eprintln!("errors: {}", errors.len());
            return ERROR;
        }
        if args.mode == Mode::Build && d.requires_schema() && schema.is_none() {
            eprintln!(
                "error: {} needs a schema, to know where to create the views and tables. Give it with --schema, or in the settings of a project",
                d.name()
            );
            return ERROR;
        }
        let units = report::units(&program, d);
        let summary = report::print(&units, d, files, !matches!(args.mode, Mode::Show(_) | Mode::Docs));
        for w in dialect::warnings(&program, d) {
            eprintln!("{}", render::diagnostic("warning", files, &w));
        }
        if summary.failed() {
            return UNPROVEN;
        }
        if args.strict && summary.tested > 0 {
            return strict_failure(summary.tested);
        }
        if args.mode == Mode::Docs {
            let sql = Emitter { p: &program, d, schema };
            let proofs: Vec<_> = units.iter().map(|u| &u.proof).collect();
            return write_docs(&Catalog::new(&sql, &proofs, files, title(args)), &args.out);
        }
    } else {
        // Show the result with exact arithmetic first, and then compare the dialects
        let exact = dialect::ALL[0];
        let summary = report::print(&report::units(&program, exact), exact, files, true);
        let (unproven, errors) = report::compare(&program, &dialects, schema, files);
        if errors {
            return ERROR;
        }
        if unproven || summary.failed() {
            return UNPROVEN;
        }
        if args.strict && summary.tested > 0 {
            return strict_failure(summary.tested);
        }
    }
    let sql = Emitter {
        p: &program,
        d: dialects[0],
        schema,
    };
    match &args.mode {
        Mode::Check | Mode::Docs => return 0,
        Mode::Run => return exec::run(&sql, &args.database, args.verify, args.combine, files),
        Mode::Show(name) => {
            let model = find_model(&program, name).expect("checked above");
            return exec::show(&program, sql.d, model, &args.database, args.combine, files);
        }
        Mode::Build => {}
    }
    let (models, tests) = match write_sql(&sql, &args.out, args.combine) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: cannot write the SQL: {e}");
            return ERROR;
        }
    };
    println!("wrote SQL to {} (models: {models}, tests: {tests})", args.out.display());
    if let Some(s) = schema {
        println!("the SQL creates the views and tables in the schema {s}");
    }
    if sql.d.name() == "duckdb" {
        eprintln!("{}", duckdb::optimizer_note());
    }
    if !sql.d.verified() {
        eprintln!(
            "note: the output for {} is based on its documentation and has not been run on a real database yet",
            sql.d.name()
        );
    }
    0
}

fn title(args: &Args) -> String {
    let directory = || {
        let path = fs::canonicalize(args.project.as_ref()?).ok()?;
        Some(path.file_name()?.to_string_lossy().into_owned())
    };
    args.title.clone().or_else(directory).unwrap_or("Tables".into())
}

fn write_docs(catalog: &Catalog, out: &Path) -> u8 {
    let files = docs::files(catalog);
    if let Err(e) = docs::write(out, &files) {
        eprintln!("error: cannot write the documentation: {e}");
        return ERROR;
    }
    let (described, all) = catalog.described();
    println!(
        "wrote the documentation to {} (tables: {}, functions: {}). Open {}",
        out.display(),
        catalog.tables.len(),
        catalog.functions.len(),
        out.join("index.html").display()
    );
    println!("columns with a description: {described} of {all}");
    eprintln!(
        "note: the pages contain the names of tables and columns, conditions and SQL. Check who can read them before you publish them"
    );
    0
}

fn find_model(p: &Program, name: &str) -> Option<RelId> {
    // `facts/orders`, `/facts/orders` and `facts__orders` are the same
    let name = sql_name(name);
    exec::models(p).find(|r| p.rels[*r].sql_name() == name)
}

fn strict_failure(tested: usize) -> u8 {
    eprintln!("--strict: failing because {tested} contracts are `tested`, not proven");
    UNPROVEN
}

fn load(paths: &[PathBuf]) -> Result<Input, String> {
    let (mut found, mut nested) = (vec![], vec![]);
    for p in paths {
        let meta = fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if meta.is_dir() {
            project::walk(p, &mut found, &mut nested).map_err(|e| format!("{}: {e}", p.display()))?;
        } else {
            found.push(p.clone());
        }
    }
    if let Some(n) = nested.first() {
        return Err(project::nested_error(n));
    }
    // Do not read the same file twice
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    if found.is_empty() {
        return Err(format!("no .{EXTENSION} files found"));
    }
    let files = found
        .iter()
        .map(|p| {
            let text = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            Ok(SourceFile {
                name: p.strip_prefix("./").unwrap_or(p).display().to_string(),
                text,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Input::new(found, files))
}

const SUBDIRS: [&str; 2] = ["models", "tests"];

fn is_generated(path: &Path) -> std::io::Result<bool> {
    if path.extension().is_none_or(|x| x != "sql") {
        return Ok(false);
    }
    let text = fs::read(path)?;
    Ok(text.split(|b| *b == b'\n').next() == Some(emit::header().as_bytes()))
}

/// Removes only files that have the header written by sqpt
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

fn write_sql(sql: &Emitter, out: &Path, combine: bool) -> std::io::Result<(usize, usize)> {
    let p = sql.p;
    clean(out)?;
    for sub in SUBDIRS {
        fs::create_dir_all(out.join(sub))?;
    }
    let write = |sub: &str, name: String, body: String| {
        // A file with the same name but no header belongs to the user, so it is not overwritten
        let mut f =
            fs::File::create_new(out.join(sub).join(&name)).map_err(|e| std::io::Error::new(e.kind(), format!("{sub}/{name}: {e}")))?;
        std::io::Write::write_all(&mut f, format!("{}\n{body}", emit::header()).as_bytes())
    };
    let (mut models, mut tests) = (0, 0);
    for (r, rel) in p.rels.iter().enumerate() {
        match &rel.kind {
            RelKind::Source { .. } => {
                let mut source_tests = sql.source_tests(r);
                if combine && let Some(combined) = sql.combined_source_test(r, &source_tests) {
                    let (rows, others) = source_tests.into_iter().partition(|t| t.violated.is_some());
                    source_tests = others;
                    tests += 1;
                    let list: String = rows.iter().map(|t: &SourceTest| format!("--   {}: {}\n", t.name, t.text)).collect();
                    write(
                        "tests",
                        format!("source_{}__rows.sql", rel.sql_name()),
                        format!(
                            "-- assumed by the proofs: source {}:\n{list}-- passes if it returns 0 rows. Otherwise it returns the number of violations of each\n{combined};\n",
                            rel.name
                        ),
                    )?;
                }
                for t in source_tests {
                    tests += 1;
                    write(
                        "tests",
                        format!("source_{}__{}.sql", rel.sql_name(), t.name),
                        format!(
                            "-- assumed by the proofs: source {}: {}\n-- passes if it returns 0 rows\n{};\n",
                            rel.name, t.text, t.sql
                        ),
                    )?;
                }
            }
            RelKind::Cte { .. } | RelKind::Part { .. } => {}
            RelKind::Model { .. } => {
                models += 1;
                // In numeric order, each file comes after the ones it refers to
                write("models", format!("{models:03}_{}.sql", rel.sql_name()), sql.create_sql(r))?;
                for t in sql.claim_tests(r, true) {
                    tests += 1;
                    write(
                        "tests",
                        format!("model_{}__{}.sql", sql_name(&t.owner), t.number),
                        format!("-- {}: {}\n-- passes if it returns 0 rows\n{};\n", t.owner, t.text, t.sql),
                    )?;
                }
            }
        }
    }
    Ok((models, tests))
}
