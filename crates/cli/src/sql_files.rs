//! Writes the SQL files of `build`, and removes old ones

use sqpt_core::emit::{self, Emitter, SourceTest};
use sqpt_core::ir::*;
use std::path::{Path, PathBuf};
use std::{fs, io};

const SUBDIRS: [&str; 2] = ["models", "tests"];

fn is_generated(path: &Path) -> io::Result<bool> {
    if path.extension().is_none_or(|x| x != "sql") {
        return Ok(false);
    }
    let text = fs::read(path)?;
    Ok(text.split(|b| *b == b'\n').next() == Some(emit::header().as_bytes()))
}

/// Fails if it is a symbolic link. It could come with a project from someone else, and lead out of it
pub fn no_link(path: &Path) -> io::Result<()> {
    if path.is_symlink() {
        let what = format!(
            "{} is a symbolic link, so nothing is written there. Remove it first",
            path.display()
        );
        return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
    }
    Ok(())
}

/// Removes only files that have the header written by sqpt
pub fn clean(out: &Path) -> io::Result<usize> {
    let mut old = vec![];
    for sub in SUBDIRS {
        no_link(&out.join(sub))?;
        old.extend(generated_files(&out.join(sub), is_generated)?);
    }
    for path in &old {
        fs::remove_file(path)?;
    }
    Ok(old.len())
}

/// The files in a directory that sqpt wrote. None if there is no such directory
pub fn generated_files(dir: &Path, is_generated: fn(&Path) -> io::Result<bool>) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        entries => entries?,
    };
    let mut out = vec![];
    for e in entries {
        let e = e?;
        if e.file_type()?.is_file() && is_generated(&e.path())? {
            out.push(e.path());
        }
    }
    Ok(out)
}

/// The numbers of files that were written
#[derive(Default)]
pub struct Written {
    /// Tables from the files of sources
    pub files: usize,
    pub models: usize,
    pub tests: usize,
}

pub fn write(sql: &Emitter, out: &Path, combine: bool) -> io::Result<Written> {
    let p = sql.p;
    clean(out)?;
    for sub in SUBDIRS {
        fs::create_dir_all(out.join(sub))?;
    }
    let write = |sub: &str, name: String, body: String| {
        // A file with the same name but no header belongs to the user, so it is not overwritten
        let mut f = fs::File::create_new(out.join(sub).join(&name)).map_err(|e| io::Error::new(e.kind(), format!("{sub}/{name}: {e}")))?;
        io::Write::write_all(&mut f, format!("{}\n{body}", emit::header()).as_bytes())
    };
    let Written {
        mut files,
        mut models,
        mut tests,
    } = Written::default();
    // In numeric order, each file comes after the ones it refers to
    for r in (0..p.rels.len()).filter(|r| p.rels[*r].csv().is_some()) {
        files += 1;
        write("models", format!("{files:03}_{}.sql", p.rels[r].sql_name()), sql.create_sql(r))?;
    }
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
                write("models", format!("{:03}_{}.sql", files + models, rel.sql_name()), sql.create_sql(r))?;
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
    Ok(Written { files, models, tests })
}
