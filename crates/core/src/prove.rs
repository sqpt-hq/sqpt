//! The prover.
//!
//! Soundness matters most: a contract reported as proven must hold on any data that satisfies the assumptions.
//! When in doubt, report it as unproven. Only source declarations, proven contracts and `tested` contracts may be assumed.

mod casts;
mod explain;
mod facts;
mod fault;
mod keys;
mod linear;
mod missing;
mod nulls;
mod parts;
mod range;
mod references;
mod rows;
mod scalar;
mod time;
mod values;
mod window;

use crate::eval::{compare_constants, convert_constant};
use crate::full::split;
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Round, Span};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub use casts::BadCast;
pub use explain::{Explanation, Fanout, Fix, Unit, explain};
pub use facts::Known;
use facts::*;
pub use fault::Fault;
pub use keys::grain_candidates;
use keys::*;
use missing::Again;
pub use missing::missing_contracts;
pub use nulls::BadNotIn;
use nulls::*;
use parts::Parts;
use range::*;
use values::Domain;
pub use values::Gap;
pub use window::Tie;

/// The `tested` contracts that a proof relies on (table, contract index). If empty, the proof is unconditional.
pub type Deps = BTreeSet<(RelId, usize)>;

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Proven(Deps),
    /// `tested`: checked by a test at run time
    Tested,
    /// Unproven, with the reasons
    Unproven(Vec<String>),
}

/// An outcome as people see it. A proof that relies on tests has its own name
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    Conditional,
    Tested,
    Unproven,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Proven => "proven",
            Verdict::Conditional => "conditional",
            Verdict::Tested => "tested",
            Verdict::Unproven => "unproven",
        }
    }
}

impl Outcome {
    pub fn verdict(&self) -> Verdict {
        match self {
            Outcome::Proven(tests) if tests.is_empty() => Verdict::Proven,
            Outcome::Proven(_) => Verdict::Conditional,
            Outcome::Tested => Verdict::Tested,
            Outcome::Unproven(_) => Verdict::Unproven,
        }
    }

    pub fn is_unproven(&self) -> bool {
        self.verdict() == Verdict::Unproven
    }
}

impl Proof {
    /// Whether it is certain, without any condition, that running it again on the same data gives the same result
    pub fn stable(&self, r: RelId) -> bool {
        self.facts[r].stable.as_ref().is_some_and(Deps::is_empty)
    }

    /// What is known about a column, with or without a contract. Unproven contracts add nothing
    pub fn known(&self, r: RelId, c: usize) -> Known<'_> {
        let f = &self.facts[r].cols[c];
        Known {
            not_null: f.not_null.as_ref(),
            values: f.domain.as_ref(),
            lo: f.range.lo,
            hi: f.range.hi,
            range_deps: &f.range.deps,
            references: &f.refs,
        }
    }
}

/// Source columns with an equal total, and what that relies on
type Totals = Vec<((RelId, usize), Deps)>;

// ---------------------------------------------------------------- Proofs about a query

/// What every proof about a table needs
#[derive(Clone, Copy)]
struct Context<'a> {
    p: &'a Program,
    /// The facts about all tables so far
    facts: &'a [Facts],
    /// The scale to which the product of two decimals is rounded (depends on the dialect)
    product_scale: Option<u32>,
    fault: Fault,
}

impl<'a> Context<'a> {
    /// With exact arithmetic, for explanations and warnings
    fn exact(p: &'a Program, facts: &'a [Facts]) -> Self {
        Context {
            p,
            facts,
            product_scale: None,
            fault: Fault::None,
        }
    }
}

/// Answers that a prover already found. They only hold while it learns nothing new, so a copy, which usually learns more, starts without them.
/// Without this, the time multiplies with each level of nesting, because the same parts are checked again from several places
#[derive(Default)]
struct Found {
    truth: RefCell<HashMap<Expr, rows::Truth>>,
    non_null: RefCell<HashMap<Expr, Option<Deps>>>,
    range: RefCell<HashMap<Expr, Range>>,
}

impl Clone for Found {
    fn clone(&self) -> Self {
        Found::default()
    }
}

/// The steps that one contract can take. Conditions multiply with each other, so a few rare ones would take minutes. Those stay unproven.
/// This counts steps and not time, so the result is the same on every machine
const MAX_WORK: usize = 200_000;

/// The steps that are left. Copies of a prover work on the same contract, so they share them
#[derive(Clone)]
struct Work(Rc<Cell<usize>>);

impl Work {
    fn new() -> Self {
        Work(Rc::new(Cell::new(MAX_WORK)))
    }
    /// Before each contract, so that the result does not depend on the other ones
    fn restart(&self) {
        self.0.set(MAX_WORK);
    }
    /// Counts one step. Returns false if none is left
    fn step(&self) -> bool {
        self.0.set(self.0.get().saturating_sub(1));
        !self.is_over()
    }
    fn is_over(&self) -> bool {
        self.0.get() == 0
    }
}

#[derive(Clone)]
struct Prover<'a> {
    p: &'a Program,
    q: &'a Query,
    facts: Vec<&'a Facts>,
    /// The facts about all tables so far
    all: &'a [Facts],
    /// The scale to which the product of two decimals is rounded (depends on the dialect)
    product_scale: Option<u32>,
    fault: Fault,
    /// From here on: what follows from WHERE / INNER JOIN / HAVING, upstream contracts and the assumed branches.
    /// Expressions that are not NULL
    not_null: HashMap<Expr, Deps>,
    /// Expressions that are always NULL
    nulls: HashMap<Expr, Deps>,
    /// Ranges of expressions
    ranges: Vec<(Expr, Range)>,
    /// Expressions with a single known value
    values: HashMap<Expr, (Expr, Deps)>,
    /// Conditions that are true, and conditions that are not true
    truths: Vec<(Expr, bool, Deps)>,
    fds: Rc<Vec<Fd>>,
    /// How many of `fds`, from the start, also hold for the rows that QUALIFY removes
    before_qualify: usize,
    /// Whether this is part of a proof that a text can be converted
    converting: bool,
    /// In an aggregate query, whether this is about one row and not about its group
    one_row: bool,
    /// Whether this is part of checking A, to use a known `A or B` or `A implies B`.
    ///
    /// This can enter the branches of a `case` in A, where the same conditions are known. Checking them again there would multiply the
    /// time with each level, so they are not used. Knowing less there is safe
    choosing: bool,
    /// The tables of LEFT JOINs that are known to have a row here, and the contracts this depends on. None if this is not about rows after the joins, such as in an ON
    matched: Option<BTreeMap<usize, Deps>>,
    /// What is known about all rows of the query, for the arguments of functions with `over`
    every_row: Option<Rc<Prover<'a>>>,
    /// Has to be emptied when anything above changes
    found: Found,
    work: Work,
}

impl<'a> Prover<'a> {
    fn new(cx: Context<'a>, q: &'a Query) -> Self {
        let mut s = Prover::unfiltered(cx.p, q, cx.facts);
        s.product_scale = cx.product_scale;
        s.fault = cx.fault;
        s.matched = Some(BTreeMap::new());
        for e in s.row_conditions().into_iter().chain(&q.having).chain(&q.qualify) {
            s.assume(e, &Deps::new());
        }
        s.apply_upstream();
        s.apply_upstream();
        s.apply_matches();
        s.collect_fds();
        if q.items.iter().chain(&q.qualify).any(|e| !e.windows().is_empty()) {
            s.every_row = Some(Rc::new(s.clone()));
            s.found = Found::default();
        }
        s
    }

    /// Uses only what is known from the referenced tables, before joins and WHERE filter the rows
    fn unfiltered(p: &'a Program, q: &'a Query, all: &'a [Facts]) -> Self {
        Prover {
            p,
            q,
            facts: q.tables.iter().map(|t| &all[t.rel]).collect(),
            all,
            product_scale: None,
            fault: Fault::None,
            not_null: HashMap::new(),
            nulls: HashMap::new(),
            ranges: vec![],
            values: HashMap::new(),
            truths: vec![],
            fds: Rc::new(vec![]),
            before_qualify: 0,
            converting: false,
            one_row: false,
            choosing: false,
            matched: None,
            every_row: None,
            found: Found::default(),
            work: Work::new(),
        }
    }

    fn ty(&self, e: &Expr) -> Option<Type> {
        e.ty(&self.p.query_col_ty(self.q))
    }

    /// Whether the row of this table can be missing, so that its columns are NULL.
    ///
    /// The proofs treat `exists` as an INNER JOIN with one of the matching rows, and `not exists` as a LEFT JOIN that found no match
    fn is_left(&self, t: usize) -> bool {
        matches!(self.q.tables[t].join, Some(JoinKind::Left | JoinKind::NotExists))
    }

    /// Conditions that are true for all remaining rows (not the ON of a LEFT JOIN)
    fn row_conditions(&self) -> Vec<&'a Expr> {
        let q = self.q;
        q.tables
            .iter()
            .filter(|t| t.join != Some(JoinKind::Left))
            .filter(|t| t.join != Some(JoinKind::NotExists) || self.fault == Fault::NotExistsMeansMatch)
            .filter_map(|t| t.on.as_ref())
            .chain(&q.where_)
            .flat_map(Expr::conjuncts)
            .collect()
    }

    /// Whether both sides of an equation are surely "the same value", so that it can be used as a dependency
    fn exact(&self, a: &Expr, b: &Expr) -> bool {
        let (t, u) = (self.ty(a), self.ty(b));
        t.is_some() && t == u && t != Some(Type::Float)
    }

    /// The table name to show to the user
    fn label(&self, t: usize) -> String {
        let table = &self.q.tables[t];
        let rel = &self.p.rels[table.rel];
        let name = &rel.name;
        if rel.short_name() == table.alias {
            format!("`{name}`")
        } else {
            format!("`{name}` (alias {})", table.alias)
        }
    }

    /// 4.3: the range of the value when it is not NULL
    fn range(&self, e: &Expr) -> Range {
        if let Some(r) = self.found.range.borrow().get(e) {
            return r.clone();
        }
        let r = self.find_range(e);
        self.found.range.borrow_mut().insert(e.clone(), r.clone());
        r
    }

    fn find_range(&self, e: &Expr) -> Range {
        let ty = self.ty(e);
        if !ty.is_some_and(Type::is_numeric) {
            return Range {
                empty: *e == Expr::Null,
                ..Range::any()
            };
        }
        let float = ty == Some(Type::Float);
        // The range of a part whose value becomes the value of `e`
        let part = |p: &Self, x: &Expr| {
            let r = p.range(x);
            if float && p.ty(x) != Some(Type::Float) { r.in_float() } else { r }
        };
        let mut r = match e {
            Expr::Bin(BinOp::Div, a, b) => self.ratio(a, b),
            Expr::Agg(AggFunc::Avg, _, Some(a)) => self.average(a),
            // Rounding errors can add up
            Expr::Bin(..) | Expr::Agg(AggFunc::Sum, ..) if float => Range::any(),
            Expr::Num { value, .. } => Range::point(*value),
            Expr::Col(t, c) => self.facts[*t].cols[*c].range.clone(),
            Expr::Neg(x) => self.range(x).neg(),
            Expr::Bin(BinOp::Add, a, b) => self.range(a).add(self.range(b)),
            Expr::Bin(BinOp::Sub, a, b) => self.range(a).add(self.range(b).neg()),
            Expr::Bin(BinOp::Mul, a, b) => {
                let r = self.range(a).mul(self.range(b));
                match self.product_scale {
                    Some(scale)
                        if self.fault != Fault::IgnoresRounding
                            && self.ty(a) == Some(Type::Decimal)
                            && self.ty(b) == Some(Type::Decimal) =>
                    {
                        r.rounded(scale)
                    }
                    _ => r,
                }
            }
            Expr::Cast { x, from: Type::Int, .. } => part(self, x),
            Expr::Coalesce(l) => l.iter().map(|x| part(self, x)).reduce(Range::hull).unwrap_or(Range::any()),
            Expr::Case(w, els) => {
                let (values, deps) = self.reachable(w, els);
                let mut r = values
                    .iter()
                    .filter_map(|(v, p)| Some(part(p, (*v)?)))
                    .reduce(Range::hull)
                    .unwrap_or(Range::empty());
                r.deps.extend(deps);
                r
            }
            Expr::Func(f, l) => self.func_range(f, l, float),
            Expr::Agg(AggFunc::Count, _, a) => {
                // A group has at least one row, so the count is at least 1 if the counted value is not NULL
                let one = if self.fault == Fault::CountAtLeastOne {
                    Some(Deps::new())
                } else if self.q.group_by.is_empty() {
                    None
                } else {
                    a.as_ref().map_or(Some(Deps::new()), |a| self.non_null(a))
                };
                let lo = if one.is_some() { Dec::ONE } else { Dec::ZERO };
                Range {
                    lo: Some((lo, false)),
                    deps: one.unwrap_or_default(),
                    ..Range::any()
                }
            }
            Expr::Window(w) => self.window_range(w, &part),
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.range(a),
            Expr::Agg(AggFunc::Sum, _, Some(a)) => self.range(a).of_sum(self.fault),
            _ => Range::any(),
        };
        for (x, known) in &self.ranges {
            if x == e {
                r.meet(known);
            }
        }
        // From `x >= 0` and `x <> 0`, `x > 0`. The value is not NULL here, so it is enough that `x = 0` is not true
        for (cond, is_true, deps) in &self.truths {
            if let Expr::Bin(op, x, v) = cond
                && *op == (if *is_true { BinOp::Ne } else { BinOp::Eq })
                && **x == *e
                && let Expr::Num { value, .. } = **v
            {
                let ends = [(r.lo, BinOp::Gt), (r.hi, BinOp::Lt)];
                for (_, op) in ends.into_iter().filter(|(end, _)| *end == Some((value, false))) {
                    r.meet(&Range {
                        deps: deps.clone(),
                        ..Range::from_cmp(op, value, ty == Some(Type::Int))
                    });
                }
            }
        }
        r
    }

    /// Whether the joins keep each row of the first table exactly once, and otherwise the reasons
    fn keeps_rows(&self, effect: &str) -> (Deps, Vec<String>) {
        let q = self.q;
        let head = self.label(0);
        let (mut deps, mut why) = (Deps::new(), vec![]);
        let from_head = closure([Attr::Row(0)], &self.fds);
        for t in 1..q.tables.len() {
            let name = self.label(t);
            let test = q.tables[t].is_test();
            if test && self.fault == Fault::ExistsKeepsRows {
                continue;
            }
            if q.tables[t].join == Some(JoinKind::NotExists) {
                why.push(format!("the `not exists` or `not in` with {name} can remove rows of {head}"));
                continue;
            }
            if !self.is_left(t) {
                if self.fault == Fault::SumIgnoresInnerJoin {
                    continue;
                }
                let Some(d) = self.always_matched(t) else {
                    why.push(if test {
                        format!("the `exists` or `in` with {name} can remove rows of {head}")
                    } else {
                        format!("the INNER / CROSS JOIN with {name} can remove or repeat rows of {head}")
                    });
                    if let Some(hint) = self.reference_hint(t) {
                        why.push(hint);
                    }
                    continue;
                };
                deps.extend(d);
            }
            if test {
                continue;
            }
            if let Some(d) = from_head.get(&Attr::Row(t)) {
                deps.extend(d.iter().copied());
            } else if self.fault != Fault::SumIgnoresFanout {
                why.push(format!(
                    "one row of {head} can match several rows of {name}, {effect} ({})",
                    self.grain_text(t)
                ));
            }
        }
        (deps, why)
    }

    /// 4.4: source columns whose total equals the total of an output column
    fn totals(&self, i: usize) -> (Totals, Vec<String>) {
        let q = self.q;
        let mut why = vec![];
        let mut deps = Deps::new();
        let column = match &q.items[i] {
            Expr::Col(0, c) if q.group_by.is_empty() && !q.is_aggregate() => Some(*c),
            Expr::Agg(AggFunc::Sum, false, Some(a)) => match **a {
                Expr::Col(0, c) => Some(c),
                _ => None,
            },
            _ => None,
        };
        let head = self.label(0);
        if column.is_none() {
            why.push(format!(
                "`{}` is neither a column of {head}, the first table in FROM, nor the `sum` of one",
                self.p.show(q, &q.items[i])
            ));
        }
        if q.where_.is_some() && self.fault != Fault::SumIgnoresFilter {
            why.push("WHERE can remove rows, which changes the total".into());
        }
        if q.having.is_some() && self.fault != Fault::SumIgnoresFilter {
            why.push("HAVING can remove groups, which changes the total".into());
        }
        if q.qualify.is_some() && self.fault != Fault::SumIgnoresFilter {
            why.push("QUALIFY can remove rows, which changes the total".into());
        }
        if q.distinct && self.fault != Fault::SumIgnoresDistinct {
            why.push("DISTINCT can merge equal rows, which changes the total".into());
        }
        let (d, more) = self.keeps_rows("so its amount is counted more than once");
        deps.extend(d);
        why.extend(more);
        let Some(c) = column.filter(|_| why.is_empty()) else {
            return (vec![], why);
        };
        let mut v = vec![((q.tables[0].rel, c), deps.clone())];
        v.extend(self.facts[0].cols[c].totals.iter().map(|(k, d)| (*k, d | &deps)));
        (v, vec![])
    }

    fn derived(&self) -> Facts {
        let cols = (0..self.q.items.len())
            .map(|i| {
                self.work.restart();
                let e = &self.q.items[i];
                ColFacts {
                    not_null: self.non_null(e),
                    domain: self.domain(e),
                    range: self.range(e),
                    totals: self.totals(i).0,
                    refs: self.refs(i),
                    covers: self.covers(i),
                }
            })
            .collect();
        Facts {
            rows: vec![],
            grains: vec![],
            cols,
            stable: self.stable(),
        }
    }

    fn claim(&self, kind: &ClaimKind) -> Outcome {
        self.work.restart();
        match self.check(kind) {
            Outcome::Unproven(mut why) if self.work.is_over() => {
                why.push("the query has so many conditions that the proof would take too long. Dividing it with WITH can help".into());
                Outcome::Unproven(why)
            }
            o => o,
        }
    }

    fn check(&self, kind: &ClaimKind) -> Outcome {
        let proven = |d: Option<Deps>, why: Vec<String>| d.map_or(Outcome::Unproven(why), Outcome::Proven);
        let row = |when, k| self.row_claim(when, k).map_or_else(Outcome::Unproven, Outcome::Proven);
        match kind {
            ClaimKind::Grain(g) => proven(self.grain(g), self.grain_reasons(g)),
            ClaimKind::NotNull(_)
            | ClaimKind::IsNull(_)
            | ClaimKind::Cmp(..)
            | ClaimKind::NullOr(..)
            | ClaimKind::OneOf { .. }
            | ClaimKind::Row(_) => row(None, kind),
            ClaimKind::Implies(a, k) => row(Some(a), k),
            ClaimKind::All(_, cond) => self.uses_all(cond.as_ref()),
            ClaimKind::SumEq(i, t, j) => {
                let (v, mut why) = self.totals(*i);
                let d = v
                    .into_iter()
                    .filter(|(k, _)| *k == (*t, *j))
                    .map(|(_, d)| d)
                    .min_by_key(|d| d.len());
                if why.is_empty() {
                    why.push(format!(
                        "cannot confirm that the total of `{}.{}` reaches this query unchanged",
                        self.p.rels[*t].name, self.p.rels[*t].cols[*j].name
                    ));
                }
                proven(d, why)
            }
            ClaimKind::References(i, t, j) => {
                let why = self.reference_reason(&self.q.items[*i], (*t, *j));
                proven(self.refers(&self.q.items[*i], (*t, *j)), vec![why])
            }
            ClaimKind::Covers(i, t, j) => proven(self.covers_all(*i, (*t, *j)), self.covers_reasons(*i)),
        }
    }
}

// ---------------------------------------------------------------- The whole program

/// The result of the proof: `outcomes[table][contract]`
#[derive(Debug, Clone)]
pub struct Proof {
    pub outcomes: Vec<Vec<Outcome>>,
    /// The `tested` contracts that could be proven instead: table, contract, and the other result. No proof uses this
    pub provable: Vec<(RelId, usize, Outcome)>,
    /// Tables with a forgotten grain, and the grains that can be proven
    pub missing_grain: Vec<(RelId, Vec<Vec<usize>>)>,
    /// Gaps in `case` (warnings)
    pub gaps: Vec<Gap>,
    /// `cast`s that could fail
    pub casts: Vec<BadCast>,
    /// Orders that can have ties, which changes the result (warnings)
    pub ties: Vec<Tie>,
    /// `not in` where a NULL could remove all rows
    pub not_in: Vec<BadNotIn>,
    facts: Vec<Facts>,
}

pub fn prove(p: &Program) -> Proof {
    prove_with(p, None, Fault::None)
}

/// Proves for a dialect that rounds the product of two decimals to `product_scale` decimal places
pub fn prove_for(p: &Program, product_scale: Option<u32>) -> Proof {
    prove_with(p, product_scale, Fault::None)
}

#[doc(hidden)]
pub fn prove_with(p: &Program, product_scale: Option<u32>, fault: Fault) -> Proof {
    prove_some(p, product_scale, fault, None)
}

/// Proves all tables, or only those in `again`
fn prove_some(p: &Program, product_scale: Option<u32>, fault: Fault, again: Option<&Again>) -> Proof {
    let mut proof = Proof {
        outcomes: vec![],
        provable: vec![],
        missing_grain: vec![],
        gaps: vec![],
        casts: vec![],
        ties: vec![],
        not_in: vec![],
        facts: vec![],
    };
    // For each table, the query with LEFT JOINs that always find a match as INNER JOINs
    let mut inner: Vec<Option<(Query, Deps)>> = vec![];
    // Whether the rows of each table depend on the day on which it is read
    let mut dated: Vec<bool> = vec![];
    for (id, rel) in p.rels.iter().enumerate() {
        let cx = Context {
            p,
            facts: &proof.facts,
            product_scale,
            fault,
        };
        let skipped = again.filter(|a| !a.rels.contains(&id));
        // The parts of a union are proven together with it
        if skipped.is_some_and(|_| !rel.is_part()) {
            inner.push(None);
        } else {
            inner.push(rel.query().and_then(|q| references::rewrite(cx, q)));
        }
        let own = rel.query().is_some_and(|q| q.exprs().any(Expr::has_today));
        dated.push(own || p.deps(id).iter().any(|t| *t < id && dated[*t]));
        if let Some(a) = skipped {
            proof.outcomes.push(a.proof.outcomes[id].clone());
            proof.facts.push(a.proof.facts[id].clone());
            continue;
        }
        let RelProof {
            mut facts,
            outcomes,
            provable,
            numbered,
            ties,
        } = prove_rel(cx, id, &inner);
        for (n, (c, o)) in rel.claims.iter().zip(&outcomes).enumerate() {
            // Unproven contracts are not used in later proofs
            let deps = match o {
                Outcome::Proven(d) => d.clone(),
                Outcome::Tested => Deps::from([(id, n)]),
                Outcome::Unproven(_) if fault == Fault::UsesUnproven => Deps::new(),
                Outcome::Unproven(_) => continue,
            };
            assume(rel, cx.facts, &mut facts, &c.kind, deps);
        }
        if rel.is_materialized() {
            // The other table is calculated again later, but this one is not
            for c in &mut facts.cols {
                c.totals.retain(|((t, _), _)| !dated[*t]);
                c.refs.retain(|((t, _), _)| !dated[*t]);
                c.covers.retain(|((t, _), _)| !dated[*t]);
            }
        }
        // Put the declared grain first, and also allow grains known from row numbers
        facts.grains.extend(numbered);
        proof.ties.extend(ties);
        proof.provable.extend(provable.into_iter().map(|(n, o)| (id, n, o)));
        if let Some(q) = rel.query() {
            proof.gaps.extend(values::find_gaps(cx, id, q));
            proof.not_in.extend(nulls::find_not_in(cx, id, q));
            // The arguments of a function are known only where it is called, and its calls are already expanded there
            if !p.is_function {
                let inner = inner[id].as_ref().filter(|(_, d)| d.is_empty()).map(|(q, _)| q);
                proof.casts.extend(casts::find(cx, id, q, inner));
            }
        }
        proof.outcomes.push(outcomes);
        proof.facts.push(facts);
        if !rel.is_source() && !rel.is_part() && rel.grain_claim().is_none() {
            let c = grain_candidates(p, &proof, id);
            proof.missing_grain.push((id, c));
        }
    }
    proof
}

/// What the proof of one table finds
struct RelProof {
    /// Without the contracts
    facts: Facts,
    outcomes: Vec<Outcome>,
    /// See `Proof::provable`
    provable: Vec<(usize, Outcome)>,
    /// Grains known from row numbers
    numbered: Vec<(Vec<usize>, Deps)>,
    ties: Vec<Tie>,
}

fn prove_rel(cx: Context, id: RelId, inner: &[Option<(Query, Deps)>]) -> RelProof {
    let rel = &cx.p.rels[id];
    // The proof of a contract never uses the other contracts of the same table, or itself
    let claims = |claim: &dyn Fn(&ClaimKind) -> Outcome| -> (Vec<Outcome>, Vec<(usize, Outcome)>) {
        let mut provable = vec![];
        let one = |(n, c): (usize, &Claim)| {
            let o = repeatable(cx, &c.kind, claim(&c.kind));
            if c.tested.is_none() {
                return o;
            }
            if matches!(o, Outcome::Proven(_)) {
                provable.push((n, o));
            }
            Outcome::Tested
        };
        (rel.claims.iter().enumerate().map(one).collect(), provable)
    };
    let simple = |facts, (outcomes, provable)| RelProof {
        facts,
        outcomes,
        provable,
        numbered: vec![],
        ties: vec![],
    };
    if rel.is_source() {
        return simple(source_facts(rel, cx.fault), (vec![], vec![]));
    }
    if let Some(parts) = Parts::new(cx, id, inner) {
        let other = rel.full_join().map(|q| split(q, 1, &cx.p.query_col_ty(q)));
        let turned = other.as_ref().map(|s| Parts::turned(cx, id, s));
        let claim = |k: &ClaimKind| {
            let first = parts.claim(k);
            let second = match (&first, &turned) {
                (Outcome::Unproven(_), Some(t)) => t.claim(k),
                _ => return first,
            };
            let about_second = turned.as_ref().is_some_and(|t| t.is_about_head(k)) && !parts.is_about_head(k);
            match second {
                Outcome::Unproven(_) if !about_second => first,
                second => second,
            }
        };
        let mut facts = parts.derived();
        parts.add_head_facts(&mut facts);
        turned.iter().for_each(|t| t.add_head_facts(&mut facts));
        return simple(facts, claims(&claim));
    }
    let written = Prover::new(cx, rel.query().expect("one SELECT"));
    let inner = inner[id].as_ref().map(|(q, d)| (Prover::new(cx, q), d));
    // If the rewritten query relies on nothing, its facts replace those of the query as written
    let prover = inner.as_ref().filter(|(_, d)| d.is_empty()).map_or(&written, |(x, _)| x);
    let (outcomes, provable) = claims(&|k| either(&written, inner.as_ref(), k));
    RelProof {
        facts: prover.derived(),
        outcomes,
        provable,
        numbered: prover.window_grains(),
        ties: prover.ties(id),
    }
}

/// Proves a contract with the rewritten query, or else with the query as written
fn either(written: &Prover, inner: Option<&(Prover, &Deps)>, kind: &ClaimKind) -> Outcome {
    let first = written.claim(kind);
    if let (Outcome::Unproven(_), Some((p, deps))) = (&first, inner)
        && let Outcome::Proven(d) = p.claim(kind)
    {
        return Outcome::Proven(&d | deps);
    }
    first
}

/// A contract on totals and `references` calculate the other table again to compare. This does not work for a table whose result changes on each run
fn repeatable(cx: Context, kind: &ClaimKind, o: Outcome) -> Outcome {
    match (kind.other(), o) {
        (Some(t), Outcome::Proven(d)) => match &cx.facts[t].stable {
            Some(s) => Outcome::Proven(&d | s),
            None => Outcome::Unproven(vec![format!(
                "the result of `{}` can change on each run when its order has ties, so the two cannot be compared",
                cx.p.rels[t].name
            )]),
        },
        (_, o) => o,
    }
}
