//! Reads the files to check. In a project, a directory with `sqpt.toml`, each directory is a namespace.

use sqpt_core::dialect::{self, Dialect};
use sqpt_core::ir::{Program, RelKind};
use sqpt_core::{EXTENSIONS, NAME, csv, resolve, resolve_project};
use sqpt_syntax::ast::Item;
use sqpt_syntax::{Diagnostic, SourceFile, Span, parse};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::{fs, io};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

pub const CONFIG: &str = "sqpt.toml";
/// The directory with the SQPL files, unless the settings give another one
const SQLS: &str = "sqls";
/// The directories below it that `init` creates
const SKELETON: [&str; 3] = ["raw", "facts", "dimensions"];

const TEMPLATE: &str = r#"# The directory with the SQPL files. Each directory below it is a namespace
sqls = "sqls"

# Reads only the files with this extension, for example if another tool uses the other one.
# Without it, both `.sqpl` and `.sqpt` are read
# extension = "sqpl"

# The SQL dialect, and the schema for the views and tables (a dataset on BigQuery)
# dialect = "duckdb"
# schema = "marts"

# Other schemas, for `--env dev`. Nothing else can depend on the environment
# [env.dev]
# schema = "dev"
# [env.dev.source_schemas]
# "shop" = "shop_dev"

# How to save the models in a directory and in all directories below it: "view" or "table".
# If several lines apply to a model, the one for the deepest directory is used.
# Models are views if no line applies. "." means all models. A model can also say it itself,
# with `materialization view` or `materialization table` after its name
[materialization]
# "facts" = "table"
# "facts/daily" = "view"
"#;

const README: &str = "\
Write what you know about the tables of your database, and the queries that use them, in the `.sqpl` files below `sqls`:

- `raw`: each table of the database, and a view that gives its columns clear names
- `facts`: what happened, such as orders or payments
- `dimensions`: what the facts are about, such as customers or products

The directories are only a suggestion.

```sh
sqpt check                          # prove the contracts
sqpt build                          # write the SQL to sqpt-out
sqpt run --database my.duckdb       # create the views and tables
sqpt docs                           # write a website about the tables to sqpt-out/docs
```

See the [documentation of sqpt](https://github.com/sqpt-hq/sqpt#documentation).
";

/// Where `build` and `docs` write
const IGNORED: &str = "/sqpt-out/";

/// What to write first in a project, with the directory of the SQPL files and their extension
pub fn first_step(sqls: &Path, extension: &str) -> String {
    format!(
        "To start, describe a table of your database. For example, in {}:

  source src_orders from orders (
    order_id int not null,
    amount   int check (amount >= 0)
  )
  grain order_id;

  model orders
  grain order_id
  as
  select order_id, amount
  from src_orders;

The quick start explains each part: https://github.com/sqpt-hq/sqpt/blob/main/docs/quickstart.md",
        sqls.join("raw").join(format!("orders.{extension}")).display()
    )
}

/// The files that are checked together. The CSV files of sources come after the source files
pub struct Input {
    pub paths: Vec<PathBuf>,
    pub files: Vec<SourceFile>,
    pub output: Output,
    /// The directory with the source files of a project
    pub sqls: PathBuf,
    /// The extensions of the source files
    pub extensions: &'static [&'static str],
    /// None outside a project
    layout: Option<Layout>,
    /// For each place in a source file that names a CSV file, its index in `files`, or why it cannot be read
    data: HashMap<Span, Result<usize, String>>,
    /// Problems with the settings or directories. If there are any, `files` may contain only the settings
    errors: Vec<Diagnostic>,
}

/// What the project says about the generated SQL
#[derive(Default)]
pub struct Output {
    pub dialect: Option<&'static dyn Dialect>,
    pub schema: Option<String>,
    pub envs: BTreeMap<String, Env>,
}

/// Only the places of tables can differ, so that the queries tested in one environment are those that run in another
pub struct Env {
    pub schema: String,
    /// From the schema that the sources name, in lower case, to the one to read
    pub sources: BTreeMap<String, String>,
}

impl Output {
    /// The error for a source schema in the settings that no source has
    pub fn unknown_source(&self, p: &Program) -> Option<String> {
        let mut used = BTreeSet::new();
        for rel in &p.rels {
            if let RelKind::Source { table, .. } = &rel.kind
                && let [parents @ .., _] = &table[..]
                && !parents.is_empty()
            {
                used.insert(parents.join(".").to_ascii_lowercase());
            }
        }
        let (env, schema) = self
            .envs
            .iter()
            .flat_map(|(n, e)| e.sources.keys().map(move |k| (n, k)))
            .find(|(_, k)| !used.contains(*k))?;
        let used: Vec<_> = used.into_iter().collect();
        Some(format!(
            "`source_schemas` of the environment `{env}` in {CONFIG} has `{schema}`, but no source reads that schema. Schemas in use: {}",
            if used.is_empty() { "none".into() } else { used.join(", ") }
        ))
    }
}

impl Env {
    /// Makes the sources read the tables of this environment
    pub fn apply(&self, p: &mut Program) {
        for rel in &mut p.rels {
            let RelKind::Source { table, .. } = &mut rel.kind else { continue };
            let Some((name, parents)) = table.split_last() else { continue };
            if let Some(to) = self.sources.get(&parents.join(".").to_ascii_lowercase()) {
                *table = to.split('.').chain([name.as_str()]).map(Into::into).collect();
            }
        }
    }
}

/// What the project says about each file
#[derive(Default)]
struct Layout {
    /// The namespace, such as `/facts/daily`
    dirs: Vec<String>,
    /// The path from the project directory
    origins: Vec<String>,
    /// Whether models are saved as tables, unless they say something else
    tables: Vec<bool>,
}

impl Input {
    pub fn new(paths: Vec<PathBuf>, files: Vec<SourceFile>) -> Input {
        Input {
            paths,
            files,
            output: Output::default(),
            sqls: PathBuf::new(),
            extensions: &EXTENSIONS,
            layout: None,
            data: HashMap::new(),
            errors: vec![],
        }
    }

    pub fn compile(&self) -> Result<Program, Vec<Diagnostic>> {
        if !self.errors.is_empty() {
            return Err(self.errors.clone());
        }
        let (mut items, mut errors) = (vec![], vec![]);
        for (i, f) in self.files.iter().enumerate().filter(|(i, _)| !self.is_data(*i)) {
            match parse(i, &f.text) {
                Ok(v) => items.extend(v),
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut program = match &self.layout {
            None => resolve(items)?,
            Some(layout) => {
                let mut program = resolve_project(items, &layout.dirs, &layout.tables)?;
                program.files = layout.origins.clone();
                program
            }
        };
        let errors = csv::load(&mut program, |f| match self.data.get(&f.span) {
            Some(Ok(i)) => Ok((*i, self.files[*i].text.as_str())),
            Some(Err(e)) => Err(e.clone()),
            None => Err(format!("cannot read `{}`", f.path)),
        });
        if errors.is_empty() { Ok(program) } else { Err(errors) }
    }

    fn is_data(&self, file: usize) -> bool {
        self.data.values().any(|i| *i == Ok(file))
    }

    /// Reads the CSV files that the sources name. They must be in `root`, or next to or below the SQPL file if there is no project
    pub fn read_data(&mut self, root: Option<&Path>) {
        let mut found: HashMap<PathBuf, usize> = HashMap::new();
        for i in 0..self.files.len() {
            // `compile` reports the syntax errors
            let Ok(items) = parse(i, &self.files[i].text) else { continue };
            for item in items {
                let Item::Source(s) = item else { continue };
                let Some((name, span)) = s.file else { continue };
                let dir = self.paths[i].parent().unwrap_or(Path::new("")).to_path_buf();
                let path = join(&dir, &name);
                let index = match found.get(&path) {
                    Some(i) => Ok(*i),
                    None => read_csv(&name, &path, root.unwrap_or(&dir)).map(|text| {
                        let shown = path.strip_prefix("./").unwrap_or(&path);
                        // Like the SQPL files, whose names can be relative to the directory that is checked
                        let shown = match self.paths[i].to_string_lossy().strip_suffix(self.files[i].name.as_str()) {
                            Some(start) => path.strip_prefix(start).unwrap_or(shown),
                            None => shown,
                        };
                        let name = shown.display().to_string();
                        self.files.push(SourceFile { name, text });
                        self.paths.push(path.clone());
                        found.insert(path, self.files.len() - 1);
                        self.files.len() - 1
                    }),
                };
                self.data.insert(span, index);
            }
        }
    }
}

/// Adds a path to a directory, without `.` and `..` if possible, so that the same file always has the same path
fn join(dir: &Path, name: &str) -> PathBuf {
    let mut out = dir.to_path_buf();
    for c in Path::new(name).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Reads a CSV file, if it is inside `root`. A project from someone else must not show other files of this computer
fn read_csv(name: &str, path: &Path, root: &Path) -> Result<String, String> {
    if name.contains(['\\', ':']) || name.starts_with('/') {
        return Err(format!(
            "`{name}` must be a path from the directory of this file, with `/` between the names"
        ));
    }
    if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("csv")) {
        return Err(format!("`{name}` is not a .csv file"));
    }
    let failed = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => format!("there is no file `{name}` in the directory of this file"),
        _ => format!("cannot read `{name}`: {e}"),
    };
    let root = if root.as_os_str().is_empty() { Path::new(".") } else { root };
    let real = fs::canonicalize(path).map_err(failed)?;
    if !real.starts_with(fs::canonicalize(root).map_err(failed)?) {
        return Err(format!(
            "`{name}` is outside the project, or outside the directory of this file if there is no project"
        ));
    }
    let meta = fs::metadata(&real).map_err(failed)?;
    if !meta.is_file() {
        return Err(format!("`{name}` is not a file"));
    }
    if meta.len() > csv::MAX_BYTES as u64 {
        return Err(format!(
            "`{name}` has {} bytes, but the limit is {}. Load larger data into the database with another tool",
            meta.len(),
            csv::MAX_BYTES
        ));
    }
    String::from_utf8(fs::read(&real).map_err(failed)?).map_err(|e| {
        let start = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        let line = start.iter().filter(|b| **b == b'\n').count() + 1;
        format!("`{name}` is not UTF-8 (line {line}). Save it again as UTF-8")
    })
}

pub fn is_project(dir: &Path) -> bool {
    dir.join(CONFIG).is_file()
}

/// The project that contains an absolute path
pub fn root(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|d| is_project(d)).map(Into::into)
}

/// The project that contains a path, written relative to the current directory if the path is
pub fn root_from(path: &Path) -> Option<PathBuf> {
    let full = fs::canonicalize(path).ok()?;
    let mut dir = if full.is_dir() {
        path.to_path_buf()
    } else {
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).into()
    };
    let full = if full.is_dir() { &full } else { full.parent()? };
    for d in full.ancestors() {
        if is_project(d) {
            return Some(dir);
        }
        dir = if dir == Path::new(".") { "..".into() } else { dir.join("..") };
    }
    None
}

/// Finds the SQPL files in a directory. Does not go into other projects, and adds their directories to `nested`
pub fn walk(dir: &Path, out: &mut Vec<PathBuf>, nested: &mut Vec<PathBuf>) -> io::Result<()> {
    scan(dir, "", &EXTENSIONS, &mut |path, _, is_dir| {
        if !is_dir {
            out.push(path);
        } else if is_project(&path) {
            nested.push(path);
            return false;
        }
        true
    })
}

pub fn is_source_file(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|x| extensions.iter().any(|e| x == *e))
}

/// What to call source files in a message, such as `.sqpl or .sqpt`
pub fn show_extensions(extensions: &[&str]) -> String {
    extensions.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" or ")
}

/// Calls `f` with each directory and each file with one of these extensions, its namespace, and whether it is a directory. Skips a directory if `f` returns false
fn scan(dir: &Path, namespace: &str, extensions: &[&str], f: &mut impl FnMut(PathBuf, &str, bool) -> bool) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let (path, name) = (e.path(), e.file_name().to_string_lossy().to_ascii_lowercase());
        if name.starts_with('.') {
            continue;
        }
        if e.file_type()?.is_dir() {
            let inner = format!("{namespace}/{name}");
            if f(path.clone(), &inner, true) {
                scan(&path, &inner, extensions, f)?;
            }
        } else if is_source_file(&path, extensions) {
            f(path, namespace, false);
        }
    }
    Ok(())
}

pub fn nested_error(nested: &Path) -> String {
    format!(
        "{} is a separate project, because it has {CONFIG}. Check it on its own",
        nested.display()
    )
}

/// Reads a project. `read` returns the text of a source file, and `unsaved` are files that do not exist yet
pub fn load(root: &Path, read: &dyn Fn(&Path) -> io::Result<String>, unsaved: &[PathBuf]) -> Result<Input, String> {
    let show = |p: &Path| p.strip_prefix("./").unwrap_or(p).display().to_string();
    let config = root.join(CONFIG);
    let text = fs::read_to_string(&config).map_err(|e| format!("{}: {e}", show(&config)))?;
    let settings = SourceFile { name: show(&config), text };
    let wrong = |errors| Input {
        errors,
        ..Input::new(vec![config.clone()], vec![settings.clone()])
    };
    let s = match Settings::parse(&settings.text) {
        Ok(s) => s,
        Err(e) => return Ok(wrong(vec![e])),
    };
    let sqls = if s.sqls.0 == "." {
        root.to_path_buf()
    } else {
        root.join(&s.sqls.0)
    };
    if !sqls.is_dir() {
        return Ok(wrong(vec![Diagnostic::new(
            s.sqls.1,
            format!("there is no directory `{}` in the project", s.sqls.0),
        )]));
    }
    let (mut found, mut dirs, mut nested) = (vec![], BTreeSet::from([String::new()]), None);
    scan(&sqls, "", s.extensions, &mut |path, namespace, is_dir| {
        if !is_dir {
            found.push((path, namespace.to_string()));
        } else if is_project(&path) {
            nested.get_or_insert(path);
            return false;
        } else {
            dirs.insert(namespace.to_string());
        }
        true
    })
    .map_err(|e| format!("{}: {e}", show(&sqls)))?;
    if let Some(n) = nested {
        return Err(nested_error(&n));
    }
    for path in unsaved.iter().filter(|p| is_source_file(p, s.extensions)) {
        let Some(dir) = path.parent().and_then(|d| d.strip_prefix(&sqls).ok()) else {
            continue;
        };
        let namespace = dir
            .iter()
            .map(|d| format!("/{}", d.to_string_lossy().to_ascii_lowercase()))
            .collect();
        if !found.iter().any(|(p, _)| p == path) {
            found.push((path.clone(), namespace));
        }
    }
    let unknown: Vec<_> = s.saved.iter().filter(|(d, _)| !dirs.contains(*d)).collect();
    if !unknown.is_empty() {
        let error = |(d, (_, span)): (&String, &(bool, Span))| {
            Diagnostic::new(*span, format!("there is no directory `{}` in `{}`", &d[1..], s.sqls.0))
                .note(format!("write the path from `{}`, such as \"facts/daily\"", s.sqls.0))
        };
        return Ok(wrong(unknown.into_iter().map(error).collect()));
    }

    let mut input = Input {
        output: s.output,
        sqls: sqls.strip_prefix("./").unwrap_or(&sqls).into(),
        extensions: s.extensions,
        ..Input::new(vec![], vec![])
    };
    let mut layout = Layout::default();
    let mut reported = BTreeSet::new();
    for (path, namespace) in found {
        let text = read(&path).map_err(|e| format!("{}: {e}", show(&path)))?;
        if let Some(bad) = namespace.split('/').skip(1).find(|d| !is_name(d))
            && reported.insert(bad.to_string())
        {
            let start = Span {
                file: input.files.len(),
                ..Span::default()
            };
            input.errors.push(
                Diagnostic::new(start, format!("the directory name `{bad}` cannot be used as a namespace"))
                    .note("use only letters, digits and `_`, and do not start with a digit"),
            );
        }
        let origin = path.strip_prefix(root).unwrap_or(&path);
        layout
            .origins
            .push(origin.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/"));
        layout.tables.push(is_table(&s.saved, &namespace));
        layout.dirs.push(namespace);
        input.files.push(SourceFile { name: show(&path), text });
        input.paths.push(path);
    }
    input.layout = Some(layout);
    input.read_data(Some(root));
    Ok(input)
}

/// Whether the parser can read it as one word
fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

struct Settings {
    sqls: (String, Span),
    extensions: &'static [&'static str],
    /// Whether the models of a namespace are saved as tables
    saved: BTreeMap<String, (bool, Span)>,
    output: Output,
}

/// A value in the settings, and where it is
type Setting<'a> = Spanned<DeValue<'a>>;

fn at(r: std::ops::Range<usize>) -> Span {
    Span {
        file: 0,
        start: r.start,
        end: r.end,
    }
}

/// `wanted` says what should be there
fn string(v: &Setting, wanted: &str) -> Result<String, Diagnostic> {
    match v.get_ref().as_str() {
        Some(s) => Ok(s.to_string()),
        None => Err(Diagnostic::new(at(v.span()), format!("expected {wanted}"))),
    }
}

fn schema(v: &Setting) -> Result<String, Diagnostic> {
    let name = string(v, "the name of a schema in quotes")?;
    if valid_schema(&name) {
        Ok(name)
    } else {
        Err(Diagnostic::new(at(v.span()), format!("`{name}` cannot be used as a schema name")))
    }
}

impl Settings {
    fn parse(text: &str) -> Result<Settings, Diagnostic> {
        let table = DeTable::parse(text).map_err(|e| Diagnostic::new(at(e.span().unwrap_or(0..0)), e.message().to_string()))?;
        let mut s = Settings {
            sqls: (SQLS.into(), Span::default()),
            extensions: &EXTENSIONS,
            saved: BTreeMap::new(),
            output: Output::default(),
        };
        for (key, value) in table.get_ref() {
            match key.get_ref().as_ref() {
                "sqls" => s.sqls = (directory(value)?, at(value.span())),
                "extension" => s.extensions = extension(value)?,
                "dialect" => s.output.dialect = Some(dialect_named(value)?),
                "schema" => s.output.schema = Some(schema(value)?),
                "env" => s.output.envs = environments(value)?,
                "materialization" => s.saved = materialization(value)?,
                o => {
                    return Err(Diagnostic::new(at(key.span()), format!("there is no setting `{o}`"))
                        .note("the settings are `sqls`, `extension`, `dialect`, `schema`, `[env.name]` and `[materialization]`"));
                }
            }
        }
        Ok(s)
    }
}

/// `sqls`
fn directory(value: &Setting) -> Result<String, Diagnostic> {
    let dir = string(value, "the name of a directory in quotes")?;
    let dir = dir.trim_end_matches('/');
    let inside = dir == "." || dir.split('/').all(|p| !matches!(p, "" | "." | ".."));
    if !inside || dir.contains(['\\', ':']) {
        return Err(Diagnostic::new(
            at(value.span()),
            "`sqls` must be a directory inside the project, such as \"sqls\"",
        ));
    }
    Ok(dir.into())
}

/// Only the extension that the settings choose
fn extension(value: &Setting) -> Result<&'static [&'static str], Diagnostic> {
    let wanted = EXTENSIONS.map(|e| format!("\"{e}\"")).join(" or ");
    let name = string(value, &wanted)?;
    EXTENSIONS
        .chunks(1)
        .find(|e| e[0] == name)
        .ok_or_else(|| Diagnostic::new(at(value.span()), format!("expected {wanted}, but found \"{name}\"")))
}

fn dialect_named(value: &Setting) -> Result<&'static dyn Dialect, Diagnostic> {
    let name = string(value, "the name of a dialect in quotes")?;
    dialect::find(&name).ok_or_else(|| {
        Diagnostic::new(at(value.span()), format!("there is no dialect `{name}`")).note(format!("available dialects: {}", dialect::names()))
    })
}

/// `[env.name]`
fn environments(value: &Setting) -> Result<BTreeMap<String, Env>, Diagnostic> {
    let wrong = |r| Diagnostic::new(at(r), "write an environment as a section with its schema").note("[env.dev]\nschema = \"dev\"");
    let mut envs = BTreeMap::new();
    for (name, env) in value.get_ref().as_table().ok_or_else(|| wrong(value.span()))? {
        let settings = env.get_ref().as_table().ok_or_else(|| wrong(env.span()))?;
        let (mut target, mut sources) = (None, BTreeMap::new());
        for (key, value) in settings {
            match key.get_ref().as_ref() {
                "schema" => target = Some(schema(value)?),
                "source_schemas" => sources = source_schemas(value)?,
                other => {
                    return Err(Diagnostic::new(
                        at(key.span()),
                        format!("an environment can only set `schema` and `source_schemas`, not `{other}`"),
                    )
                    .note("everything else is the same in all environments, so that the queries you test are the queries you run"));
                }
            }
        }
        // Falling back to the shared schema could replace its tables with the data of this environment
        let schema = target.ok_or_else(|| wrong(name.span()))?;
        envs.insert(name.get_ref().to_string(), Env { schema, sources });
    }
    Ok(envs)
}

fn source_schemas(value: &Setting) -> Result<BTreeMap<String, String>, Diagnostic> {
    let Some(pairs) = value.get_ref().as_table() else {
        return Err(Diagnostic::new(at(value.span()), "write `source_schemas` as a section")
            .note("[env.dev.source_schemas]\n\"shop\" = \"shop_dev\""));
    };
    let mut sources = BTreeMap::new();
    for (from, to) in pairs {
        if sources.insert(from.get_ref().to_ascii_lowercase(), schema(to)?).is_some() {
            return Err(Diagnostic::new(at(from.span()), format!("`{}` is set twice", from.get_ref())));
        }
    }
    Ok(sources)
}

/// `[materialization]`
fn materialization(value: &Setting) -> Result<BTreeMap<String, (bool, Span)>, Diagnostic> {
    let Some(dirs) = value.get_ref().as_table() else {
        return Err(Diagnostic::new(
            at(value.span()),
            "`materialization` must be a section, `[materialization]`",
        ));
    };
    let mut saved = BTreeMap::new();
    for (dir, how) in dirs {
        let wanted = "\"view\" or \"table\"";
        let table = match string(how, wanted)?.as_str() {
            "table" => true,
            "view" => false,
            o => return Err(Diagnostic::new(at(how.span()), format!("expected {wanted}, but found \"{o}\""))),
        };
        let name = dir.get_ref().to_ascii_lowercase();
        let namespace = match name.trim_matches('/') {
            "." => String::new(),
            d => format!("/{d}"),
        };
        if saved.insert(namespace, (table, at(dir.span()))).is_some() {
            return Err(Diagnostic::new(at(dir.span()), format!("`{name}` is set twice")));
        }
    }
    Ok(saved)
}

/// The setting of the deepest directory that has one
fn is_table(saved: &BTreeMap<String, (bool, Span)>, namespace: &str) -> bool {
    let mut dir = namespace;
    loop {
        if let Some((table, _)) = saved.get(dir) {
            return *table;
        }
        match dir.rsplit_once('/') {
            Some((parent, _)) => dir = parent,
            None => return false,
        }
    }
}

/// Creates the files of a new project. Never overwrites a file
pub fn init(dir: &Path) -> Result<(), String> {
    if is_project(dir) {
        return Err(format!("{} already exists, so nothing was changed", dir.join(CONFIG).display()));
    }
    let failed = |p: &Path, e: io::Error| format!("cannot create {}: {e}", p.display());
    let create = |path: PathBuf, text: &str| {
        match fs::File::create_new(&path) {
            Ok(mut f) => io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| failed(&path, e))?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                println!("kept     {} (it already exists)", path.display());
                return Ok(());
            }
            Err(e) => return Err(failed(&path, e)),
        }
        println!("created  {}", path.display());
        Ok(())
    };
    for name in SKELETON {
        let d = dir.join(SQLS).join(name);
        fs::create_dir_all(&d).map_err(|e| failed(&d, e))?;
        // Git does not keep empty directories
        if fs::read_dir(&d).map_err(|e| failed(&d, e))?.next().is_none() {
            create(d.join(".gitkeep"), "")?;
        }
    }
    create(dir.join("README.md"), README)?;
    let ignore = dir.join(".gitignore");
    create(ignore.clone(), &format!("{IGNORED}\n"))?;
    let lists_output = |text: String| text.lines().any(|l| l.trim().trim_matches('/') == IGNORED.trim_matches('/'));
    let ignored = fs::read_to_string(&ignore).is_ok_and(lists_output);
    // Last, so that a failure above does not leave something that looks like a complete project
    create(dir.join(CONFIG), TEMPLATE)?;
    if !ignored {
        println!(
            "\nAdd this line to {}, to keep the generated files out of Git: {IGNORED}",
            ignore.display()
        );
    }
    println!("\n{}", first_step(&dir.join(SQLS), EXTENSIONS[0]));
    let check = format!("{NAME} check {}", dir.display());
    println!("\nThen run `{}`", check.trim_end());
    Ok(())
}

pub fn valid_schema(s: &str) -> bool {
    s.split('.').count() <= 2
        && s.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
}
