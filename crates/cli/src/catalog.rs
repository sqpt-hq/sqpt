//! What the documentation shows about each table, column and function: descriptions, what is known, lineage and use.
//!
//! Between tables, the lineage leaves out `with`: a column of a model comes from columns of sources and other models.
//! Inside a model, it goes through each query in `with`. The SELECTs of a `union` are never separate.

use crate::report;
use serde_json::{Value, json};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::*;
use sqpt_core::prove::{Deps, Outcome, Proof};
use sqpt_core::{NAME, sql_name};
use sqpt_syntax::ast::BinOp;
use sqpt_syntax::{Dec, SourceFile, Span};
use std::collections::{BTreeMap, BTreeSet};

/// A column of a source or model, or of a query in `with`
pub type Column = (RelId, usize);

/// Why a statement holds
#[derive(Clone, PartialEq)]
pub enum Status {
    /// Holds for any data that matches the declarations of the sources
    Proven,
    /// Proven, if these tests pass
    Conditional(Vec<String>),
    /// Checked on the data, with the reason why it is not proven
    Tested(String),
    /// Declared about a source
    Declared,
}

impl Status {
    pub fn name(&self) -> &'static str {
        match self {
            Status::Proven => "proven",
            Status::Conditional(_) => "conditional",
            Status::Tested(_) => "tested",
            Status::Declared => "declared",
        }
    }
    fn json(&self) -> Value {
        match self {
            Status::Conditional(tests) => json!({ "status": self.name(), "if_these_tests_pass": tests }),
            Status::Tested(why) => json!({ "status": self.name(), "reason": why }),
            _ => json!({ "status": self.name() }),
        }
    }
}

/// Something that holds for a table or column
#[derive(Clone)]
pub struct Statement {
    /// In plain words
    pub text: String,
    /// As written in the language. Empty if sqpt found it without a contract
    pub code: String,
    pub status: Status,
}

impl Statement {
    fn json(&self) -> Value {
        let mut v = json!({ "text": self.text });
        if !self.code.is_empty() {
            v["code"] = json!(self.code);
        }
        for (k, x) in self.status.json().as_object().expect("an object") {
            v[k] = x.clone();
        }
        v
    }
}

pub struct Description {
    pub text: String,
    /// The column that it was inherited from
    pub from: Option<Column>,
}

pub struct ColumnDoc {
    pub name: String,
    pub ty: &'static str,
    pub description: Option<Description>,
    pub known: Vec<Statement>,
    /// How it is calculated. Empty if it is a column of another table without changes
    pub calculation: Vec<Step>,
    /// The columns that the value is calculated from
    pub from: BTreeSet<Column>,
    /// The columns of sources where the value starts
    pub origins: BTreeSet<Column>,
    /// The columns that are calculated from this one
    pub to: BTreeSet<Column>,
    /// Models that use it to choose, join or group rows
    pub filters: BTreeSet<RelId>,
}

impl ColumnDoc {
    /// The models that use this column for anything
    pub fn users(&self) -> BTreeSet<RelId> {
        self.to.iter().map(|c| c.0).chain(self.filters.iter().copied()).collect()
    }
}

/// The way to a column inside one model, one query at a time
pub struct Inside {
    /// The calculation in this query only
    pub code: Vec<String>,
    /// Columns of queries in `with`, sources and other models
    pub from: BTreeSet<Column>,
}

/// A query in `with`
pub struct WithDoc {
    pub name: String,
    pub description: Option<String>,
    pub grain: Option<Vec<String>>,
    pub statements: Vec<Statement>,
    pub columns: Vec<WithColumn>,
    pub reads: BTreeSet<RelId>,
}

pub struct WithColumn {
    pub name: String,
    pub ty: &'static str,
    pub description: Option<String>,
    pub known: Vec<Statement>,
    pub inside: Inside,
}

pub struct TableDoc {
    pub id: RelId,
    pub name: String,
    pub kind: &'static str,
    /// The name in the database
    pub database_name: String,
    /// `view` or `table`. None for a source
    pub storage: Option<&'static str>,
    pub file: String,
    pub description: Option<String>,
    /// The columns that identify one row
    pub grain: Option<Vec<String>>,
    pub statements: Vec<Statement>,
    pub columns: Vec<ColumnDoc>,
    /// The queries in `with` that are used
    pub with: BTreeMap<RelId, WithDoc>,
    /// For each column, the last step inside the model
    pub inside: Vec<Inside>,
    /// What the last query reads, including queries in `with`
    pub reads_inside: BTreeSet<RelId>,
    pub reads: BTreeSet<RelId>,
    pub read_by: BTreeSet<RelId>,
    /// All models that a change could affect
    pub affects: BTreeSet<RelId>,
    pub functions: BTreeSet<usize>,
    pub sql: Option<String>,
    pub page: String,
}

pub struct FunctionDoc {
    pub name: String,
    pub description: Option<String>,
    /// Name, type and description. The last one is `result`
    pub params: Vec<(String, &'static str, Option<String>)>,
    pub statements: Vec<Statement>,
    pub calculation: String,
    pub file: String,
    pub models: BTreeSet<RelId>,
    pub functions: BTreeSet<usize>,
    /// The number of places that call it
    pub calls: usize,
    pub page: String,
}

pub struct Catalog {
    pub title: String,
    pub tables: BTreeMap<RelId, TableDoc>,
    pub functions: Vec<FunctionDoc>,
}

fn is_table(p: &Program, r: RelId) -> bool {
    matches!(p.rels[r].kind, RelKind::Source { .. } | RelKind::Model { .. })
}

/// The columns that column `c` is calculated from, one step back
fn inputs(p: &Program, r: RelId, c: usize) -> Vec<Column> {
    let rel = &p.rels[r];
    if let Some(q) = rel.query() {
        return q.items[c].columns().into_iter().map(|(t, c)| (q.tables[t].rel, c)).collect();
    }
    rel.union()
        .map_or(vec![], |(parts, _)| parts.iter().map(|part| (*part, c)).collect())
}

/// Follows the columns of `with` and `union` back to sources and models
fn table_columns(p: &Program, start: Vec<Column>) -> BTreeSet<Column> {
    let (mut out, mut seen, mut stack) = (BTreeSet::new(), BTreeSet::new(), start);
    while let Some(x) = stack.pop() {
        if is_table(p, x.0) {
            out.insert(x);
        } else if seen.insert(x) {
            stack.extend(inputs(p, x.0, x.1));
        }
    }
    out
}

/// The SELECTs of a relation: one, or those of its `union`
fn selects(p: &Program, r: RelId) -> Vec<&Query> {
    let rel = &p.rels[r];
    match rel.union() {
        Some((parts, _)) => parts.iter().flat_map(|part| selects(p, *part)).collect(),
        None => rel.query().into_iter().collect(),
    }
}

fn one_step(p: &Program, r: RelId, c: usize) -> Inside {
    let (mut code, mut from) = (vec![], BTreeSet::new());
    for q in selects(p, r) {
        let e = &q.items[c];
        from.extend(e.columns().into_iter().map(|(t, c)| (q.tables[t].rel, c)));
        let text = p.show(q, e);
        if !matches!(e, Expr::Col(..)) && !code.contains(&text) {
            code.push(text);
        }
    }
    Inside { code, from }
}

fn direct_reads(p: &Program, r: RelId) -> BTreeSet<RelId> {
    selects(p, r).iter().flat_map(|q| q.tables.iter().map(|t| t.rel)).collect()
}

fn grain_names(p: &Program, r: RelId, k: Option<&ClaimKind>) -> Option<Vec<String>> {
    match k {
        Some(ClaimKind::Grain(g)) => Some(g.iter().map(|c| p.rels[r].cols[*c].name.clone()).collect()),
        _ => None,
    }
}

fn with_doc(p: &Program, proof: &Proof, r: RelId) -> WithDoc {
    let rel = &p.rels[r];
    let columns = (0..rel.cols.len()).map(|c| WithColumn {
        name: rel.cols[c].name.clone(),
        ty: rel.cols[c].ty.name(),
        description: description(p, r, c).map(|d| d.0),
        known: known(p, proof, r, c),
        inside: one_step(p, r, c),
    });
    WithDoc {
        name: rel.name.clone(),
        description: rel.docs.table.clone(),
        grain: grain_names(p, r, rel.grain_claim().map(|c| &c.kind)),
        statements: statements(p, proof, r).into_iter().map(|s| s.statement).collect(),
        columns: columns.collect(),
        reads: direct_reads(p, r),
    }
}

/// The relation itself and its `with` and `union`, as far as they are used
fn inside(p: &Program, r: RelId) -> BTreeSet<RelId> {
    let (mut out, mut stack) = (BTreeSet::new(), vec![r]);
    while let Some(x) = stack.pop() {
        if out.insert(x) {
            let rel = &p.rels[x];
            stack.extend(
                rel.query()
                    .iter()
                    .flat_map(|q| q.tables.iter().map(|t| t.rel))
                    .filter(|t| !is_table(p, *t)),
            );
            stack.extend(rel.union().iter().flat_map(|(parts, _)| parts.iter()));
        }
    }
    out
}

/// One calculation on the way to the value of a column
#[derive(Clone, PartialEq)]
pub struct Step {
    /// The column of `with` that it calculates. Empty for the column itself
    pub name: String,
    pub code: String,
}

impl Step {
    pub fn text(&self) -> String {
        if self.name.is_empty() {
            self.code.clone()
        } else {
            format!("{} = {}", self.name, self.code)
        }
    }
}

/// The calculations of a column, from the last one back to the columns of other tables. Empty if it is only passed on
fn calculation(p: &Program, r: RelId, c: usize, name: &str, out: &mut Vec<Step>) {
    let rel = &p.rels[r];
    if is_table(p, r) && !name.is_empty() {
        return; // Shown at that table
    }
    if let Some((parts, _)) = rel.union() {
        return parts.iter().for_each(|part| calculation(p, *part, c, name, out));
    }
    let Some(q) = rel.query() else { return };
    let e = &q.items[c];
    if let Expr::Col(t, i) = e {
        let from = q.tables[*t].rel;
        if !is_table(p, from) {
            calculation(p, from, *i, name, out);
        }
        return;
    }
    let step = Step {
        name: name.into(),
        code: p.show(q, e),
    };
    if out.contains(&step) {
        return;
    }
    out.push(step);
    for (t, i) in e.columns() {
        calculation(p, q.tables[t].rel, i, &p.show(q, &Expr::Col(t, i)), out);
    }
}

/// The description of a column, or that of the column that it passes on
fn description(p: &Program, r: RelId, c: usize) -> Option<(String, Column)> {
    let rel = &p.rels[r];
    if let Some(d) = rel.docs.column(c) {
        return Some((d.into(), (r, c)));
    }
    if let Some(q) = rel.query() {
        return match &q.items[c] {
            Expr::Col(t, i) => description(p, q.tables[*t].rel, *i),
            _ => None,
        };
    }
    // Every SELECT must have the same one, except those where the column is only NULL
    let (parts, _) = rel.union()?;
    let mut used = parts
        .iter()
        .filter(|x| p.rels[**x].query().is_none_or(|q| q.items[c] != Expr::Null));
    let first = description(p, *used.next()?, c)?;
    used.all(|x| description(p, *x, c).is_some_and(|d| d.0 == first.0)).then_some(first)
}

fn tests(p: &Program, deps: &Deps) -> Vec<String> {
    deps.iter()
        .map(|(r, n)| format!("{}: {}", report::full_name(p, *r), p.claim_text(*r, &p.rels[*r].claims[*n])))
        .collect()
}

fn from_deps(p: &Program, deps: &Deps, r: RelId) -> Status {
    let source = p.rels[r].is_source();
    match deps.iter().next() {
        _ if source => Status::Declared,
        None => Status::Proven,
        // A test of this table is the statement itself, not a condition for it
        Some((t, n)) if *t == r && deps.len() == 1 => Status::Tested(p.rels[r].claims[*n].tested.clone().unwrap_or_default()),
        Some(_) => Status::Conditional(tests(p, deps)),
    }
}

fn column_name(p: &Program, (r, c): Column) -> String {
    format!("{}.{}", p.rels[r].name, p.rels[r].cols[c].name)
}

fn compared(op: BinOp, v: Dec) -> String {
    match op {
        BinOp::Ge => format!("at least {v}"),
        BinOp::Gt => format!("more than {v}"),
        BinOp::Le => format!("at most {v}"),
        BinOp::Lt => format!("less than {v}"),
        _ => format!("{v}"),
    }
}

/// Constants as people write them, without the quotes of SQL
fn constants(values: &[Expr]) -> String {
    let one = |v: &Expr| match v {
        Expr::Str(s) if s.is_empty() => "an empty text".to_string(),
        Expr::Str(s) | Expr::Date(s) => s.clone(),
        Expr::Num { value, .. } => value.to_string(),
        Expr::Bool(b) => b.to_string(),
        _ => unreachable!("constants only"),
    };
    values.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// A contract in plain words
fn words(p: &Program, r: RelId, k: &ClaimKind) -> String {
    let name = |c: usize| p.rels[r].cols[c].name.as_str();
    match k {
        ClaimKind::Grain(g) => one_row(&g.iter().map(|c| name(*c).to_string()).collect::<Vec<_>>()),
        ClaimKind::NotNull(c) => format!("{} always has a value", name(*c)),
        ClaimKind::IsNull(c) => format!("{} has no value (NULL)", name(*c)),
        ClaimKind::Cmp(c, op, v) => format!("{} always has a value, which is {}", name(*c), compared(*op, *v)),
        ClaimKind::NullOr(c, op, v) => format!("{} is {}, or has no value (NULL)", name(*c), compared(*op, *v)),
        ClaimKind::OneOf { col, values, null } => {
            let one = if values.len() > 1 { "one of: " } else { "" };
            let null = if *null { ", or has no value (NULL)" } else { "" };
            format!("{} is {one}{}{null}", name(*col), constants(values))
        }
        ClaimKind::Implies(a, k) => format!("Where {}: {}", p.condition_text(r, a), words(p, r, k)),
        ClaimKind::SumEq(c, t, j) => format!("The total of {} is the same as the total of {}", name(*c), column_name(p, (*t, *j))),
        ClaimKind::References(c, t, j) => format!("Every value of {} exists in {}", name(*c), column_name(p, (*t, *j))),
        ClaimKind::Row(e) => format!("In every row: {}", p.condition_text(r, e)),
    }
}

pub fn one_row(grain: &[String]) -> String {
    format!("One row for each {}", grain.join(" and "))
}

/// The columns that a contract is about
fn mentioned(k: &ClaimKind) -> Vec<usize> {
    match k {
        ClaimKind::SumEq(c, ..) | ClaimKind::References(c, ..) => vec![*c],
        ClaimKind::Implies(a, k) => a.columns().into_iter().map(|c| c.1).chain(mentioned(k)).collect(),
        k => k.row_condition().map_or(vec![], |e| e.columns().into_iter().map(|c| c.1).collect()),
    }
}

/// All columns that the value of a column passes through or is calculated from
fn ancestors(p: &Program, x: Column) -> BTreeSet<Column> {
    let (mut out, mut stack) = (BTreeSet::new(), vec![x]);
    while let Some(x) = stack.pop() {
        for y in inputs(p, x.0, x.1) {
            if out.insert(y) {
                stack.push(y);
            }
        }
    }
    out
}

/// What the proofs know about a column, with or without a contract
fn known(p: &Program, proof: &Proof, r: RelId, c: usize) -> Vec<Statement> {
    let k = proof.known(r, c);
    let mut out = vec![];
    let mut say = |text: String, deps: &Deps| {
        out.push(Statement {
            text,
            code: String::new(),
            status: from_deps(p, deps, r),
        })
    };
    if let Some(d) = k.not_null {
        say("Always has a value".into(), d);
    }
    let few = |v: &[Expr]| v.len() <= 20 && !(v.len() == 2 && matches!(v[0], Expr::Bool(_)));
    match k.values {
        Some((v, d)) if v.is_empty() => say("Never has a value (always NULL)".into(), d),
        Some((v, d)) if few(v) => say(
            if v.len() == 1 {
                format!("Always {}", constants(v))
            } else {
                format!("One of: {}", constants(v))
            },
            d,
        ),
        _ => {
            let bound = |b: Option<(Dec, bool)>, (all, some)| b.map(|(v, excluded)| compared(if excluded { some } else { all }, v));
            let both: Vec<_> = [bound(k.lo, (BinOp::Ge, BinOp::Gt)), bound(k.hi, (BinOp::Le, BinOp::Lt))]
                .into_iter()
                .flatten()
                .collect();
            if let (Some((lo, false)), Some((hi, false))) = (k.lo, k.hi)
                && lo == hi
            {
                say(format!("Always {lo}"), k.range_deps);
            } else if !both.is_empty() {
                let mut s = both.join(" and ");
                s[..1].make_ascii_uppercase();
                say(s, k.range_deps);
            }
        }
    }
    // The lineage already says that a value comes from another table
    let mut seen = ancestors(p, (r, c));
    for (to, d) in k.references {
        if is_table(p, to.0) && *to != (r, c) && seen.insert(*to) {
            say(format!("Every value exists in {}", column_name(p, *to)), d);
        }
    }
    out
}

/// A statement about a table, to repeat at these columns
struct About {
    columns: Vec<usize>,
    statement: Statement,
}

fn statements(p: &Program, proof: &Proof, r: RelId) -> Vec<About> {
    let one = |(c, o): (&Claim, &Outcome)| {
        let status = match (o, &c.tested) {
            (_, Some(why)) => Status::Tested(why.clone()),
            (Outcome::Proven(d), _) if d.is_empty() => Status::Proven,
            (Outcome::Proven(d), _) => Status::Conditional(tests(p, d)),
            _ => return None, // Not written if anything is unproven
        };
        // `known` finds the simple forms
        let columns = match &c.kind {
            k @ (ClaimKind::Implies(..) | ClaimKind::SumEq(..) | ClaimKind::Row(_)) => mentioned(k),
            _ => vec![],
        };
        let statement = Statement {
            text: words(p, r, &c.kind),
            code: p.claim_text(r, c),
            status,
        };
        Some(About { columns, statement })
    };
    p.rels[r].claims.iter().zip(&proof.outcomes[r]).filter_map(one).collect()
}

/// A `check` in plain words, and whether `known` leaves it out
fn check_words(p: &Program, r: RelId, e: &Expr) -> (String, bool) {
    let column = |x: &Expr| if let Expr::Col(_, c) = x { Some(*c) } else { None };
    let converts = |x: &Expr| match x {
        Expr::IsNull(x, true) => match &**x {
            Expr::Cast { x, to, .. } => column(x).map(|c| (c, *to)),
            _ => None,
        },
        _ => None,
    };
    let converted = match e {
        Expr::Bin(BinOp::Or, a, b) => converts(b).filter(|(c, _)| matches!(&**a, Expr::IsNull(x, false) if column(x) == Some(*c))),
        e => converts(e),
    };
    if let Some((c, to)) = converted {
        let name = &p.rels[r].cols[c].name;
        return (format!("Every value of {name} can be converted to {}", to.name()), true);
    }
    let text = p.condition_text(r, e).replace(['\n', '\r'], " ");
    let simple = match e {
        Expr::IsNull(x, true) => column(x).is_some(),
        Expr::Bin(op, a, b) => op.is_comparison() && *op != BinOp::Ne && column(a).is_some() && b.is_const(),
        Expr::In(x, l, false) => column(x).is_some() && l.iter().all(Expr::is_const),
        _ => false,
    };
    // Like a CHECK constraint, a condition that is NULL passes
    let null = if matches!(e, Expr::IsNull(..)) { "" } else { ", or this is NULL" };
    (format!("Rule: {text}{null}"), !simple)
}

/// The definition that contains a position: a source or model, or a function
#[derive(Clone, Copy)]
enum Definition {
    Table(RelId),
    Function(usize),
}

impl Catalog {
    /// `proofs` has one proof for each function, and then the one for the tables
    pub fn new(sql: &Emitter, proofs: &[&Proof], files: &[SourceFile], title: String) -> Catalog {
        let p = sql.p;
        let (proof, function_proofs) = proofs.split_last().expect("at least the tables");
        let file = |s: Span| p.files.get(s.file).unwrap_or(&files[s.file].name).clone();
        let mut tables = BTreeMap::new();
        for (r, rel) in p.rels.iter().enumerate().filter(|(r, _)| is_table(p, *r)) {
            let (mut statements, mut grain) = (statements(p, proof, r), rel.grain_claim().map(|c| &c.kind));
            let declared;
            if let RelKind::Source { grain: g, checks, .. } = &rel.kind {
                declared = g.clone().map(ClaimKind::Grain);
                grain = declared.as_ref();
                let mut say = |columns, text, code| {
                    let status = Status::Declared;
                    let statement = Statement { text, code, status };
                    statements.push(About { columns, statement });
                };
                if let Some(g) = grain {
                    let claim = Claim {
                        kind: g.clone(),
                        tested: None,
                        span: rel.span,
                    };
                    say(vec![], words(p, r, g), p.claim_text(r, &claim));
                }
                for e in checks {
                    let (text, extra) = check_words(p, r, e);
                    let columns = e.columns().into_iter().map(|c| c.1).filter(|_| extra).collect();
                    let code = p.condition_text(r, e).replace(['\n', '\r'], " ");
                    say(columns, text, format!("check ({code})"));
                }
            }
            let grain = grain_names(p, r, grain);
            let columns = (0..rel.cols.len())
                .map(|c| {
                    let mut known = known(p, proof, r, c);
                    let extra = statements.iter().filter(|s| s.columns.contains(&c));
                    known.extend(extra.map(|s| s.statement.clone()));
                    let mut calculated = vec![];
                    calculation(p, r, c, "", &mut calculated);
                    ColumnDoc {
                        name: rel.cols[c].name.clone(),
                        ty: rel.cols[c].ty.name(),
                        description: description(p, r, c).map(|(text, from)| Description {
                            text,
                            from: (from.0 != r && is_table(p, from.0)).then_some(from),
                        }),
                        known,
                        calculation: calculated,
                        from: table_columns(p, inputs(p, r, c)),
                        origins: BTreeSet::new(),
                        to: BTreeSet::new(),
                        filters: BTreeSet::new(),
                    }
                })
                .collect();
            let kind = report::kind_name(p, r);
            tables.insert(
                r,
                TableDoc {
                    id: r,
                    name: rel.name.clone(),
                    kind,
                    database_name: sql.physical(r),
                    storage: (!rel.is_source()).then_some(if rel.is_materialized() { "table" } else { "view" }),
                    file: file(rel.span),
                    description: rel.docs.table.clone(),
                    grain,
                    statements: statements.into_iter().map(|s| s.statement).collect(),
                    columns,
                    with: inside(p, r)
                        .into_iter()
                        .filter(|x| matches!(p.rels[*x].kind, RelKind::Cte { .. }))
                        .map(|x| (x, with_doc(p, proof, x)))
                        .collect(),
                    inside: (0..rel.cols.len()).map(|c| one_step(p, r, c)).collect(),
                    reads_inside: direct_reads(p, r),
                    reads: BTreeSet::new(),
                    read_by: BTreeSet::new(),
                    affects: BTreeSet::new(),
                    functions: BTreeSet::new(),
                    sql: (!rel.is_source()).then(|| sql.create_sql(r)),
                    page: format!("tables/{kind}.{}.html", rel.sql_name()),
                },
            );
        }
        let mut functions: Vec<FunctionDoc> = p
            .functions
            .iter()
            .zip(function_proofs)
            .map(|(f, proof)| {
                let rel = &f.program.rels[1];
                let q = rel.query().expect("a function is one calculation");
                let mut params: Vec<_> = (1..rel.cols.len())
                    .map(|c| {
                        (
                            rel.cols[c].name.clone(),
                            rel.cols[c].ty.name(),
                            rel.docs.column(c).map(String::from),
                        )
                    })
                    .collect();
                params.push(("result".into(), f.returns.name(), rel.docs.column(0).map(String::from)));
                FunctionDoc {
                    name: f.name.clone(),
                    description: rel.docs.table.clone(),
                    params,
                    statements: statements(&f.program, proof, 1).into_iter().map(|s| s.statement).collect(),
                    calculation: f.program.show(q, &q.items[0]),
                    file: file(f.span),
                    models: BTreeSet::new(),
                    functions: BTreeSet::new(),
                    calls: 0,
                    page: format!("functions/{}.html", sql_name(&f.name)),
                }
            })
            .collect();
        use_of_tables(p, &mut tables);
        use_of_functions(p, &mut tables, &mut functions);
        Catalog { title, tables, functions }
    }

    pub fn column(&self, (r, c): Column) -> &ColumnDoc {
        &self.tables[&r].columns[c]
    }

    /// How many columns have a description, and how many columns there are
    pub fn described(&self) -> (usize, usize) {
        let all = || self.tables.values().flat_map(|t| &t.columns);
        (all().filter(|c| c.description.is_some()).count(), all().count())
    }

    pub fn json(&self) -> Value {
        let column = |(r, c): &Column| json!({ "table": self.tables[r].name, "column": self.column((*r, *c)).name });
        let columns = |v: &BTreeSet<Column>| v.iter().map(column).collect::<Vec<_>>();
        let names = |v: &BTreeSet<RelId>| v.iter().map(|r| self.tables[r].name.as_str()).collect::<Vec<_>>();
        let known = |v: &[Statement]| v.iter().map(Statement::json).collect::<Vec<_>>();
        let function_names = |v: &BTreeSet<usize>| v.iter().map(|f| self.functions[*f].name.as_str()).collect::<Vec<_>>();
        let tables = self.tables.values().map(|t| {
            let step = |i: &Inside| {
                let from = i.from.iter().map(|x| match t.with.get(&x.0) {
                    Some(w) => json!({ "with": w.name, "column": w.columns[x.1].name }),
                    None => column(x),
                });
                json!({ "calculation": i.code, "from": from.collect::<Vec<_>>() })
            };
            json!({
                "name": t.name,
                "kind": t.kind,
                "database_name": t.database_name,
                "storage": t.storage,
                "description": t.description,
                "grain": t.grain,
                "known": known(&t.statements),
                "columns": t.columns.iter().zip(&t.inside).map(|(c, i)| json!({
                    "last_step": step(i),
                    "name": c.name,
                    "type": c.ty,
                    "description": c.description.as_ref().map(|d| &d.text),
                    "description_from": c.description.as_ref().and_then(|d| d.from.as_ref()).map(column),
                    "known": known(&c.known),
                    "calculation": c.calculation.iter().map(|s| json!({ "with_column": (!s.name.is_empty()).then_some(&s.name), "code": s.code })).collect::<Vec<_>>(),
                    "from": columns(&c.from),
                    "origins": columns(&c.origins),
                    "used_in_columns": columns(&c.to),
                    "used_for_rows_in": names(&c.filters),
                    "use_count": c.users().len(),
                })).collect::<Vec<_>>(),
                "with": t.with.values().map(|w| json!({
                    "name": w.name,
                    "description": w.description,
                    "grain": w.grain,
                    "known": known(&w.statements),
                    "columns": w.columns.iter().map(|c| json!({
                        "name": c.name,
                        "type": c.ty,
                        "description": c.description,
                        "known": known(&c.known),
                        "last_step": step(&c.inside),
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "reads": names(&t.reads),
                "read_by": names(&t.read_by),
                "use_count": t.read_by.len(),
                "affects": names(&t.affects),
                "functions": function_names(&t.functions),
                "file": t.file,
                "page": t.page,
            })
        });
        let functions = self.functions.iter().map(|f| {
            json!({
                "name": f.name,
                "description": f.description,
                "parameters": f.params[..f.params.len() - 1].iter().map(|(n, t, d)| json!({ "name": n, "type": t, "description": d })).collect::<Vec<_>>(),
                "returns": f.params.last().map(|(_, t, d)| json!({ "type": t, "description": d })),
                "known": known(&f.statements),
                "calculation": f.calculation,
                "used_in_models": names(&f.models),
                "used_in_functions": function_names(&f.functions),
                "use_count": f.models.len() + f.functions.len(),
                "call_count": f.calls,
                "file": f.file,
                "page": f.page,
            })
        });
        json!({
            "generator": NAME,
            "title": self.title,
            "tables": tables.collect::<Vec<_>>(),
            "functions": functions.collect::<Vec<_>>(),
        })
    }
}

/// Fills in the lineage and the use of tables and columns
fn use_of_tables(p: &Program, tables: &mut BTreeMap<RelId, TableDoc>) {
    let ids: Vec<RelId> = tables.keys().copied().collect();
    // Tables are in dependency order, so the inputs of each one are complete
    for r in ids {
        for c in 0..p.rels[r].cols.len() {
            let from = tables[&r].columns[c].from.clone();
            let mut origins = BTreeSet::new();
            for x in &from {
                tables.get_mut(&x.0).expect("a table").columns[x.1].to.insert((r, c));
                if p.rels[x.0].is_source() {
                    origins.insert(*x);
                }
                origins.extend(tables[&x.0].columns[x.1].origins.iter().copied());
            }
            tables.get_mut(&r).expect("a table").columns[c].origins = origins;
        }
        for q in inside(p, r).into_iter().filter_map(|x| p.rels[x].query()) {
            for t in q.tables.iter().map(|t| t.rel).filter(|t| is_table(p, *t)) {
                tables.get_mut(&r).expect("a table").reads.insert(t);
                tables.get_mut(&t).expect("a table").read_by.insert(r);
            }
            let rows = q
                .tables
                .iter()
                .filter_map(|t| t.on.as_ref())
                .chain(&q.where_)
                .chain(&q.group_by)
                .chain(&q.having);
            let columns = rows.flat_map(Expr::columns).map(|(t, c)| (q.tables[t].rel, c)).collect();
            for (t, c) in table_columns(p, columns) {
                tables.get_mut(&t).expect("a table").columns[c].filters.insert(r);
            }
        }
        let mut stack: Vec<RelId> = tables[&r].reads.iter().copied().collect();
        let mut seen = BTreeSet::new();
        while let Some(x) = stack.pop() {
            if seen.insert(x) {
                tables.get_mut(&x).expect("a table").affects.insert(r);
                stack.extend(&tables[&x].reads);
            }
        }
    }
}

/// Finds the definition that each call is in: the last one that starts before it in the same file
fn use_of_functions(p: &Program, tables: &mut BTreeMap<RelId, TableDoc>, functions: &mut [FunctionDoc]) {
    let mut starts: Vec<(Span, Definition)> = tables.keys().map(|r| (p.rels[*r].span, Definition::Table(*r))).collect();
    starts.extend(p.functions.iter().enumerate().map(|(i, f)| (f.span, Definition::Function(i))));
    for (call, f) in &p.calls {
        functions[*f].calls += 1;
        let before = starts.iter().filter(|(s, _)| s.file == call.file && s.start <= call.start);
        match before.max_by_key(|(s, _)| s.start) {
            Some((_, Definition::Table(r))) => {
                functions[*f].models.insert(*r);
                tables.get_mut(r).expect("a table").functions.insert(*f);
            }
            Some((_, Definition::Function(i))) => {
                functions[*f].functions.insert(*i);
            }
            None => {}
        }
    }
}
