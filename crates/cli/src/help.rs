//! The text of `--help`: a short list of the commands, and the options of each command

use crate::exec;
use crate::project::{self, CONFIG};
use sqpt_core::{EXTENSIONS, NAME, dialect};

struct Command {
    name: &'static str,
    /// What comes after the name
    usage: &'static str,
    summary: &'static str,
    details: &'static str,
}

const COMMANDS: [Command; 7] = [
    Command {
        name: "init",
        usage: "[directory]",
        summary: "Create the files of a new project",
        details: "Files that already exist are kept.",
    },
    Command {
        name: "check",
        usage: "[options] [path...]",
        summary: "Prove the contracts",
        details: "",
    },
    Command {
        name: "build",
        usage: "[options] [path...]",
        summary: "Prove the contracts and write SQL",
        details: "Writes nothing if a contract is unproven.",
    },
    Command {
        name: "docs",
        usage: "[options] [path...]",
        summary: "Write a website about the tables and columns",
        details: "Writes nothing if a contract is unproven.",
    },
    Command {
        name: "run",
        usage: "--database DB [options] [path...]",
        summary: "Create the views and tables in a database",
        details: "First proves the contracts and checks that the data matches the source declarations.
Needs the `duckdb` or `psql` command.",
    },
    Command {
        name: "show",
        usage: "--database DB [options] MODEL [path...]",
        summary: "Show the result of a model",
        details: "Does the same checks as `run`, but does not change the database.
Needs the `duckdb` or `psql` command.",
    },
    Command {
        name: "lsp",
        usage: "",
        summary: "Run the language server for editors",
        details: "Editors start it. It uses standard input and output.",
    },
];

/// Each option with the commands that accept it. `args` uses it too, so that the help is always complete
const OPTIONS: [(&str, &[&str], &str); 11] = [
    (
        "--database DB",
        &["run", "show"],
        "Database to use (required)
duckdb: a file. postgres: a database name or a connection, as in `psql -d`",
    ),
    (
        "--dialect NAME",
        &["check", "build", "docs", "run", "show"],
        "SQL dialect: {dialects} (default: {default}, or the one in {config})",
    ),
    (
        "--schema NAME",
        &["check", "build", "docs", "run"],
        "Schema for the views and tables. On BigQuery, a dataset",
    ),
    (
        "--env NAME",
        &["check", "build", "docs", "run", "show"],
        "Environment in {config}, which gives the schemas",
    ),
    (
        "--strict",
        &["check", "build", "docs", "run", "show"],
        "Fail if there is any `tested` contract",
    ),
    ("--verify", &["run"], "Also check the proven contracts on the real data (slower)"),
    (
        "--combine-checks",
        &["build", "run", "show"],
        "Check `not null` and `check` of each source in one query,
so that the table is read fewer times",
    ),
    ("--out DIR", &["build", "docs"], "Output directory (default: {out})"),
    (
        "--title TEXT",
        &["docs"],
        "Title of the website (default: the name of the project directory)",
    ),
    ("--open", &["docs"], "Open the website in the web browser"),
    (
        "--help, -h",
        &["init", "check", "build", "docs", "run", "show", "lsp"],
        "Show this help",
    ),
];

/// Whether a command has an option
pub fn accepts(command: &str, option: &str) -> bool {
    let mut options = OPTIONS.iter().filter(|o| o.1.contains(&command));
    options.any(|o| o.0.split([' ', ',']).next() == Some(option))
}

/// The list of the commands
pub fn short() -> String {
    let mut s = format!("Writes SQL only if its contracts are proven\n\nUsage: {NAME} COMMAND [options]\n\nCommands:\n");
    for c in &COMMANDS {
        s += &format!("  {:<7}{}\n", c.name, c.summary);
    }
    s + &format!(
        "\nOptions:\n  --help, -h     Show this help\n  --version, -V  Show the version\n\nFor the options of a command: {NAME} COMMAND --help"
    )
}

/// The options of one command. None if there is no such command
pub fn command(name: &str) -> Option<String> {
    let c = COMMANDS.iter().find(|c| c.name == name)?;
    let mut s = format!("{}\n", c.summary);
    if !c.details.is_empty() {
        s += &format!("{}\n", c.details);
    }
    s += format!("\nUsage: {NAME} {name} {}", c.usage).trim_end();
    s += "\n";
    let supported: &[&str] = match name {
        "run" | "show" => &exec::supported(),
        _ => &[],
    };
    if c.usage.contains("[path...]") {
        s += &format!(
            "\nEach path is a {} file or a directory (default: the current directory).
In a project (a directory with {CONFIG}), all of its files are used together.
Give no path inside it, or only the directory of the project.\n",
            project::show_extensions(&EXTENSIONS)
        );
    }
    s += "\nOptions:\n";
    for (option, _, text) in OPTIONS.iter().filter(|o| o.1.contains(&name)) {
        let mut dialects: Vec<&str> = dialect::ALL.iter().map(|d| d.name()).collect();
        dialects.retain(|d| supported.is_empty() || supported.contains(d));
        let out = if name == "docs" { "-out/docs" } else { "-out" };
        let mut text = text
            .replace("{dialects}", &dialects.join(", "))
            .replace("{default}", dialect::ALL[0].name())
            .replace("{config}", CONFIG)
            .replace("{out}", &format!("{NAME}{out}"));
        if name == "check" && *option == "--dialect NAME" {
            text += "\n`all` compares the dialects";
        }
        if name == "build" && *option == "--schema NAME" {
            text += " (required there)";
        }
        for (i, line) in text.lines().enumerate() {
            s += &format!("  {:<18}{line}\n", if i == 0 { option } else { "" });
        }
    }
    if c.usage.contains("[path...]") {
        s += "\nExit codes:
  0  Success
  1  A contract is unproven, or the data does not match a declaration or contract
  2  Another error, such as syntax, types or the database\n";
    }
    s.truncate(s.trim_end().len());
    Some(s)
}

/// Whether the arguments only ask for help or the version, and the answer
pub fn answer(args: &[String]) -> Option<String> {
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let first = args.first()?;
    if first == "help" {
        return Some(args.get(1).and_then(|c| command(c)).unwrap_or_else(short));
    }
    // With an unknown command, the error is more useful
    let help = if first.starts_with('-') { short() } else { command(first)? };
    if has(&["--help", "-h"]) {
        Some(help)
    } else {
        has(&["--version", "-V"]).then(|| format!("{NAME} {}", env!("CARGO_PKG_VERSION")))
    }
}
