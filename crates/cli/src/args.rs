//! Reads the command line. `help::OPTIONS` says which command accepts which option

use crate::command::{Build, Check, Command, Docs, Run, Show};
use crate::sql_files::no_link;
use crate::{help, project};
use sqpt_core::NAME;
use sqpt_core::dialect::{self, Dialect};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// What the command line asks for
pub enum Request {
    /// Print a text, such as the help
    Text(String),
    Init(PathBuf),
    Lsp,
    Run(Input, Box<dyn Command>),
}

/// The options that every command that proves contracts has: what to read, and for which database
pub struct Input {
    /// All dialects for `--dialect all`, and empty without the option
    pub dialects: Vec<&'static dyn Dialect>,
    pub schema: Option<String>,
    /// The name of an environment in `sqpt.toml`
    pub env: Option<String>,
    pub strict: bool,
    /// The directory with `sqpt.toml`. If there is one, `paths` is not used
    pub project: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

/// The options that only some commands have
#[derive(Default)]
struct Extra {
    verify: bool,
    combine: bool,
    out: Option<OsString>,
    title: Option<String>,
    open: bool,
    database: Option<OsString>,
}

pub fn parse(args: Vec<OsString>) -> Result<Request, String> {
    let texts: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(text) = help::answer(&texts) {
        return Ok(Request::Text(text));
    }
    let mut args = args.into_iter();
    match args.next().as_ref().and_then(|s| s.to_str()) {
        Some("lsp") => Ok(Request::Lsp),
        Some("init") => init(args.collect()),
        Some(c @ ("check" | "build" | "docs" | "run" | "show")) => command(c, args),
        Some(o) if o.starts_with('-') => Err(format!("there is no option `{o}`\n\n{}", help::short())),
        Some(c) => Err(format!("there is no command `{c}`\n\n{}", help::short())),
        None => Err(help::short()),
    }
}

fn no_option(command: &str, option: &str) -> String {
    format!("{command} has no option `{option}`. For its options, run `{NAME} {command} --help`")
}

fn init(args: Vec<OsString>) -> Result<Request, String> {
    if let Some(o) = args.iter().find(|a| a.to_string_lossy().starts_with('-')) {
        return Err(no_option("init", &o.to_string_lossy()));
    }
    match &args[..] {
        [] => Ok(Request::Init(PathBuf::new())),
        [dir] => Ok(Request::Init(dir.into())),
        _ => Err("init needs only one directory".into()),
    }
}

fn command(name: &str, mut args: impl Iterator<Item = OsString>) -> Result<Request, String> {
    let (mut dialects, mut schema, mut env, mut strict, mut paths) = (vec![], None, None, false, vec![]);
    let mut extra = Extra::default();
    while let Some(arg) = args.next() {
        let Some(option) = arg.to_str().filter(|s| s.starts_with('-')) else {
            paths.push(PathBuf::from(arg));
            continue;
        };
        if !help::accepts(name, option) {
            return Err(no_option(name, option));
        }
        let mut text = || args.next().and_then(|s| s.into_string().ok());
        match option {
            "--strict" => strict = true,
            "--verify" => extra.verify = true,
            "--open" => extra.open = true,
            "--combine-checks" => extra.combine = true,
            "--dialect" => dialects = find_dialects(name, &text().unwrap_or_default())?,
            "--schema" => {
                let s = text().unwrap_or_default();
                if !project::valid_schema(&s) {
                    return Err(format!("--schema: `{s}` cannot be used as a schema name"));
                }
                schema = Some(s);
            }
            "--env" => env = Some(text().ok_or("--env needs a name")?),
            "--title" => extra.title = Some(text().ok_or("--title needs a text")?),
            "--out" => extra.out = Some(args.next().ok_or("--out needs a directory")?),
            "--database" => extra.database = Some(args.next().ok_or("--database needs a file or a connection")?),
            _ => return Err(no_option(name, option)),
        }
    }
    let database = match extra.database {
        None if help::accepts(name, "--database") => return Err(format!("{name} needs a database. Give it with --database")),
        d => d.unwrap_or_default(),
    };
    let model = match name {
        "show" if paths.is_empty() => return Err("show needs the name of a model".into()),
        "show" => paths.remove(0).display().to_string(),
        _ => String::new(),
    };
    let project = find_project(&mut paths)?;
    if env.is_some() && project.is_none() {
        return Err(format!("--env needs a project, with the environments in {}", project::CONFIG));
    }
    let combine = extra.combine;
    let out = |default: &str| output_directory(extra.out, project.as_deref(), default);
    let command: Box<dyn Command> = match name {
        "build" => Box::new(Build {
            out: out(&format!("{NAME}-out"))?,
            combine,
        }),
        "docs" => Box::new(Docs {
            out: out(&format!("{NAME}-out/docs"))?,
            title: extra
                .title
                .or_else(|| directory_name(project.as_deref()?))
                .unwrap_or("Tables".into()),
            open: extra.open,
        }),
        "run" => Box::new(Run {
            database,
            verify: extra.verify,
            combine,
        }),
        "show" => Box::new(Show { database, model, combine }),
        _ => Box::new(Check),
    };
    let input = Input {
        dialects,
        schema,
        env,
        strict,
        project,
        paths,
    };
    Ok(Request::Run(input, command))
}

fn find_dialects(command: &str, name: &str) -> Result<Vec<&'static dyn Dialect>, String> {
    match dialect::find(name) {
        Some(d) => Ok(vec![d]),
        None if name == "all" && command == "check" => Ok(dialect::ALL.to_vec()),
        None if name == "all" => Err("`--dialect all` works only with check".into()),
        None => Err(format!("there is no dialect `{name}`. Available dialects: {}", dialect::names())),
    }
}

/// The project that the paths are in, if any. Without a path, it is the current directory
fn find_project(paths: &mut Vec<PathBuf>) -> Result<Option<PathBuf>, String> {
    if paths.is_empty() {
        paths.push(".".into());
        if let Some(root) = project::root_from(Path::new(".")) {
            return Ok(Some(root));
        }
    }
    for p in paths.iter() {
        // Checking only some files of a project would miss the files they refer to
        match project::root_from(p) {
            Some(_) if paths.len() == 1 && project::is_project(p) => return Ok(Some(p.clone())),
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
    Ok(None)
}

fn output_directory(out: Option<OsString>, project: Option<&Path>, default: &str) -> Result<PathBuf, String> {
    if let Some(o) = out {
        return Ok(o.into());
    }
    let root = project.filter(|r| *r != Path::new(".")).unwrap_or(Path::new(""));
    let mut dir = root.to_path_buf();
    // A link that the user did not name could come with the project
    for part in Path::new(default) {
        dir.push(part);
        no_link(&dir).map_err(|e| format!("{e}, or give the directory with --out"))?;
    }
    Ok(dir)
}

fn directory_name(project: &Path) -> Option<String> {
    let path = fs::canonicalize(project).ok()?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}
