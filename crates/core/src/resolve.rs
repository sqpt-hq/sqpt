//! Name resolution and type checking.

use crate::eval::convert_constant;
use crate::ir::*;
use sqpt_syntax::ast::{self, BinOp, ExprKind, Item, Type};
use sqpt_syntax::{Diagnostic, Result, Span};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Resolves the declarations of all files and puts them in dependency order.
pub fn resolve(items: Vec<Item>) -> std::result::Result<Program, Vec<Diagnostic>> {
    resolve_all(items, Paths { dirs: None, tables: &[] })
}

/// Resolves a project, where each directory is a namespace. `dirs` has the directory of each file, such as `/facts/daily`, or an empty
/// string for the top directory. `tables` says for each file whether models are saved as tables unless they say something else
pub fn resolve_project(items: Vec<Item>, dirs: &[String], tables: &[bool]) -> std::result::Result<Program, Vec<Diagnostic>> {
    resolve_all(items, Paths { dirs: Some(dirs), tables })
}

/// Finds the full name, such as `/facts/orders`, for a name in a file
#[derive(Clone, Copy)]
struct Paths<'a> {
    /// None outside a project, where all names are in one namespace
    dirs: Option<&'a [String]>,
    tables: &'a [bool],
}

impl Paths<'_> {
    fn full(&self, n: &ast::Ident) -> Result<String> {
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
fn elsewhere<'k>(name: &str, known: impl Iterator<Item = &'k String>, d: Diagnostic) -> Diagnostic {
    let last = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let mut found: Vec<_> = known
        .filter(|k| *k != name && last(k) == last(name))
        .map(|k| format!("`{k}`"))
        .collect();
    found.sort();
    if found.is_empty() {
        return d;
    }
    d.note(format!("the same name exists in another directory: {}", found.join(", ")))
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
        let seen = match it {
            Item::Source(_) => &mut sources,
            Item::Model(_) => &mut models,
            Item::Function(_) => continue,
        };
        let name = sql_name(key);
        match seen.get(&name) {
            Some(other) if *other != key => errors.push(Diagnostic::new(
                item_name(it).span,
                format!("`{key}` and `{other}` would both be named `{name}` in the output. Rename one of them"),
            )),
            _ => {
                seen.insert(name, key);
            }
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
        let Item::Model(m) = it else { continue };
        // Conflicts with tables that have a schema depend on the dialect and the destination, so dialect::check looks for them
        if bare.contains(&sql_name(key)) {
            errors.push(Diagnostic::new(
                m.name.span,
                format!(
                    "model `{}` has the same name as the table of a source, so its output would conflict with that table",
                    sql_name(key)
                ),
            ));
        }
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
    Ok(b.program)
}

fn item_name(it: &Item) -> &ast::Ident {
    match it {
        Item::Source(s) => &s.name,
        Item::Model(m) => &m.name,
        Item::Function(f) => &f.name,
    }
}

/// A function whose definition has been checked
struct Def {
    /// An index into `Program::functions`
    index: usize,
    params: Vec<(String, Type)>,
    body: ast::Expr,
}

struct Fns<'a> {
    paths: Paths<'a>,
    /// By the full name
    defs: HashMap<String, Def>,
    calls: RefCell<Vec<(Span, usize)>>,
}

/// An output column of a SELECT. If the type is None, the column is only `null`
struct Output {
    name: String,
    ty: Option<Type>,
    span: Span,
}

fn null_only(span: Span) -> Diagnostic {
    Diagnostic::new(span, "an expression that is only NULL has no type, so it cannot be used here")
        .note("to test for NULL, write `is null`")
}

/// The position of the first `select` keyword instead of the whole SELECT
fn keyword(select: Span) -> Span {
    Span {
        end: select.start + "select".len(),
        ..select
    }
}

/// The size limit for expanded calculations. Nested calls can make them grow very quickly
const MAX_SIZE: usize = 2000;
const MAX_DEPTH: usize = 100;

fn size(e: &Expr) -> (usize, usize) {
    let (n, d) = e.children().into_iter().map(size).fold((0, 0), |(n, d), (m, e)| (n + m, d.max(e)));
    (n + 1, d + 1)
}

const BUILT_IN: [&str; 8] = ["sum", "count", "min", "max", "avg", "coalesce", "cast", "try_cast"];

/// A failing `cast` stops a query, but a condition about the data must give an answer for every row
fn no_strict_cast(x: &Expr, span: Span, place: &str) -> Result<()> {
    match x.strict_cast() {
        Some(_) => Err(
            Diagnostic::new(span, format!("{place} cannot use `cast` to convert a text. Write `try_cast`"))
                .note("`try_cast(column as int) is not null` says that every value can be converted"),
        ),
        None => Ok(()),
    }
}

/// Whether a value of this type can be a parameter or result of type `to`
fn assignable(from: Type, to: Type) -> bool {
    let rank = |t| match t {
        Type::Int => 0,
        Type::Decimal => 1,
        _ => 2,
    };
    from == to || (from.is_numeric() && to.is_numeric() && rank(from) <= rank(to))
}

/// The names of the called functions
fn called<'e>(e: &'e ast::Expr, out: &mut Vec<&'e ast::Ident>) {
    if let ExprKind::Call { name, .. } = &e.kind {
        out.push(name);
    }
    ast_children(e).into_iter().for_each(|x| called(x, out));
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
    /// Checks all functions, starting with those that are called by others
    fn functions(&mut self) {
        for i in 0..self.items.len() {
            self.function_after_callees(i);
        }
        // Clear the marks of the cycle detection before checking table references
        let items = self.items;
        for (s, it) in self.state.iter_mut().zip(items) {
            *s = if matches!(it, Item::Function(_)) {
                State::Failed
            } else {
                State::New
            };
        }
    }

    fn function_after_callees(&mut self, i: usize) {
        let items = self.items;
        let Item::Function(f) = &items[i] else { return };
        if self.state[i] != State::New {
            return;
        }
        if self.path.len() > MAX_DEPTH {
            self.errors
                .push(Diagnostic::new(f.name.span, "function calls are nested too deeply"));
            self.state[i] = State::Failed;
            return;
        }
        self.state[i] = State::Visiting;
        self.path.push(i);
        let mut callees = vec![];
        called(&f.body, &mut callees);
        for c in &f.contract.claims {
            c.when.iter().chain([&c.expr]).for_each(|e| called(e, &mut callees));
        }
        let mut ok = true;
        for n in callees {
            let Some(&j) = self.fns.paths.full(n).ok().and_then(|k| self.names.get(&k)) else {
                continue;
            };
            if self.state[j] == State::Visiting {
                let from = self.path.iter().position(|p| *p == j).unwrap();
                let mut names: Vec<_> = self.path[from..].iter().map(|p| self.keys[*p].as_str()).collect();
                names.push(&self.keys[j]);
                self.errors.push(Diagnostic::new(
                    n.span,
                    format!("recursive functions are not supported: {}", names.join(" → ")),
                ));
                ok = false;
                continue;
            }
            self.function_after_callees(j);
            // If a called function failed, do not report another error with the same cause
            ok &= self.state[j] != State::Failed;
        }
        self.path.pop();
        let result = if ok {
            self.function(f, &self.keys[i]).map_err(Some)
        } else {
            Err(None)
        };
        self.state[i] = match result {
            Ok(()) => State::Done(0),
            Err(e) => {
                self.errors.extend(e.flatten());
                State::Failed
            }
        };
    }

    fn function(&mut self, f: &ast::Function, key: &str) -> std::result::Result<(), Option<Diagnostic>> {
        let mut params: Vec<Col> = vec![];
        for (n, ty) in &f.params {
            if n.name == "result" {
                return Err(Some(Diagnostic::new(
                    n.span,
                    "`result` means the result of the function, so it cannot be a parameter name",
                )));
            }
            if params.iter().any(|p| p.name == n.name) {
                return Err(Some(Diagnostic::new(n.span, format!("parameter `{}` is declared twice", n.name))));
            }
            params.push(Col {
                name: n.name.clone(),
                ty: *ty,
            });
        }
        if BUILT_IN.contains(&f.name.name.as_str()) || f.name.name == "row_number" {
            return Err(Some(Diagnostic::new(
                f.name.span,
                format!("`{}` is the name of a built-in function", f.name.name),
            )));
        }
        if let Some(g) = &f.contract.grain {
            return Err(Some(Diagnostic::new(
                g.span,
                "a function returns one value, so it cannot have a grain",
            )));
        }
        for c in &f.contract.claims {
            if c.tested.is_some() {
                return Err(Some(Diagnostic::new(c.span, "a function contract cannot be `tested`").note(
                    "if it cannot be proven, write it with `tested` in the contracts of the model that uses the function",
                )));
            }
            no_agg(&c.expr, "a function contract")?;
        }
        no_agg(&f.body, "a function")?;
        let scope = Scope {
            tables: vec![(String::new(), &params)],
            fns: &self.fns,
            args: None,
        };
        let (body, ty) = scope.typed(&f.body)?;
        check_size(&body, f.body.span)?;
        if !assignable(ty, f.returns) {
            return Err(Some(Diagnostic::new(
                f.returns_span,
                format!(
                    "the result type is declared as {}, but the calculation returns {}",
                    f.returns.name(),
                    ty.name()
                ),
            )));
        }
        let mut cols = vec![Col { name: "result".into(), ty }];
        cols.extend(params.iter().cloned());
        if let Some(x) = f.contract.claims.iter().find_map(|c| c.references.as_ref()) {
            return Err(Some(Diagnostic::new(x.span, "a function contract cannot use `references`")));
        }
        let claims = self.contract(&f.contract, &cols, &[]).map_err(|e| {
            e.map(|mut d| {
                d.notes.retain(|n| !n.contains("tested"));
                d
            })
        })?;
        let span = f.name.span;
        let input = Rel {
            name: "a parameter".into(),
            span,
            cols: params.clone(),
            kind: RelKind::Source {
                table: vec![],
                grain: None,
                not_null: vec![false; params.len()],
                checks: vec![],
                references: vec![None; params.len()],
            },
            claims: vec![],
            docs: Docs::default(),
        };
        let docs = docs(&f.contract.descriptions, &cols)?;
        let query = Query {
            distinct: false,
            items: std::iter::once(body).chain((0..params.len()).map(|c| Expr::Col(0, c))).collect(),
            tables: vec![Table {
                rel: 0,
                alias: String::new(),
                span,
                join: None,
                on: None,
            }],
            where_: None,
            group_by: vec![],
            having: None,
        };
        let output = Rel {
            name: key.into(),
            span,
            cols,
            kind: RelKind::Model {
                ctes: vec![],
                body: Body::Select(query),
                materialized: false,
                explicit: false,
            },
            claims,
            docs,
        };
        self.fns.defs.insert(
            key.into(),
            Def {
                index: self.program.functions.len(),
                params: params.iter().map(|p| (p.name.clone(), p.ty)).collect(),
                body: f.body.clone(),
            },
        );
        self.program.functions.push(Function {
            name: key.into(),
            span,
            params,
            returns: f.returns,
            program: Program {
                rels: vec![input, output],
                is_function: true,
                ..Program::default()
            },
        });
        Ok(())
    }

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

    /// Finds what a name refers to. Err(None) if that already failed, to avoid another error with the same cause
    fn lookup(&mut self, n: &ast::Ident, ctes: &[RelId]) -> std::result::Result<RelId, Option<Diagnostic>> {
        if let Some(c) = ctes.iter().find(|c| self.program.rels[**c].name == n.name) {
            return Ok(*c);
        }
        let key = self.fns.paths.full(n)?;
        let Some(&i) = self.names.get(&key) else {
            let d = Diagnostic::new(n.span, format!("there is no source / model / CTE named `{}`", n.name));
            return Err(Some(elsewhere(&key, self.names.keys(), d)));
        };
        if matches!(self.items[i], Item::Function(_)) {
            return Err(Some(Diagnostic::new(
                n.span,
                format!("`{}` is a function, so it cannot be used as a table", n.name),
            )));
        }
        if self.state[i] == State::Visiting {
            let from = self.path.iter().position(|p| *p == i).unwrap();
            let mut names: Vec<_> = self.path[from..].iter().map(|p| self.keys[*p].as_str()).collect();
            names.push(&self.keys[i]);
            return Err(Some(Diagnostic::new(n.span, format!("circular reference: {}", names.join(" → ")))));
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
        let grain = s.grain.as_ref().map(|g| columns(g, &cols)).transpose()?;
        let mut checks = vec![];
        let scope = Scope {
            tables: vec![(s.name.name.clone(), &cols)],
            fns: &self.fns,
            args: None,
        };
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
                grain,
                not_null,
                checks,
                // Added at the end, because sources can refer to each other
                references: vec![None; s.columns.len()],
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
                    Some((Item::Source(_), State::Done(t))) => self.referenced(x, *t, col.ty),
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
    fn referenced(&self, x: &ast::Reference, t: RelId, ty: Type) -> std::result::Result<(RelId, usize), Diagnostic> {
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
                        "the grain of `{}` is not a single column, so write the column: `references {} (column)`",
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
                    "`references` needs columns of the same type, and not float, but these are {} and {}",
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

    fn body(&mut self, owner: &str, b: &ast::Body, ctes: &[RelId]) -> std::result::Result<(Body, Vec<Col>), Option<Diagnostic>> {
        let mut selects = vec![];
        for s in &b.selects {
            selects.push(self.select(s, ctes)?);
        }
        // Columns are matched by position. Different names often mean a wrong order
        let first = &selects[0].1;
        for (k, (_, cols)) in selects.iter().enumerate().skip(1) {
            if cols.len() != first.len() {
                return Err(Some(Diagnostic::new(
                    keyword(b.selects[k].span),
                    format!(
                        "the SELECTs in this union have different numbers of columns: SELECT 1 has {}, but SELECT {} has {}",
                        first.len(),
                        k + 1,
                        cols.len()
                    ),
                )));
            }
            if let Some((c, want)) = cols.iter().zip(first).find(|(c, want)| c.name != want.name) {
                return Err(Some(
                    Diagnostic::new(
                        c.span,
                        format!(
                            "the SELECTs in this union have different column names: where SELECT 1 has `{}`, SELECT {} has `{}`",
                            want.name,
                            k + 1,
                            c.name
                        ),
                    )
                    .note("union matches columns by position, not by name. Use the same order, or give them the same name with `as`"),
                ));
            }
        }
        let mut out = vec![];
        for i in 0..first.len() {
            let mut ty = None;
            for (_, cols) in &selects {
                ty = unify(ty, cols[i].ty).map_err(|()| {
                    Diagnostic::new(
                        cols[i].span,
                        format!(
                            "column `{}` has different types in this union: {} and {} cannot be combined",
                            cols[i].name,
                            ty.map_or("", Type::name),
                            cols[i].ty.map_or("", Type::name)
                        ),
                    )
                })?;
            }
            out.push(Col {
                name: first[i].name.clone(),
                ty: ty.ok_or_else(|| null_only(first[i].span))?,
            });
        }
        if selects.len() == 1 {
            return Ok((Body::Select(selects.remove(0).0), out));
        }
        let mut parts = vec![];
        for (k, ((query, cols), s)) in selects.into_iter().zip(&b.selects).enumerate() {
            let cols = cols.into_iter().zip(&out).map(|(c, o)| Col {
                name: c.name,
                // A column that is only `null` gets the type of the combined column
                ty: c.ty.unwrap_or(o.ty),
            });
            parts.push(self.push(Rel {
                name: format!("{owner} (SELECT {})", k + 1),
                span: keyword(s.span),
                cols: cols.collect(),
                kind: RelKind::Part { query },
                claims: vec![],
                docs: Docs::default(),
            }));
        }
        Ok((Body::Union { parts, all: b.all }, out))
    }

    fn select(&mut self, s: &ast::Select, ctes: &[RelId]) -> std::result::Result<(Query, Vec<Output>), Option<Diagnostic>> {
        let mut refs = vec![(&s.from, None, None)];
        refs.extend(s.joins.iter().map(|j| (&j.table, Some(j.kind), j.on.as_ref())));
        let mut ids = vec![];
        for (t, ..) in &refs {
            ids.push(self.lookup(&t.name, ctes)?);
        }
        let mut scope = Scope {
            tables: vec![],
            fns: &self.fns,
            args: None,
        };
        let mut tables = vec![];
        for ((t, join, on), rel) in refs.into_iter().zip(ids) {
            if scope.tables.iter().any(|(a, _)| *a == t.alias.name) {
                return Err(Some(Diagnostic::new(
                    t.alias.span,
                    format!("table name `{}` is used twice. Give one of them an alias", t.alias.name),
                )));
            }
            scope.tables.push((t.alias.name.clone(), &self.program.rels[rel].cols));
            let on = match on {
                None => None,
                Some(e) => {
                    no_agg(e, "ON")?;
                    Some(scope.boolean(e, "ON")?.0)
                }
            };
            tables.push(Table {
                rel,
                alias: t.alias.name.clone(),
                span: t.name.span.to(t.alias.span),
                join,
                on,
            });
        }
        let mut where_ = None;
        if let Some(e) = &s.where_ {
            no_agg(e, "WHERE")?;
            where_ = Some(scope.boolean(e, "WHERE")?.0);
        }
        let mut group_by = vec![];
        for e in &s.group_by {
            no_agg(e, "GROUP BY")?;
            let k = scope.typed(e)?.0;
            if k.columns().is_empty() {
                return Err(Some(Diagnostic::new(e.span, "GROUP BY cannot contain a constant")));
            }
            group_by.push(k);
        }
        let mut items = vec![];
        let mut cols: Vec<Output> = vec![];
        for it in &s.items {
            let (e, ty) = match &it.expr.kind {
                ExprKind::RowNumber { partition, order } => (scope.row_number(partition, order)?, Some(Type::Int)),
                // The type may come from the other SELECTs in a union
                ExprKind::Null => (Expr::Null, None),
                _ => scope.typed(&it.expr).map(|(e, t)| (e, Some(t)))?,
            };
            let name = match (&it.alias, &it.expr.kind) {
                (Some(a), _) => a,
                (None, ExprKind::Column { name, .. }) => name,
                _ => {
                    return Err(Some(Diagnostic::new(
                        it.expr.span,
                        "a calculated column needs a name. Add `as name`",
                    )));
                }
            };
            if cols.iter().any(|c| c.name == name.name) {
                return Err(Some(Diagnostic::new(
                    name.span,
                    format!("output column `{}` appears twice", name.name),
                )));
            }
            cols.push(Output {
                name: name.name.clone(),
                ty,
                span: it.expr.span,
            });
            items.push(e);
        }
        let having = s.having.as_ref().map(|e| scope.boolean(e, "HAVING").map(|x| x.0)).transpose()?;
        let q = Query {
            distinct: s.distinct,
            items,
            tables,
            where_,
            group_by,
            having,
        };
        if q.is_aggregate() {
            if let Some(it) = s.items.iter().find(|i| matches!(i.expr.kind, ExprKind::RowNumber { .. })) {
                return Err(Some(
                    Diagnostic::new(
                        it.expr.span,
                        "`row_number()` cannot be in the same SELECT as an aggregate or GROUP BY",
                    )
                    .note("aggregate in a WITH first, and then number its rows"),
                ));
            }
            for (e, a) in q
                .items
                .iter()
                .zip(&s.items)
                .map(|(e, a)| (e, &a.expr))
                .chain(q.having.iter().zip(&s.having))
            {
                if let Some((t, c)) = ungrouped(e, &q.group_by) {
                    let name = format!("{}.{}", scope.tables[t].0, scope.tables[t].1[c].name);
                    return Err(Some(Diagnostic::new(
                        a.span,
                        format!("`{name}` is neither in GROUP BY nor aggregated"),
                    )));
                }
            }
        }
        Ok((q, cols))
    }

    fn contract(&mut self, c: &ast::Contract, cols: &[Col], ctes: &[RelId]) -> std::result::Result<Vec<Claim>, Option<Diagnostic>> {
        let mut out = vec![];
        if let Some(g) = &c.grain {
            out.push(Claim {
                kind: ClaimKind::Grain(columns(&g.columns, cols)?),
                tested: g.tested.clone(),
                span: g.span,
            });
        }
        for cl in &c.claims {
            if let Some(x) = &cl.references {
                let ExprKind::Column { table: None, name } = &cl.expr.kind else {
                    return Err(Some(Diagnostic::new(
                        cl.expr.span,
                        "write a column of the result before `references`",
                    )));
                };
                let i = column(name, cols)?;
                let t = self.lookup(&x.table, ctes)?;
                let (t, j) = self.referenced(x, t, cols[i].ty)?;
                out.push(Claim {
                    kind: ClaimKind::References(i, t, j),
                    tested: cl.tested.clone(),
                    span: cl.span,
                });
                continue;
            }
            for e in ast_conjuncts(&cl.expr) {
                let mut kind = self.claim(e, cols, ctes, cl.tested.is_some())?;
                if let Some(a) = &cl.when {
                    if matches!(kind, ClaimKind::SumEq(..)) {
                        return Err(Some(Diagnostic::new(
                            e.span,
                            "`implies` can only be used with conditions on single rows",
                        )));
                    }
                    no_agg(a, "`implies`")?;
                    let scope = Scope {
                        tables: vec![(String::new(), cols)],
                        fns: &self.fns,
                        args: None,
                    };
                    let when = scope.boolean(a, "the left side of `implies`")?.0;
                    no_strict_cast(&when, a.span, "a contract")?;
                    kind = ClaimKind::Implies(when, Box::new(kind));
                }
                out.push(Claim {
                    kind,
                    tested: cl.tested.clone(),
                    span: if cl.when.is_some() { cl.span } else { e.span },
                });
            }
        }
        Ok(out)
    }

    fn claim(&mut self, e: &ast::Expr, cols: &[Col], ctes: &[RelId], tested: bool) -> std::result::Result<ClaimKind, Option<Diagnostic>> {
        if let ExprKind::Binary(BinOp::Eq, a, b) = &e.kind
            && let (Some(l), Some(r)) = (sum_of(a), sum_of(b))
        {
            // The source is written `table.column`, the output without a table name. They can be on either side
            let (out, base) = if l.0.is_none() { (l, r) } else { (r, l) };
            let (None, Some(t)) = (out.0, base.0) else {
                return Err(Some(Diagnostic::new(
                    e.span,
                    "write a contract on totals as `sum(output_column) = sum(source_table.column)`",
                )));
            };
            let i = column(out.1, cols)?;
            let rel = self.lookup(t, ctes)?;
            let j = column(base.1, &self.program.rels[rel].cols)?;
            for (ty, n) in [(cols[i].ty, out.1), (self.program.rels[rel].cols[j].ty, base.1)] {
                if !matches!(ty, Type::Int | Type::Decimal) {
                    return Err(Some(Diagnostic::new(
                        n.span,
                        format!(
                            "a contract on totals needs int or decimal columns, but `{}` is {}",
                            n.name,
                            ty.name()
                        ),
                    )));
                }
            }
            return Ok(ClaimKind::SumEq(i, rel, j));
        }
        if has_agg(e) {
            return Err(Some(
                Diagnostic::new(e.span, "this kind of contract on aggregates is not supported")
                    .note("the supported form is `sum(output_column) = sum(source_table.column)`"),
            ));
        }
        let scope = Scope {
            tables: vec![(String::new(), cols)],
            fns: &self.fns,
            args: None,
        };
        let (x, _) = scope.boolean(e, "a contract")?;
        no_strict_cast(&x, e.span, "a contract")?;
        Ok(match classify(&x, cols) {
            Some(k) => k,
            None if tested => ClaimKind::Row(x),
            None => {
                return Err(Some(
                    Diagnostic::new(e.span, "sqpt cannot prove contracts of this form")
                        .note("forms that can be proven: `column is not null`, `column is null`, `column (= < <= > >=) number`, `column in (value, ...)`, `column is null or column >= number`, `sum(output_column) = sum(source_table.column)`, `column references table`, these joined with `and`, and these after `condition implies`")
                        .note("to check it on the real data instead, write `tested condition because 'reason'`"),
                ));
            }
        })
    }
}

/// Classifies a contract into the forms that can be proven
fn classify(x: &Expr, cols: &[Col]) -> Option<ClaimKind> {
    match x {
        Expr::IsNull(e, negated) => match &**e {
            Expr::Col(_, c) => Some(if *negated { ClaimKind::NotNull(*c) } else { ClaimKind::IsNull(*c) }),
            _ => None,
        },
        // The form that allows NULL. The two parts can be in either order
        Expr::Bin(BinOp::Or, a, b) => {
            let (null, cmp) = if matches!(**a, Expr::IsNull(..)) { (a, b) } else { (b, a) };
            let Expr::IsNull(n, false) = &**null else { return None };
            match (&**n, classify(cmp, cols)?) {
                (Expr::Col(_, c), ClaimKind::Cmp(d, op, v)) if *c == d => Some(ClaimKind::NullOr(d, op, v)),
                (Expr::Col(_, c), ClaimKind::OneOf { col, values, null: false }) if *c == col => {
                    Some(ClaimKind::OneOf { col, values, null: true })
                }
                _ => None,
            }
        }
        Expr::In(x, l, false) if l.iter().all(Expr::is_const) => match **x {
            Expr::Col(_, col) if cols[col].ty != Type::Float => Some(ClaimKind::OneOf {
                col,
                values: l.clone(),
                null: false,
            }),
            _ => None,
        },
        // `=` on values other than numbers is the same as `in` with one value
        Expr::Bin(BinOp::Eq, a, b) if matches!(**b, Expr::Str(_) | Expr::Date(_) | Expr::Bool(_)) => match **a {
            Expr::Col(_, col) => Some(ClaimKind::OneOf {
                col,
                values: vec![(**b).clone()],
                null: false,
            }),
            _ => None,
        },
        Expr::Bin(BinOp::Eq, a, b) if matches!(**a, Expr::Str(_) | Expr::Date(_) | Expr::Bool(_)) => match **b {
            Expr::Col(_, col) => Some(ClaimKind::OneOf {
                col,
                values: vec![(**a).clone()],
                null: false,
            }),
            _ => None,
        },
        Expr::Bin(op, a, b) if op.is_comparison() && *op != BinOp::Ne => {
            let (c, op, v) = match (&**a, &**b) {
                (Expr::Col(_, c), Expr::Num { value, .. }) => (*c, *op, *value),
                (Expr::Num { value, .. }, Expr::Col(_, c)) => (*c, op.flip(), *value),
                _ => return None,
            };
            cols[c].ty.is_numeric().then_some(ClaimKind::Cmp(c, op, v))
        }
        _ => None,
    }
}

fn sum_of(e: &ast::Expr) -> Option<(Option<&ast::Ident>, &ast::Ident)> {
    match &e.kind {
        ExprKind::Agg {
            func: ast::AggFunc::Sum,
            distinct: false,
            arg: Some(a),
        } => match &a.kind {
            ExprKind::Column { table, name } => Some((table.as_ref(), name)),
            _ => None,
        },
        _ => None,
    }
}

fn ast_conjuncts(e: &ast::Expr) -> Vec<&ast::Expr> {
    match &e.kind {
        ExprKind::Binary(BinOp::And, a, b) => [ast_conjuncts(a), ast_conjuncts(b)].concat(),
        _ => vec![e],
    }
}

fn column(n: &ast::Ident, cols: &[Col]) -> Result<usize> {
    cols.iter().position(|c| c.name == n.name).ok_or_else(|| {
        Diagnostic::new(n.span, format!("there is no column `{}`", n.name)).note(format!(
            "available columns: {}",
            cols.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")
        ))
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

/// Finds a column that is neither a GROUP BY key nor aggregated
fn ungrouped(e: &Expr, keys: &[Expr]) -> Option<(usize, usize)> {
    if keys.contains(e) || matches!(e, Expr::Agg(..)) {
        return None;
    }
    if let Expr::Col(t, c) = e {
        return Some((*t, *c));
    }
    e.children().into_iter().find_map(|x| ungrouped(x, keys))
}

fn ast_children(e: &ast::Expr) -> Vec<&ast::Expr> {
    match &e.kind {
        ExprKind::Column { .. } | ExprKind::Number { .. } | ExprKind::Str(_) | ExprKind::Date(_) | ExprKind::Bool(_) | ExprKind::Null => {
            vec![]
        }
        ExprKind::Neg(a) | ExprKind::Not(a) | ExprKind::IsNull { expr: a, .. } | ExprKind::Cast { expr: a, .. } => vec![a],
        ExprKind::Binary(_, a, b) => vec![a, b],
        ExprKind::In { expr, list, .. } => std::iter::once(&**expr).chain(list).collect(),
        ExprKind::Between { expr, lo, hi, .. } => vec![expr, lo, hi],
        ExprKind::Coalesce(l) | ExprKind::Call { args: l, .. } => l.iter().collect(),
        ExprKind::Case { whens, else_ } => whens.iter().flat_map(|(a, b)| [a, b]).chain(else_.as_deref()).collect(),
        ExprKind::Agg { arg, .. } => arg.as_deref().into_iter().collect(),
        ExprKind::RowNumber { partition, order } => partition.iter().chain(order.iter().map(|o| &o.expr)).collect(),
    }
}

fn find_agg(e: &ast::Expr) -> Option<Span> {
    match e.kind {
        ExprKind::Agg { .. } => Some(e.span),
        _ => ast_children(e).into_iter().find_map(find_agg),
    }
}

fn has_agg(e: &ast::Expr) -> bool {
    find_agg(e).is_some()
}

fn no_agg(e: &ast::Expr, place: &str) -> Result<()> {
    match find_agg(e) {
        Some(s) => Err(Diagnostic::new(s, format!("aggregate functions cannot be used in {place}"))),
        None => Ok(()),
    }
}

struct Scope<'a> {
    tables: Vec<(String, &'a [Col])>,
    fns: &'a Fns<'a>,
    /// The parameter names and values while expanding a function. Table columns are not visible then
    args: Option<Vec<(&'a str, Expr, Type)>>,
}

fn check_size(e: &Expr, span: Span) -> Result<()> {
    let (n, depth) = size(e);
    if n > MAX_SIZE || depth > MAX_DEPTH {
        return Err(
            Diagnostic::new(span, "the calculation becomes too large when its functions are expanded")
                .note("split it by moving intermediate results into a WITH"),
        );
    }
    Ok(())
}

// Lets a reference to Vec<Col> be passed directly
impl<'a> Scope<'a> {
    fn boolean(&self, e: &ast::Expr, place: &str) -> Result<(Expr, Type)> {
        let (x, t) = self.typed(e)?;
        if t != Type::Bool {
            return Err(Diagnostic::new(
                e.span,
                format!("{place} needs a bool condition, but this is {}", t.name()),
            ));
        }
        Ok((x, t))
    }

    /// An expression with a known type. An expression that is only NULL is an error
    fn typed(&self, e: &ast::Expr) -> Result<(Expr, Type)> {
        match self.expr(e)? {
            (x, Some(t)) => Ok((x, t)),
            _ => Err(null_only(e.span)),
        }
    }

    fn row_number(&self, partition: &[ast::Expr], order: &[ast::OrderKey]) -> Result<Expr> {
        let key = |e: &ast::Expr, place: &str| {
            no_agg(e, place)?;
            let (x, t) = self.typed(e)?;
            if x.columns().is_empty() {
                return Err(Diagnostic::new(e.span, format!("{place} cannot contain a constant")));
            }
            Ok((x, t))
        };
        let mut parts = vec![];
        for e in partition {
            let (x, t) = key(e, "PARTITION BY")?;
            if t == Type::Float {
                return Err(Diagnostic::new(e.span, "PARTITION BY cannot contain a floating-point value")
                    .note("because of rounding errors, results of division and avg that should be equal can differ"));
            }
            parts.push(x);
        }
        let mut keys = vec![];
        for o in order {
            keys.push(Order {
                expr: key(&o.expr, "ORDER BY")?.0,
                desc: o.desc,
                nulls_first: o.nulls_first,
            });
        }
        Ok(Expr::RowNumber {
            partition: parts,
            order: keys,
        })
    }

    fn numeric(&self, e: &ast::Expr) -> Result<(Expr, Type)> {
        let (x, t) = self.typed(e)?;
        if !t.is_numeric() {
            return Err(Diagnostic::new(e.span, format!("expected a number, but this is {}", t.name())));
        }
        Ok((x, t))
    }

    fn comparable(&self, a: &ast::Expr, b: &ast::Expr) -> Result<(Expr, Expr)> {
        let ((x, t), (y, u)) = (self.typed(a)?, self.typed(b)?);
        if unify(Some(t), Some(u)).is_err() {
            return Err(Diagnostic::new(
                a.span.to(b.span),
                format!("cannot compare different types ({} and {})", t.name(), u.name()),
            ));
        }
        Ok((x, y))
    }

    fn unify_all<'e>(&self, es: impl Iterator<Item = &'e ast::Expr>) -> Result<(Vec<Expr>, Option<Type>)> {
        let (mut v, mut ty) = (vec![], None);
        for e in es {
            let (x, t) = self.expr(e)?;
            ty = unify(ty, t).map_err(|_| {
                Diagnostic::new(
                    e.span,
                    format!("the types do not match ({} and {})", ty.unwrap().name(), t.unwrap().name()),
                )
            })?;
            v.push(x);
        }
        Ok((v, ty))
    }

    fn cast(&self, span: Span, e: &ast::Expr, to: Type, safe: bool) -> Result<(Expr, Option<Type>)> {
        let (x, from) = self.typed(e)?;
        if from == to {
            return Ok((x, Some(to)));
        }
        use Type::*;
        if !matches!((from, to), (Text, Int | Decimal | Date) | (Int, Decimal | Text) | (Date, Text)) {
            let d = Diagnostic::new(span, format!("converting {} to {} is not supported", from.name(), to.name()));
            return Err(match (from, to) {
                (Decimal | Float, Int) => d.note("databases round in different ways, so the result would depend on the database"),
                (Decimal | Float, Text) => {
                    d.note("databases write decimal places in different ways, so the result would depend on the database")
                }
                _ => d.note("the supported conversions are text to int / decimal / date, int to decimal / text, and date to text"),
            });
        }
        if x.is_const()
            && let Some(v) = convert_constant(&x, to)
        {
            return Ok((v, Some(to)));
        }
        let cast = Expr::Cast {
            x: Box::new(x),
            from,
            to,
            strict: Strict((from == Text && !safe).then_some(span)),
        };
        Ok((cast, Some(to)))
    }

    /// Expands a function call. Separate from `expr` to keep its stack frame small, because the recursion is deep
    fn call(&self, span: Span, name: &ast::Ident, args: &[ast::Expr]) -> Result<(Expr, Option<Type>)> {
        let key = self.fns.paths.full(name)?;
        let Some(f) = self.fns.defs.get(&key) else {
            let mut known: Vec<&str> = self.fns.defs.keys().map(String::as_str).collect();
            known.sort();
            let known = BUILT_IN.into_iter().chain(known);
            return Err(Diagnostic::new(name.span, format!("there is no function `{}`", name.name))
                .note(format!("available functions: {}", known.collect::<Vec<_>>().join(", "))));
        };
        if args.len() != f.params.len() {
            let params: Vec<_> = f.params.iter().map(|(n, t)| format!("{n} {}", t.name())).collect();
            return Err(Diagnostic::new(
                span,
                format!("`{}` takes {} arguments, but {} were given", name.name, f.params.len(), args.len()),
            )
            .note(format!("definition: {}({})", name.name, params.join(", "))));
        }
        let mut values = vec![];
        for (a, (param, want)) in args.iter().zip(&f.params) {
            let (x, t) = self.typed(a)?;
            if !assignable(t, *want) {
                return Err(Diagnostic::new(
                    a.span,
                    format!("parameter `{param}` needs {}, but this is {}", want.name(), t.name()),
                ));
            }
            values.push((param.as_str(), x, t));
        }
        self.fns.calls.borrow_mut().push((name.span, f.index));
        // Put in the arguments and go through the calculation again. Types are decided again from the arguments
        let inner = Scope {
            tables: vec![],
            fns: self.fns,
            args: Some(values),
        };
        let (x, t) = inner.typed(&f.body)?;
        check_size(&x, span)?;
        Ok((x, Some(t)))
    }

    fn column(&self, table: Option<&ast::Ident>, name: &ast::Ident) -> Result<(Expr, Option<Type>)> {
        let hits: Vec<(usize, usize)> = self
            .tables
            .iter()
            .enumerate()
            .filter(|(_, (a, _))| table.is_none_or(|t| t.name == *a))
            .filter_map(|(i, (_, cols))| cols.iter().position(|c| c.name == name.name).map(|j| (i, j)))
            .collect();
        Ok(match hits[..] {
            [(i, j)] => (Expr::Col(i, j), Some(self.tables[i].1[j].ty)),
            [] => {
                if let Some(t) = table
                    && !self.tables.iter().any(|(a, _)| *a == t.name)
                {
                    return Err(Diagnostic::new(t.span, format!("table `{}` cannot be used here", t.name)));
                }
                let known: Vec<_> = self
                    .tables
                    .iter()
                    .filter(|(a, _)| table.is_none_or(|t| t.name == *a))
                    .flat_map(|(_, c)| c.iter().map(|c| c.name.as_str()))
                    .collect();
                return Err(Diagnostic::new(name.span, format!("there is no column `{}`", name.name))
                    .note(format!("available columns: {}", known.join(", "))));
            }
            _ => {
                let c: Vec<_> = hits.iter().map(|(i, _)| format!("{}.{}", self.tables[*i].0, name.name)).collect();
                return Err(Diagnostic::new(
                    name.span,
                    format!("column `{}` is ambiguous, because several tables have it", name.name),
                )
                .note(format!("candidates: {}", c.join(", "))));
            }
        })
    }

    fn expr(&self, e: &ast::Expr) -> Result<(Expr, Option<Type>)> {
        let b = Box::new;
        let bool_ = Some(Type::Bool);
        Ok(match &e.kind {
            ExprKind::Call { name, args } => self.call(e.span, name, args)?,
            ExprKind::Column { table: None, name } if self.args.is_some() => {
                let args = self.args.as_ref().unwrap();
                let (_, x, t) = args.iter().find(|(n, ..)| *n == name.name).expect("checked at the definition");
                (x.clone(), Some(*t))
            }
            ExprKind::Column { table, name } => self.column(table.as_ref(), name)?,
            ExprKind::Number { value, decimal } => (
                Expr::Num {
                    value: *value,
                    decimal: *decimal,
                },
                Some(if *decimal { Type::Decimal } else { Type::Int }),
            ),
            ExprKind::Str(s) => (Expr::Str(s.clone()), Some(Type::Text)),
            ExprKind::Date(s) => (Expr::Date(s.clone()), Some(Type::Date)),
            ExprKind::Bool(v) => (Expr::Bool(*v), bool_),
            ExprKind::Null => (Expr::Null, None),
            ExprKind::Neg(a) => {
                let (x, t) = self.numeric(a)?;
                (Expr::Neg(b(x)), Some(t))
            }
            ExprKind::Not(a) => (Expr::Not(b(self.boolean(a, "not")?.0)), bool_),
            ExprKind::Binary(op, l, r) if op.is_arith() => {
                let ((x, t), (y, u)) = (self.numeric(l)?, self.numeric(r)?);
                let ty = if *op == BinOp::Div {
                    Some(Type::Float)
                } else {
                    unify(Some(t), Some(u)).unwrap()
                };
                (Expr::Bin(*op, b(x), b(y)), ty)
            }
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                let (x, y) = self.comparable(l, r)?;
                (Expr::Bin(*op, b(x), b(y)), bool_)
            }
            ExprKind::Binary(op, l, r) => (
                Expr::Bin(*op, b(self.boolean(l, op.sql())?.0), b(self.boolean(r, op.sql())?.0)),
                bool_,
            ),
            ExprKind::IsNull { expr, negated } => (Expr::IsNull(b(self.typed(expr)?.0), *negated), bool_),
            ExprKind::In { expr, list, negated } => {
                let mut l = vec![];
                for i in list {
                    l.push(self.comparable(expr, i)?.1);
                }
                (Expr::In(b(self.typed(expr)?.0), l, *negated), bool_)
            }
            ExprKind::Between { expr, lo, hi, negated } => {
                let (x, l) = self.comparable(expr, lo)?;
                let (_, h) = self.comparable(expr, hi)?;
                (Expr::Between(b(x), b(l), b(h), *negated), bool_)
            }
            ExprKind::Coalesce(l) => {
                let (v, t) = self.unify_all(l.iter())?;
                (Expr::Coalesce(v), t)
            }
            ExprKind::Cast { expr, ty, safe } => self.cast(e.span, expr, *ty, *safe)?,
            ExprKind::Case { whens, else_ } => {
                let conds = whens
                    .iter()
                    .map(|(c, _)| Ok(self.boolean(c, "when")?.0))
                    .collect::<Result<Vec<_>>>()?;
                let (mut v, t) = self.unify_all(whens.iter().map(|(_, x)| x).chain(else_.as_deref()))?;
                let last = if else_.is_some() {
                    v.pop().map(b)
                } else if self.args.is_some() {
                    // The warning about gaps is given only once, at the definition of the function
                    Some(b(Expr::Null))
                } else {
                    None
                };
                (Expr::Case(conds.into_iter().zip(v).collect(), last), t)
            }
            ExprKind::RowNumber { .. } => {
                return Err(Diagnostic::new(
                    e.span,
                    "`row_number()` can only be a column of a SELECT, in the form `row_number() over (...) as name`",
                )
                .note("to filter by the number, add it in a WITH and then use `where name = 1` in the next SELECT"));
            }
            ExprKind::Agg { func, distinct, arg } => {
                let Some(a) = arg else {
                    return Ok((Expr::Agg(*func, false, None), Some(Type::Int)));
                };
                if let Some(s) = find_agg(a) {
                    return Err(Diagnostic::new(s, "aggregate functions cannot be nested"));
                }
                use ast::AggFunc::*;
                let (x, t) = match func {
                    Sum | Avg => self.numeric(a)?,
                    _ => self.typed(a)?,
                };
                let ty = match func {
                    Count => Type::Int,
                    Avg => Type::Float,
                    _ => t,
                };
                (Expr::Agg(*func, *distinct, Some(b(x))), Some(ty))
            }
        })
    }
}
