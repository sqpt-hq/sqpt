//! Name resolution and type checking.

mod contracts;
mod functions;
mod paths;
mod scalar;
mod scope;
mod select;

use functions::*;
use paths::*;
use scope::*;

use crate::eval::convert_constant;
use crate::full;
use crate::ir::*;
use sqpt_syntax::ast::{self, BinOp, ExprKind, Item, JoinKind, SetOp, Type};
use sqpt_syntax::time::{DAY, Part, Unit, add_months, clear_days_since, date_of, in_range, is_month_start, start_of_date};
use sqpt_syntax::{Diagnostic, Result, Span};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Resolves the declarations of all files and puts them in dependency order.
pub fn resolve(items: Vec<Item>) -> std::result::Result<Program, Vec<Diagnostic>> {
    resolve_all(items, Paths { dirs: None, tables: &[] })
}

/// Resolves a project, where each directory is a namespace. `dirs` has the directory of each file, such as `/facts/daily`, or an empty
/// string for the top directory. `tables` says for each file whether models are saved as tables unless they say something else
pub fn resolve_project(items: Vec<Item>, dirs: &[String], tables: &[bool]) -> std::result::Result<Program, Vec<Diagnostic>> {
    resolve_all(items, Paths { dirs: Some(dirs), tables })
}

fn resolve_all(items: Vec<Item>, paths: Paths) -> std::result::Result<Program, Vec<Diagnostic>> {
    let mut errors = vec![];
    let mut keys = vec![];
    let mut names: HashMap<String, usize> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        let n = item_name(it);
        let key = paths.full(n).map_err(|d| vec![d])?;
        if names.contains_key(&key) {
            errors.push(Diagnostic::new(n.span, format!("`{key}` is declared twice")));
        } else {
            names.insert(key.clone(), i);
        }
        keys.push(key);
    }
    // `/a/b__c` and `/a__b/c` would be the same view in the database
    let mut models: HashMap<String, &String> = HashMap::new();
    let mut sources: HashMap<String, &String> = HashMap::new();
    for (it, key) in items.iter().zip(&keys) {
        let name = sql_name(key);
        let seen = match it {
            // Becomes a table next to the models
            Item::Source(s) if s.file.is_some() => vec![&mut sources, &mut models],
            Item::Source(_) => vec![&mut sources],
            Item::Model(_) => vec![&mut models],
            Item::Function(_) => continue,
        };
        let other = seen.iter().find_map(|s| s.get(&name).filter(|other| **other != key));
        if let Some(other) = other {
            errors.push(Diagnostic::new(
                item_name(it).span,
                format!("`{key}` and `{other}` would both be named `{name}` in the output. Rename one of them"),
            ));
            continue;
        }
        for s in seen {
            s.insert(name.clone(), key);
        }
    }
    // Table names without a schema. If a CTE or view had the same name, the SQL would read the wrong table
    let bare: HashSet<String> = items
        .iter()
        .filter_map(|it| match it {
            Item::Source(s) if s.table.len() == 1 => Some(s.table[0].name.clone()),
            _ => None,
        })
        .collect();
    for (it, key) in items.iter().zip(&keys) {
        let what = match it {
            Item::Model(_) => "model",
            Item::Source(s) if s.file.is_some() => "source",
            _ => continue,
        };
        // Conflicts with tables that have a schema depend on the dialect and the destination, so dialect::check looks for them
        if bare.contains(&sql_name(key)) {
            errors.push(Diagnostic::new(
                item_name(it).span,
                format!(
                    "{what} `{}` has the same name as the table of a source, so its output would conflict with that table",
                    sql_name(key)
                ),
            ));
        }
        let Item::Model(m) = it else { continue };
        for c in &m.query.ctes {
            let same_dir = paths.full(&c.name).is_ok_and(|k| names.contains_key(&k));
            if same_dir || models.contains_key(&c.name.name) || bare.contains(&c.name.name) {
                errors.push(Diagnostic::new(
                    c.name.span,
                    format!(
                        "CTE `{}` has the same name as a source, a model or a table in the database",
                        c.name.name
                    ),
                ));
            }
        }
    }

    let mut b = Builder {
        fns: Fns {
            paths,
            defs: HashMap::new(),
            calls: RefCell::default(),
        },
        items: &items,
        keys: &keys,
        names,
        program: Program::default(),
        state: vec![State::New; items.len()],
        errors,
        path: vec![],
    };
    b.functions();
    if !b.errors.is_empty() {
        // Without the functions, the types where they are used are unknown
        return Err(b.errors);
    }
    for i in 0..items.len() {
        b.visit(i);
    }
    if b.errors.is_empty() {
        b.source_references();
    }
    if !b.errors.is_empty() {
        return Err(b.errors);
    }
    let mut calls = b.fns.calls.into_inner();
    calls.sort_by_key(|(s, _)| (s.file, s.start));
    calls.dedup();
    b.program.calls = calls;
    b.program.digits = crate::digits::find(&b.program);
    Ok(b.program)
}

fn item_name(it: &Item) -> &ast::Ident {
    match it {
        Item::Source(s) => &s.name,
        Item::Model(m) => &m.name,
        Item::Function(f) => &f.name,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    New,
    Visiting,
    Done(RelId),
    Failed,
}

struct Builder<'a> {
    fns: Fns<'a>,
    items: &'a [Item],
    /// The full name of each item
    keys: &'a [String],
    names: HashMap<String, usize>,
    program: Program,
    state: Vec<State>,
    errors: Vec<Diagnostic>,
    path: Vec<usize>,
}

impl Builder<'_> {
    fn visit(&mut self, i: usize) {
        if self.state[i] != State::New {
            return;
        }
        self.state[i] = State::Visiting;
        self.path.push(i);
        let items = self.items;
        let r = match &items[i] {
            Item::Source(s) => self.source(s, &self.keys[i]),
            Item::Model(m) => self.model(m, &self.keys[i]),
            Item::Function(_) => return,
        };
        self.path.pop();
        self.state[i] = match r {
            Ok(id) => State::Done(id),
            Err(Some(d)) => {
                self.errors.push(d);
                State::Failed
            }
            Err(None) => State::Failed,
        };
    }

    /// The way from an item that is being visited back to itself
    fn cycle(&self, i: usize) -> String {
        let from = self.path.iter().position(|p| *p == i).expect("it is being visited");
        let names = self.path[from..].iter().chain([&i]).map(|p| self.keys[*p].as_str());
        names.collect::<Vec<_>>().join(" → ")
    }

    /// Finds what a name refers to. Err(None) if that already failed, to avoid another error with the same cause
    fn lookup(&mut self, n: &ast::Ident, ctes: &[RelId]) -> std::result::Result<RelId, Option<Diagnostic>> {
        if let Some(c) = ctes.iter().find(|c| self.program.rels[**c].name == n.name) {
            return Ok(*c);
        }
        let key = self.fns.paths.full(n)?;
        let Some(&i) = self.names.get(&key) else {
            let d = Diagnostic::new(n.span, format!("there is no source / model / CTE named `{}`", n.name));
            let near = sqpt_syntax::nearest(&n.name, ctes.iter().map(|c| self.program.rels[*c].short_name()));
            return Err(Some(match near {
                Some(near) => d.note(format!("did you mean `{near}`?")),
                None => elsewhere(&key, self.names.keys(), d),
            }));
        };
        if matches!(self.items[i], Item::Function(_)) {
            return Err(Some(Diagnostic::new(
                n.span,
                format!("`{}` is a function, so it cannot be used as a table", n.name),
            )));
        }
        if self.state[i] == State::Visiting {
            return Err(Some(Diagnostic::new(n.span, format!("circular reference: {}", self.cycle(i)))));
        }
        self.visit(i);
        match self.state[i] {
            State::Done(id) => Ok(id),
            _ => Err(None),
        }
    }

    fn source(&mut self, s: &ast::Source, key: &str) -> std::result::Result<RelId, Option<Diagnostic>> {
        let cols: Vec<Col> = s
            .columns
            .iter()
            .map(|c| Col {
                name: c.name.name.clone(),
                ty: c.ty,
            })
            .collect();
        for (i, c) in s.columns.iter().enumerate() {
            if cols[..i].iter().any(|x| x.name == c.name.name) {
                return Err(Some(Diagnostic::new(
                    c.name.span,
                    format!("column `{}` is declared twice", c.name.name),
                )));
            }
        }
        if s.file.is_some()
            && let Some(c) = s.columns.iter().find(|c| matches!(c.ty, Type::Timestamp | Type::TimestampTz))
        {
            return Err(Some(
                Diagnostic::new(c.name.span, format!("a file cannot have a column of the type {} yet", c.ty.name()))
                    .note("declare it as `text`, or as `date` if the time does not matter"),
            ));
        }
        let grain = s.grain.as_ref().map(|g| columns(g, &cols)).transpose()?;
        let mut checks = vec![];
        let scope = Scope::new(&self.fns, vec![(s.name.name.clone(), &cols)]);
        for c in &s.columns {
            if let Some(e) = &c.check {
                let (x, _) = scope.boolean(e, "check")?;
                no_agg(e, "check")?;
                no_strict_cast(&x, e.span, "check")?;
                checks.push(x);
            }
        }
        let not_null = s.columns.iter().map(|c| c.not_null.is_some()).collect();
        let mut descriptions = s.descriptions.clone();
        let inline = s.columns.iter().filter_map(|c| Some((c.name.clone(), c.description.clone()?)));
        descriptions.columns.splice(0..0, inline);
        let docs = docs(&descriptions, &cols)?;
        let table = s.table.iter().map(|t| t.raw.clone()).collect();
        Ok(self.push(Rel {
            name: key.into(),
            span: s.name.span,
            cols,
            kind: RelKind::Source {
                table,
                csv: s.file.as_ref().map(|(path, span)| CsvFile {
                    path: path.clone(),
                    span: *span,
                    rows: Arc::default(),
                    undecided: vec![],
                }),
                grain,
                not_null,
                checks,
                // Added at the end, because sources can refer to each other
                references: vec![None; s.columns.len()],
                digits: s.columns.iter().map(|c| c.digits).collect(),
            },
            claims: vec![],
            docs,
        }))
    }

    /// Adds the `references` of the sources
    fn source_references(&mut self) {
        for (i, it) in self.items.iter().enumerate() {
            let (Item::Source(s), State::Done(id)) = (it, &self.state[i]) else {
                continue;
            };
            let id = *id;
            for (c, col) in s.columns.iter().enumerate() {
                let Some(x) = &col.references else { continue };
                let key = match self.fns.paths.full(&x.table) {
                    Ok(k) => k,
                    Err(d) => {
                        self.errors.push(d);
                        continue;
                    }
                };
                let target = match self.names.get(&key).map(|i| (&self.items[*i], &self.state[*i])) {
                    Some((Item::Source(_), State::Done(t))) => self.referenced(x, *t, col.ty, "references"),
                    Some(_) => Err(Diagnostic::new(x.table.span, "a source can only reference another source")
                        .note("to compare with a model, write `ensures column references model` in a model that reads this source")),
                    None => {
                        let d = Diagnostic::new(x.table.span, format!("there is no source named `{}`", x.table.name));
                        Err(elsewhere(&key, self.names.keys(), d))
                    }
                };
                match target {
                    Ok(t) => {
                        let RelKind::Source { references, .. } = &mut self.program.rels[id].kind else {
                            unreachable!("a source")
                        };
                        references[c] = Some(t);
                    }
                    Err(d) => self.errors.push(d),
                }
            }
        }
    }

    /// The column that `references` means
    fn referenced(&self, x: &ast::Reference, t: RelId, ty: Type, word: &str) -> std::result::Result<(RelId, usize), Diagnostic> {
        let rel = &self.program.rels[t];
        let grain = match &rel.kind {
            RelKind::Source { grain, .. } => grain.as_ref(),
            _ => rel
                .grain_claim()
                .and_then(|c| if let ClaimKind::Grain(g) = &c.kind { Some(g) } else { None }),
        };
        let c = match (&x.column, grain.map(Vec::as_slice)) {
            (Some(n), _) => column(n, &rel.cols)?,
            (None, Some([c])) => *c,
            _ => {
                return Err(Diagnostic::new(
                    x.span,
                    format!(
                        "the grain of `{}` is not a single column, so write the column: `{word} {} (column)`",
                        rel.name, rel.name
                    ),
                ));
            }
        };
        let other = rel.cols[c].ty;
        if ty != other || ty == Type::Float {
            return Err(Diagnostic::new(
                x.span,
                format!(
                    "`{word}` needs columns of the same type, and not float, but these are {} and {}",
                    ty.name(),
                    other.name()
                ),
            ));
        }
        Ok((t, c))
    }

    fn push(&mut self, r: Rel) -> RelId {
        self.program.rels.push(r);
        self.program.rels.len() - 1
    }

    fn model(&mut self, m: &ast::Model, key: &str) -> std::result::Result<RelId, Option<Diagnostic>> {
        let mut ctes = vec![];
        for c in &m.query.ctes {
            if ctes.iter().any(|x: &RelId| self.program.rels[*x].name == c.name.name) {
                return Err(Some(Diagnostic::new(
                    c.name.span,
                    format!("CTE `{}` is declared twice", c.name.name),
                )));
            }
            let (body, cols) = self.body(&c.name.name, &c.body, &ctes)?;
            let claims = self.contract(&c.contract, &cols, &ctes)?;
            self.check_all(&claims, &body)?;
            let docs = docs(&c.contract.descriptions, &cols)?;
            let id = self.push(Rel {
                name: c.name.name.clone(),
                span: c.name.span,
                cols,
                kind: RelKind::Cte { body },
                claims,
                docs,
            });
            ctes.push(id);
        }
        let (body, cols) = self.body(key, &m.query.body, &ctes)?;
        let claims = self.contract(&m.contract, &cols, &ctes)?;
        self.check_all(&claims, &body)?;
        let docs = docs(&m.contract.descriptions, &cols)?;
        Ok(self.push(Rel {
            name: key.into(),
            span: m.name.span,
            cols,
            kind: RelKind::Model {
                ctes,
                body,
                materialized: m
                    .table
                    .unwrap_or_else(|| self.fns.paths.tables.get(m.name.span.file) == Some(&true)),
                explicit: m.table.is_some(),
            },
            claims,
            docs,
        }))
    }
}

fn column(n: &ast::Ident, cols: &[Col]) -> Result<usize> {
    cols.iter().position(|c| c.name == n.name).ok_or_else(|| {
        let names: Vec<_> = cols.iter().map(|c| c.name.as_str()).collect();
        let d = Diagnostic::new(n.span, format!("there is no column `{}`", n.name));
        did_you_mean(&n.name, names.iter().copied(), d).note(format!("available columns: {}", names.join(", ")))
    })
}

fn docs(d: &ast::Descriptions, cols: &[Col]) -> Result<Docs> {
    let mut out = Docs {
        table: d.table.clone(),
        cols: vec![None; cols.len()],
    };
    for (name, text) in &d.columns {
        if out.cols[column(name, cols)?].replace(text.clone()).is_some() {
            return Err(Diagnostic::new(name.span, format!("column `{}` has two descriptions", name.name)));
        }
    }
    Ok(out)
}

fn columns(names: &[ast::Ident], cols: &[Col]) -> Result<Vec<usize>> {
    let mut v = vec![];
    for n in names {
        let i = column(n, cols)?;
        if v.contains(&i) {
            return Err(Diagnostic::new(n.span, format!("column `{}` appears twice", n.name)));
        }
        v.push(i);
    }
    Ok(v)
}
