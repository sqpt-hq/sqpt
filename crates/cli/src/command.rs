//! The commands that prove contracts: `check`, `build`, `docs`, `run` and `show`.
//!
//! `run` has the steps that they share, in a fixed order. Each command only says how it differs, and what to do with a proven program.
//! To add a command, implement `Command`, describe it in `help`, and create it in `args`.

use crate::args;
use crate::docs::Catalog;
use crate::project::{self, Env, Input, Output};
use crate::report::Unit;
use crate::sql_files::Written;
use crate::{ERROR, UNPROVEN, browser, docs, exec, render, report, sql_files};
use sqpt_core::dialect::{self, Dialect};
use sqpt_core::emit::Emitter;
use sqpt_core::{EXTENSIONS, ir::*};
use sqpt_syntax::{Diagnostic, SourceFile};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

/// How a command uses the schema of the views and tables
#[derive(Clone, Copy, PartialEq)]
pub enum Schema {
    /// Creates something there, so it must be known
    Needed,
    /// Only shows it
    Shown,
    Ignored,
}

/// Everything about a program whose contracts are proven for one dialect
pub struct Proven<'a> {
    pub sql: Emitter<'a>,
    pub units: Vec<Unit<'a>>,
    pub files: &'a [SourceFile],
}

pub trait Command: Sync {
    fn schema(&self) -> Schema;

    /// The database to connect to
    fn database(&self) -> Option<&OsStr> {
        None
    }

    /// Whether to list the contracts that are proven, and not only the problems
    fn lists_contracts(&self) -> bool {
        true
    }

    /// Whether it checks the `tested` contracts on the real data
    fn runs_tests(&self) -> bool {
        false
    }

    /// Finds mistakes in the arguments before the proof
    fn check_arguments(&self, _: &Program) -> Result<(), String> {
        Ok(())
    }

    /// Runs only if every contract is proven. Returns the exit code
    fn execute(&self, proven: &Proven) -> u8;

    /// Runs if anything failed. Returns the exit code
    fn after_failure(&self, code: u8) -> u8 {
        code
    }
}

pub struct Check;

pub struct Build {
    pub out: PathBuf,
    /// Do the checks of a source that look at single rows in one query
    pub combine: bool,
}

pub struct Docs {
    pub out: PathBuf,
    pub title: String,
    /// Show the website in the web browser
    pub open: bool,
}

pub struct Run {
    /// A file for DuckDB, or what to pass to `psql -d` for PostgreSQL
    pub database: OsString,
    /// Also check proven contracts on the real data
    pub verify: bool,
    pub combine: bool,
}

pub struct Show {
    pub database: OsString,
    pub model: String,
    pub combine: bool,
}

impl Command for Check {
    fn schema(&self) -> Schema {
        Schema::Shown
    }
    fn execute(&self, _: &Proven) -> u8 {
        0
    }
}

impl Command for Build {
    fn schema(&self) -> Schema {
        Schema::Needed
    }

    fn execute(&self, Proven { sql, .. }: &Proven) -> u8 {
        let Written { files, models, tests } = match sql_files::write(sql, &self.out, self.combine) {
            Ok(n) => n,
            Err(e) => return error(&format!("cannot write the SQL: {e}")),
        };
        let files = if files > 0 {
            format!("tables from files: {files}, ")
        } else {
            String::new()
        };
        println!("wrote SQL to {} ({files}models: {models}, tests: {tests})", self.out.display());
        if let Some(s) = sql.schema {
            println!("the SQL creates the views and tables in the schema {s}");
        }
        if let Some(note) = exec::sql_note(sql.d) {
            eprintln!("{note}");
        }
        if !sql.d.verified() {
            eprintln!(
                "note: the output for {} is based on its documentation and has not been run on a real database yet",
                sql.d.name()
            );
        }
        0
    }

    /// Prevents old SQL from being run
    fn after_failure(&self, code: u8) -> u8 {
        match sql_files::clean(&self.out) {
            Ok(0) => eprintln!("no SQL was written"),
            Ok(n) => eprintln!(
                "no SQL was written. Removed {n} previously generated files from {}",
                self.out.display()
            ),
            Err(e) => {
                eprintln!("cannot remove the previously generated SQL. Old SQL files remain: {e}");
                return ERROR;
            }
        }
        code
    }
}

impl Command for Docs {
    fn schema(&self) -> Schema {
        Schema::Shown
    }

    fn lists_contracts(&self) -> bool {
        false
    }

    fn execute(&self, Proven { sql, units, files }: &Proven) -> u8 {
        let proofs: Vec<_> = units.iter().map(|u| &u.proof).collect();
        let catalog = Catalog::new(sql, &proofs, files, self.title.clone());
        if let Err(e) = docs::write(&self.out, &docs::files(&catalog)) {
            return error(&format!("cannot write the documentation: {e}"));
        }
        let index = self.out.join("index.html");
        let (described, all) = catalog.described();
        println!(
            "wrote the documentation to {} (tables: {}, functions: {}). Open {}",
            self.out.display(),
            catalog.tables.len(),
            catalog.functions.len(),
            index.display()
        );
        println!("columns with a description: {described} of {all}");
        eprintln!(
            "note: the pages contain the names of tables and columns, conditions and SQL. Check who can read them before you publish them"
        );
        // The website is complete, so this is not an error. A server may have no browser
        if self.open
            && let Err(e) = browser::open(&index)
        {
            eprintln!("note: cannot open the web browser: {e}");
        }
        0
    }
}

impl Command for Run {
    fn schema(&self) -> Schema {
        Schema::Needed
    }
    fn database(&self) -> Option<&OsStr> {
        Some(&self.database)
    }
    fn runs_tests(&self) -> bool {
        true
    }
    fn execute(&self, Proven { sql, files, .. }: &Proven) -> u8 {
        exec::run(sql, &self.database, self.verify, self.combine, files)
    }
}

impl Show {
    fn find(&self, p: &Program) -> Option<RelId> {
        // `facts/orders`, `/facts/orders` and `facts__orders` are the same
        let name = sql_name(&self.model);
        exec::models(p).find(|r| p.rels[*r].sql_name() == name)
    }
}

impl Command for Show {
    /// The result of a model does not depend on where it would be saved
    fn schema(&self) -> Schema {
        Schema::Ignored
    }
    fn database(&self) -> Option<&OsStr> {
        Some(&self.database)
    }
    fn lists_contracts(&self) -> bool {
        false
    }
    fn check_arguments(&self, p: &Program) -> Result<(), String> {
        if self.find(p).is_some() {
            return Ok(());
        }
        let models: Vec<_> = exec::models(p).map(|r| p.rels[r].name.as_str()).collect();
        Err(format!(
            "there is no model `{}`. Available models: {}",
            self.model,
            models.join(", ")
        ))
    }
    fn execute(&self, Proven { sql, files, .. }: &Proven) -> u8 {
        let model = self.find(sql.p).expect("checked in check_arguments");
        exec::show(sql, model, &self.database, self.combine, files)
    }
}

fn error(message: &str) -> u8 {
    eprintln!("error: {message}");
    ERROR
}

fn errors<'a>(files: &[SourceFile], list: impl ExactSizeIterator<Item = &'a Diagnostic>) -> Stop {
    let n = list.len();
    for d in list {
        eprintln!("{}", render::diagnostic("error", files, d));
    }
    Stop {
        code: ERROR,
        why: format!("{n} {}", if n == 1 { "error" } else { "errors" }),
    }
}

/// Why a command ended early. The step that failed has already shown the details
struct Stop {
    code: u8,
    /// What to say at the end
    why: String,
}

/// The exit code of a single error
impl From<u8> for Stop {
    fn from(code: u8) -> Stop {
        Stop {
            code,
            why: "1 error".into(),
        }
    }
}

fn unproven(why: String) -> Stop {
    Stop { code: UNPROVEN, why }
}

/// Reads the files, proves the contracts, and then executes the command. Returns the exit code
pub fn run(args: &args::Input, command: &dyn Command) -> u8 {
    // Commands that change something also clean up after an internal error
    let result = catch_unwind(AssertUnwindSafe(|| prove_and_execute(args, command)));
    let stop = match result.unwrap_or_else(|_| Err(ERROR.into())) {
        Ok(good) => {
            if command.lists_contracts() {
                println!("\n{} passed: {good}", report::GOOD);
            }
            return 0;
        }
        Err(stop) => stop,
    };
    let code = command.after_failure(stop.code);
    let line = format!("\n{} failed: {}", report::BAD, stop.why);
    if command.lists_contracts() {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
    code
}

/// Returns what to say at the end
fn prove_and_execute(args: &args::Input, command: &dyn Command) -> Result<String, Stop> {
    let input = load(args).map_err(|e| error(&e))?;
    let files = &input.files;
    let mut program = input.compile().map_err(|e| errors(files, e.iter()))?;
    if let Some(e) = input.output.unknown_source(&program) {
        return Err(error(&e).into());
    }
    let target = Target::choose(args, command, &input.output).map_err(|e| error(&e))?;
    if let Some(env) = target.env {
        env.apply(&mut program);
        for (from, to) in &env.sources {
            eprintln!("note: sources read the schema {to} instead of {from}");
        }
    }
    command.check_arguments(&program).map_err(|e| error(&e))?;
    let only = if let [d] = target.dialects[..] { Some(d) } else { None };
    let found = report::errors(&program, only.map(|d| (d, target.schema)));
    if !found.is_empty() {
        return Err(errors(files, found.iter()));
    }
    let Some(d) = only else {
        return compare(args, &program, &target, files);
    };
    if command.schema() == Schema::Needed && d.requires_schema() && target.schema.is_none() {
        return Err(error(&format!(
            "{} needs a schema, to know where to create the views and tables. Give it with --schema, or in the settings of a project",
            d.name()
        ))
        .into());
    }
    let units = report::units(&program, d);
    let summary = report::print(&units, d, files, command.lists_contracts());
    for w in dialect::warnings(&program, d) {
        eprintln!("{}", render::diagnostic("warning", files, &w));
    }
    accept(&summary, args.strict)?;
    let sql = Emitter {
        p: &program,
        d,
        schema: target.schema,
    };
    match command.execute(&Proven { sql, units, files }) {
        0 => Ok(summary.good(command.runs_tests())),
        UNPROVEN => Err(unproven("the real data does not match".into())),
        code => Err(code.into()),
    }
}

/// `check --dialect all`: shows the result with exact arithmetic first, and then what changes between the dialects
fn compare(args: &args::Input, p: &Program, target: &Target, files: &[SourceFile]) -> Result<String, Stop> {
    let exact = dialect::ALL[0];
    let mut units = report::units(p, exact);
    report::suggest_for_all(&mut units, &target.dialects);
    let summary = report::print(&units, exact, files, true);
    let (not_everywhere, errors) = report::compare(p, &target.dialects, target.schema, files);
    if errors {
        return Err(Stop {
            code: ERROR,
            why: "not every dialect supports this SQL".into(),
        });
    }
    accept(&summary, args.strict)?;
    if not_everywhere {
        return Err(unproven("not every contract is proven on every dialect".into()));
    }
    Ok(summary.good(false))
}

fn accept(summary: &report::Summary, strict: bool) -> Result<(), Stop> {
    if summary.failed() {
        return Err(unproven(summary.problems()));
    }
    if strict && summary.contracts.tested > 0 {
        return Err(unproven(format!(
            "with --strict, `tested` contracts are not allowed ({})",
            summary.contracts.tested
        )));
    }
    Ok(())
}

/// The dialects, the schema and the environment to use
struct Target<'a> {
    dialects: Vec<&'static dyn Dialect>,
    schema: Option<&'a str>,
    env: Option<&'a Env>,
}

impl<'a> Target<'a> {
    /// Options have priority over the settings of the project
    fn choose(args: &'a args::Input, command: &dyn Command, settings: &'a Output) -> Result<Target<'a>, String> {
        let dialects = match args.dialects[..] {
            [] => vec![settings.dialect.unwrap_or(dialect::ALL[0])],
            _ => args.dialects.clone(),
        };
        if let Some(database) = command.database() {
            exec::check_database(dialects[0], database)?;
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
            _ if command.schema() == Schema::Ignored => None,
            (Some(s), _) => Some(s.as_str()),
            (None, Some(e)) => Some(e.schema.as_str()),
            (None, None) => settings.schema.as_deref(),
        };
        if schema.is_none() && !settings.envs.is_empty() && command.schema() == Schema::Needed {
            return Err(format!(
                "choose an environment with --env ({}), because {} has no `schema` for all of them",
                known(),
                project::CONFIG
            ));
        }
        Ok(Target { dialects, schema, env })
    }
}

fn load(args: &args::Input) -> Result<Input, String> {
    let Some(root) = &args.project else {
        return load_files(&args.paths);
    };
    let input = project::load(root, &|p| fs::read_to_string(p), &[])?;
    if input.files.is_empty() {
        return Err(format!(
            "the project has no {} files yet\n\n{}",
            project::show_extensions(input.extensions),
            project::first_step(&input.sqls, input.extensions[0])
        ));
    }
    Ok(input)
}

fn load_files(paths: &[PathBuf]) -> Result<Input, String> {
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
    let mut seen = HashSet::new();
    found.retain(|p| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    if found.is_empty() {
        // Full paths, because the current directory may not be the one that the user thinks of
        let full = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone()).display().to_string();
        let dirs: Vec<_> = paths.iter().map(full).collect();
        let extensions = project::show_extensions(&EXTENSIONS);
        return Err(format!("no {extensions} files found in {}", dirs.join(", ")));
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
    let mut input = Input::new(found, files);
    input.read_data(None);
    Ok(input)
}
