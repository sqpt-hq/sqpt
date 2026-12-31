//! Reads the files to check. In a project, a directory with `sqpt.toml`, each directory is a namespace.

use sqpt_core::ir::Program;
use sqpt_core::{EXTENSION, NAME, resolve, resolve_project};
use sqpt_syntax::ast::Item;
use sqpt_syntax::{Diagnostic, SourceFile, Span, parse};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{fs, io};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

pub const CONFIG: &str = "sqpt.toml";
/// The directory with the .sqpt files, unless the settings give another one
const SQLS: &str = "sqls";
/// The directories below it that `init` creates
const SKELETON: [&str; 3] = ["sources", "facts", "dimensions"];

const TEMPLATE: &str = r#"# The directory with the .sqpt files. Each directory below it is a namespace
sqls = "sqls"

# How to save the models in a directory and in all directories below it: "view" or "table".
# If several lines apply to a model, the one for the deepest directory is used.
# Models are views if no line applies. "." means all models
[materialization]
# "facts" = "table"
# "facts/daily" = "view"
"#;

/// The files that are checked together
#[derive(Default)]
pub struct Input {
    pub paths: Vec<PathBuf>,
    pub files: Vec<SourceFile>,
    /// None outside a project
    layout: Option<Layout>,
    /// Problems with the settings or directories. If there are any, `files` may contain only the settings
    errors: Vec<Diagnostic>,
}

/// What the project says about each file
#[derive(Default)]
struct Layout {
    /// The namespace, such as `/facts/daily`
    dirs: Vec<String>,
    /// The path from the project directory
    origins: Vec<String>,
    /// Whether models are saved as tables
    tables: Vec<bool>,
}

impl Input {
    pub fn new(paths: Vec<PathBuf>, files: Vec<SourceFile>) -> Input {
        Input {
            paths,
            files,
            ..Input::default()
        }
    }

    pub fn compile(&self) -> Result<Program, Vec<Diagnostic>> {
        if !self.errors.is_empty() {
            return Err(self.errors.clone());
        }
        let (mut items, mut errors) = (vec![], vec![]);
        for (i, f) in self.files.iter().enumerate() {
            match parse(i, &f.text) {
                Ok(v) => items.extend(v),
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let Some(layout) = &self.layout else { return resolve(items) };
        for it in &mut items {
            if let Item::Model(m) = it {
                m.materialized |= layout.tables[m.name.span.file];
            }
        }
        let mut program = resolve_project(items, &layout.dirs)?;
        program.files = layout.origins.clone();
        Ok(program)
    }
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

/// Finds the .sqpt files in a directory. Does not go into other projects, and adds their directories to `nested`
pub fn walk(dir: &Path, out: &mut Vec<PathBuf>, nested: &mut Vec<PathBuf>) -> io::Result<()> {
    scan(dir, "", &mut |path, _, is_dir| {
        if !is_dir {
            out.push(path);
        } else if is_project(&path) {
            nested.push(path);
            return false;
        }
        true
    })
}

/// Calls `f` with each directory and .sqpt file, its namespace, and whether it is a directory. Skips a directory if `f` returns false
fn scan(dir: &Path, namespace: &str, f: &mut impl FnMut(PathBuf, &str, bool) -> bool) -> io::Result<()> {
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
                scan(&path, &inner, f)?;
            }
        } else if path.extension().is_some_and(|x| x == EXTENSION) {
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

/// Reads a project. `read` returns the text of a .sqpt file, and `unsaved` are files that do not exist yet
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
    scan(&sqls, "", &mut |path, namespace, is_dir| {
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
    for path in unsaved {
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

    let mut input = Input::default();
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
        layout.tables.push(s.is_table(&namespace));
        layout.dirs.push(namespace);
        input.files.push(SourceFile { name: show(&path), text });
        input.paths.push(path);
    }
    input.layout = Some(layout);
    Ok(input)
}

/// Whether the parser can read it as one word
fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

struct Settings {
    sqls: (String, Span),
    /// Whether the models of a namespace are saved as tables
    saved: BTreeMap<String, (bool, Span)>,
}

impl Settings {
    fn parse(text: &str) -> Result<Settings, Diagnostic> {
        let at = |r: std::ops::Range<usize>| Span {
            file: 0,
            start: r.start,
            end: r.end,
        };
        let table = DeTable::parse(text).map_err(|e| Diagnostic::new(at(e.span().unwrap_or(0..0)), e.message().to_string()))?;
        let string = |v: &Spanned<DeValue>, wanted: &str| match v.get_ref().as_str() {
            Some(s) => Ok(s.to_string()),
            None => Err(Diagnostic::new(at(v.span()), format!("expected {wanted}"))),
        };
        let mut s = Settings {
            sqls: (SQLS.into(), Span::default()),
            saved: BTreeMap::new(),
        };
        for (key, value) in table.get_ref() {
            match key.get_ref().as_ref() {
                "sqls" => {
                    let dir = string(value, "the name of a directory in quotes")?;
                    let dir = dir.trim_end_matches('/');
                    let inside = dir == "." || dir.split('/').all(|p| !matches!(p, "" | "." | ".."));
                    if !inside || dir.contains(['\\', ':']) {
                        return Err(Diagnostic::new(
                            at(value.span()),
                            "`sqls` must be a directory inside the project, such as \"sqls\"",
                        ));
                    }
                    s.sqls = (dir.into(), at(value.span()));
                }
                "materialization" => {
                    let Some(dirs) = value.get_ref().as_table() else {
                        return Err(Diagnostic::new(
                            at(value.span()),
                            "`materialization` must be a section, `[materialization]`",
                        ));
                    };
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
                        if s.saved.insert(namespace, (table, at(dir.span()))).is_some() {
                            return Err(Diagnostic::new(at(dir.span()), format!("`{name}` is set twice")));
                        }
                    }
                }
                o => {
                    return Err(Diagnostic::new(at(key.span()), format!("there is no setting `{o}`"))
                        .note("the settings are `sqls` and `[materialization]`"));
                }
            }
        }
        Ok(s)
    }

    /// The setting of the deepest directory that has one
    fn is_table(&self, namespace: &str) -> bool {
        let mut dir = namespace;
        loop {
            if let Some((table, _)) = self.saved.get(dir) {
                return *table;
            }
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => return false,
            }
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
    create(dir.join("README.md"), "")?;
    // Last, so that a failure above does not leave something that looks like a complete project
    create(dir.join(CONFIG), TEMPLATE)?;
    println!(
        "\nAdd .{EXTENSION} files below {}, and then run `{NAME} check` there",
        dir.join(SQLS).display()
    );
    Ok(())
}
