//! What the documentation shows about each table, column and function: descriptions, what is known, lineage and use.
//!
//! Between tables, the lineage leaves out `with`: a column of a model comes from columns of sources and other models.
//! Inside a model, it goes through each query in `with`. The SELECTs of a `union` are never separate.

use super::known::{About, declarations, known, statements};
use super::lineage::*;
use crate::report::{self, Counts};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::*;
use sqpt_core::prove::{Proof, Verdict};
use sqpt_core::sql_name;
use sqpt_syntax::{SourceFile, Span};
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
            Status::Proven => Verdict::Proven.name(),
            Status::Conditional(_) => Verdict::Conditional.name(),
            Status::Tested(_) => Verdict::Tested.name(),
            Status::Declared => "declared",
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

pub struct Description {
    pub text: String,
    /// The column that it was inherited from
    pub from: Option<Column>,
}

pub struct ColumnDoc {
    pub name: String,
    pub ty: String,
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
    pub ty: String,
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
    /// The CSV file of a source
    pub data: Option<String>,
    /// `view` or `table`. None for a source, unless it has a file
    pub storage: Option<&'static str>,
    pub file: String,
    pub description: Option<String>,
    /// The columns that identify one row
    pub grain: Option<Vec<String>>,
    pub statements: Vec<Statement>,
    /// Includes those of its queries in `with`. None for a source
    pub contracts: Option<Counts>,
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
    pub contracts: Counts,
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
    /// How many models have a contract other than `grain`, and how many models there are
    pub beyond_grain: (usize, usize),
}

pub(super) fn is_table(p: &Program, r: RelId) -> bool {
    matches!(p.rels[r].kind, RelKind::Source { .. } | RelKind::Model { .. })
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
        ty: rel.type_text(c),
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

/// The description of a column, or that of the column that it passes on
fn description(p: &Program, r: RelId, c: usize) -> Option<(String, Column)> {
    let rel = &p.rels[r];
    if let Some(d) = rel.docs.column(c) {
        return Some((d.into(), (r, c)));
    }
    if let Some(q) = rel.written() {
        return match &q.items[c] {
            Expr::Col(t, i) => description(p, q.tables[*t].rel, *i),
            _ => None,
        };
    }
    // Every SELECT must have the same one, except those where the column is only NULL
    let (parts, _) = rel.parts()?;
    let mut used = parts
        .iter()
        .filter(|x| p.rels[**x].query().is_none_or(|q| q.items[c] != Expr::Null));
    let first = description(p, *used.next()?, c)?;
    used.all(|x| description(p, *x, c).is_some_and(|d| d.0 == first.0)).then_some(first)
}

pub(super) fn column_name(p: &Program, (r, c): Column) -> String {
    format!("{}.{}", p.rels[r].name, p.rels[r].cols[c].name)
}

/// The definition that contains a position: a source or model, or a function
#[derive(Clone, Copy)]
enum Definition {
    Table(RelId),
    Function(usize),
}

fn file_name(p: &Program, files: &[SourceFile], s: Span) -> String {
    p.files.get(s.file).unwrap_or(&files[s.file].name).clone()
}

/// Everything except the use by other tables, which needs all of them
fn table_doc(sql: &Emitter, proof: &Proof, files: &[SourceFile], r: RelId) -> TableDoc {
    let p = sql.p;
    let rel = &p.rels[r];
    let mut statements = statements(p, proof, r);
    statements.extend(declarations(p, r));
    let grain = match &rel.kind {
        RelKind::Source { grain, .. } => grain.clone().map(ClaimKind::Grain),
        _ => rel.grain_claim().map(|c| c.kind.clone()),
    };
    let kind = report::kind_name(p, r);
    TableDoc {
        id: r,
        name: rel.name.clone(),
        kind,
        database_name: sql.physical(r),
        data: rel.csv().map(|f| f.path.clone()),
        storage: rel.is_created().then_some(if rel.is_created_as_table() { "table" } else { "view" }),
        file: file_name(p, files, rel.span),
        description: rel.docs.table.clone(),
        grain: grain_names(p, r, grain.as_ref()),
        columns: (0..rel.cols.len()).map(|c| column_doc(p, proof, (r, c), &statements)).collect(),
        statements: statements.into_iter().map(|s| s.statement).collect(),
        contracts: match &rel.kind {
            RelKind::Model { ctes, .. } => Some(Counts::new(proof, ctes.iter().copied().chain([r]))),
            _ => None,
        },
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
    }
}

fn column_doc(p: &Program, proof: &Proof, (r, c): Column, table: &[About]) -> ColumnDoc {
    let col = &p.rels[r].cols[c];
    let mut known = known(p, proof, r, c);
    known.extend(table.iter().filter(|s| s.columns.contains(&c)).map(|s| s.statement.clone()));
    let mut steps = vec![];
    calculation(p, r, c, "", &mut steps);
    ColumnDoc {
        name: col.name.clone(),
        ty: p.rels[r].type_text(c),
        description: description(p, r, c).map(|(text, from)| Description {
            text,
            from: (from.0 != r && is_table(p, from.0)).then_some(from),
        }),
        known,
        calculation: steps,
        from: table_columns(p, inputs(p, r, c)),
        origins: BTreeSet::new(),
        to: BTreeSet::new(),
        filters: BTreeSet::new(),
    }
}

/// Everything except the use
fn function_doc(p: &Program, f: &Function, proof: &Proof, files: &[SourceFile]) -> FunctionDoc {
    let rel = &f.program.rels[1];
    let q = rel.query().expect("a function is one calculation");
    let about = |c: usize| rel.docs.column(c).map(String::from);
    let params = (1..rel.cols.len()).map(|c| (rel.cols[c].name.clone(), rel.cols[c].ty.name(), about(c)));
    FunctionDoc {
        name: f.name.clone(),
        description: rel.docs.table.clone(),
        params: params.chain([("result".into(), f.returns.name(), about(0))]).collect(),
        statements: statements(&f.program, proof, 1).into_iter().map(|s| s.statement).collect(),
        contracts: Counts::new(proof, [1]),
        calculation: f.program.show(q, &q.items[0]),
        file: file_name(p, files, f.span),
        models: BTreeSet::new(),
        functions: BTreeSet::new(),
        calls: 0,
        page: format!("functions/{}.html", sql_name(&f.name)),
    }
}

impl Catalog {
    /// `proofs` has one proof for each function, and then the one for the tables
    pub fn new(sql: &Emitter, proofs: &[&Proof], files: &[SourceFile], title: String) -> Catalog {
        let p = sql.p;
        let (proof, function_proofs) = proofs.split_last().expect("at least the tables");
        let ids = (0..p.rels.len()).filter(|r| is_table(p, *r));
        let mut tables = ids.map(|r| (r, table_doc(sql, proof, files, r))).collect();
        let functions = p.functions.iter().zip(function_proofs);
        let mut functions: Vec<_> = functions.map(|(f, proof)| function_doc(p, f, proof, files)).collect();
        use_of_tables(p, &mut tables);
        use_of_functions(p, &mut tables, &mut functions);
        Catalog {
            title,
            tables,
            functions,
            beyond_grain: report::beyond_grain(p),
        }
    }

    pub fn column(&self, (r, c): Column) -> &ColumnDoc {
        &self.tables[&r].columns[c]
    }

    /// The contracts of all models and functions, the same as `check` counts
    pub fn contracts(&self) -> Counts {
        let tables = self.tables.values().filter_map(|t| t.contracts);
        tables.chain(self.functions.iter().map(|f| f.contracts)).sum()
    }

    /// How many columns have a description, and how many columns there are
    pub fn described(&self) -> (usize, usize) {
        let all = || self.tables.values().flat_map(|t| &t.columns);
        (all().filter(|c| c.description.is_some()).count(), all().count())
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
