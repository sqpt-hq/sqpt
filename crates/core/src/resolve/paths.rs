//! Names in a project, where each directory is a namespace.

use super::*;

/// Finds the full name, such as `/facts/orders`, for a name in a file
#[derive(Clone, Copy)]
pub(super) struct Paths<'a> {
    /// None outside a project, where all names are in one namespace
    pub(super) dirs: Option<&'a [String]>,
    pub(super) tables: &'a [bool],
}

impl Paths<'_> {
    pub(super) fn full(&self, n: &ast::Ident) -> Result<String> {
        let Some(dirs) = self.dirs else {
            if n.name.contains('/') {
                return Err(Diagnostic::new(n.span, "a path can be used only in a project")
                    .note("a project is a directory with `sqpt.toml`. `sqpt init` creates one"));
            }
            return Ok(n.name.clone());
        };
        let dir = &dirs[n.span.file];
        if !n.name.contains('/') {
            return Ok(format!("{dir}/{}", n.name));
        }
        let (mut out, rest) = match n.name.strip_prefix('/') {
            Some(rest) => (vec![], rest),
            None => (dir.split('/').skip(1).collect(), n.name.as_str()),
        };
        for part in rest.split('/') {
            match part {
                "." => {}
                ".." if out.pop().is_none() => {
                    return Err(Diagnostic::new(
                        n.span,
                        format!("`{}` goes above the top directory of the project", n.name),
                    ));
                }
                ".." => {}
                p => out.push(p),
            }
        }
        Ok(format!("/{}", out.join("/")))
    }
}

/// A note for a name that is not found, if it exists in other directories
pub(super) fn elsewhere<'k>(name: &str, known: impl Iterator<Item = &'k String>, d: Diagnostic) -> Diagnostic {
    let last = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let known: Vec<_> = known.collect();
    let mut found: Vec<_> = known
        .iter()
        .filter(|k| **k != name && last(k) == last(name))
        .map(|k| format!("`{k}`"))
        .collect();
    found.sort();
    if found.is_empty() {
        let (dir, _) = name.rsplit_once('/').unwrap_or_default();
        let near = names_in(dir, known.iter().map(|k| k.as_str()));
        return did_you_mean(&last(name), near, d);
    }
    d.note(format!("the same name exists in another directory: {}", found.join(", ")))
}

/// The last part of the names in this directory
fn names_in<'k>(dir: &str, known: impl Iterator<Item = &'k str>) -> Vec<&'k str> {
    known
        .filter_map(|k| {
            let (d, last) = k.rsplit_once('/').unwrap_or(("", k));
            (d == dir).then_some(last)
        })
        .collect()
}

/// Suggests the most similar name
pub(super) fn did_you_mean<'k>(name: &str, known: impl IntoIterator<Item = &'k str>, d: Diagnostic) -> Diagnostic {
    match sqpt_syntax::nearest(name, known) {
        Some(near) => d.note(format!("did you mean `{near}`?")),
        None => d,
    }
}
