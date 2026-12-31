//! The prover.
//!
//! Soundness matters most: a contract reported as proven must hold on any data that satisfies the assumptions.
//! When in doubt, report it as unproven. Only source declarations, proven contracts and `tested` contracts may be assumed.

mod casts;
mod explain;
mod references;
mod rows;
mod union;
mod values;
mod window;

use crate::eval::{compare_constants, convert_constant};
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Round, Span};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub use casts::BadCast;
pub use explain::{Explanation, Fanout, Fix, Unit, explain};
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

/// Errors that the fault tests put into the prover. Normally `None`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Treats an equation in the ON of a LEFT JOIN as a dependency in both directions, as for an INNER JOIN
    LeftOnAsInner,
    /// Uses NOT NULL of the right side of a LEFT JOIN as it is
    LeftKeepsNotNull,
    /// Uses the grain of the right side of a LEFT JOIN without considering real rows where it is NULL
    LeftGrainIgnoresNull,
    /// Accepts ON equations that cover only part of the grain of the right side
    LeftPartialGrain,
    /// Assumes that the left columns in the ON equations alone determine the right row
    LeftOnlyEquatedColumns,
    /// Also counts equations between columns of the right side, such as `b.id = b.k`
    LeftRightToRight,
    /// Uses equations inside `or`
    EqualityInsideOr,
    /// Accepts it if any one of the GROUP BY keys is determined
    AnyGroupKey,
    /// Accepts it if any one of the outputs of DISTINCT is determined
    AnyDistinctColumn,
    /// Keeps the lower bound for a sum even if it is negative
    SumKeepsNegativeBound,
    /// Treats aggregates without GROUP BY as NOT NULL
    GlobalAggregateNotNull,
    /// Assumes that count is always at least 1
    CountAtLeastOne,
    /// Treats a case without else as NOT NULL
    CaseIgnoresMissingElse,
    /// Ignores WHERE / HAVING when comparing totals
    SumIgnoresFilter,
    /// Ignores INNER JOIN when comparing totals
    SumIgnoresInnerJoin,
    /// Ignores rows multiplied by a LEFT JOIN when comparing totals
    SumIgnoresFanout,
    /// Ignores DISTINCT when comparing totals
    SumIgnoresDistinct,
    /// Ignores that the product of two decimals may be rounded
    IgnoresRounding,
    /// Treats earlier conditions that are not true as false (forgets NULL)
    NotTrueMeansFalse,
    /// Applies upstream contracts on single rows to the right side of a LEFT JOIN
    LeftKeepsRowContracts,
    /// Checks only the first branch of case and coalesce
    FirstBranchOnly,
    /// Assumes that a branch inside a GROUP BY key is the same for the whole group
    SplitsGroupKeys,
    /// Treats the right side of a LEFT JOIN as always NULL
    LeftIsNull,
    /// Treats a part of `or` in a `check` as true when the other part is false, although it can be NULL
    CheckOrIgnoresNull,
    /// Assumes that a row with NULL in a column with `references` has a match
    ReferenceIgnoresNull,
    /// Assumes that a row has a match although the ON of the join has other conditions
    ReferenceIgnoresConditions,
    /// Assumes that a filtered table still has all values
    ReferenceIgnoresFilter,
    /// Accepts NULL in comparison contracts
    ComparisonIgnoresNull,
    /// Assumes that a `case` that covers all possible values also covers rows with NULL
    CoverageIgnoresNull,
    /// Assumes that the number alone determines the row, ignoring the PARTITION BY keys
    RowNumberIgnoresPartition,
    /// Assumes that the referenced columns alone determine the number (forgets ties)
    RowNumberIgnoresTies,
    /// Assumes that the SELECTs in a union never have rows with the same key
    UnionIgnoresOverlap,
    /// Forgets that both keys can be NULL when comparing the SELECTs in a union
    UnionOverlapIgnoresNull,
    /// Checks only the first SELECT in a union
    UnionFirstOnly,
    /// Assumes that a text can always be converted
    CastIgnoresFailures,
    /// Assumes that different texts give different numbers (forgets '7' and '007')
    CastKeepsTexts,
    /// Assumes that different texts give different dates, although every text that cannot be converted gives NULL
    CastForgetsFailures,
    /// Assumes that WHERE has already removed rows when it calculates a `cast` in WHERE
    CastAssumesFilter,
    /// Uses unproven contracts as assumptions in later proofs
    UsesUnproven,
}

/// What is known about the values of a column. Each part holds only if the `tested` contracts next to it hold
pub struct Known<'a> {
    pub not_null: Option<&'a Deps>,
    /// All possible values except NULL
    pub values: Option<&'a (Vec<Expr>, Deps)>,
    /// The bounds of the values except NULL. True means that the bound itself is excluded
    pub lo: Option<(Dec, bool)>,
    pub hi: Option<(Dec, bool)>,
    pub range_deps: &'a Deps,
    /// Columns that have all values except NULL
    pub references: &'a [((RelId, usize), Deps)],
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

impl Fault {
    pub const ALL: &[Fault] = &[
        Fault::LeftOnAsInner,
        Fault::LeftKeepsNotNull,
        Fault::LeftGrainIgnoresNull,
        Fault::LeftPartialGrain,
        Fault::LeftOnlyEquatedColumns,
        Fault::LeftRightToRight,
        Fault::EqualityInsideOr,
        Fault::AnyGroupKey,
        Fault::AnyDistinctColumn,
        Fault::SumKeepsNegativeBound,
        Fault::GlobalAggregateNotNull,
        Fault::CountAtLeastOne,
        Fault::CaseIgnoresMissingElse,
        Fault::SumIgnoresFilter,
        Fault::SumIgnoresInnerJoin,
        Fault::SumIgnoresFanout,
        Fault::SumIgnoresDistinct,
        Fault::IgnoresRounding,
        Fault::NotTrueMeansFalse,
        Fault::LeftKeepsRowContracts,
        Fault::FirstBranchOnly,
        Fault::SplitsGroupKeys,
        Fault::LeftIsNull,
        Fault::CheckOrIgnoresNull,
        Fault::ReferenceIgnoresNull,
        Fault::ReferenceIgnoresConditions,
        Fault::ReferenceIgnoresFilter,
        Fault::ComparisonIgnoresNull,
        Fault::CoverageIgnoresNull,
        Fault::RowNumberIgnoresPartition,
        Fault::RowNumberIgnoresTies,
        Fault::UnionIgnoresOverlap,
        Fault::UnionOverlapIgnoresNull,
        Fault::UnionFirstOnly,
        Fault::CastIgnoresFailures,
        Fault::CastKeepsTexts,
        Fault::CastForgetsFailures,
        Fault::CastAssumesFilter,
        Fault::UsesUnproven,
    ];
}

// ---------------------------------------------------------------- Ranges of values

/// The range of a value when it is not NULL. The bool of a bound means "the bound itself is excluded".
#[derive(Debug, Clone, PartialEq)]
struct Range {
    lo: Option<(Dec, bool)>,
    hi: Option<(Dec, bool)>,
    /// Always NULL (there is no value)
    empty: bool,
    deps: Deps,
}

impl Range {
    fn any() -> Range {
        Range {
            lo: None,
            hi: None,
            empty: false,
            deps: Deps::new(),
        }
    }
    fn empty() -> Range {
        Range {
            empty: true,
            ..Range::any()
        }
    }
    fn point(v: Dec) -> Range {
        Range {
            lo: Some((v, false)),
            hi: Some((v, false)),
            ..Range::any()
        }
    }
    fn from_cmp(op: BinOp, v: Dec, int: bool) -> Range {
        // For integers, x > 5 is x >= 6
        let int = int && v.is_int();
        let above = if int {
            v.add(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        let below = if int {
            v.sub(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        match op {
            BinOp::Eq => Range::point(v),
            BinOp::Ge => Range {
                lo: Some((v, false)),
                ..Range::any()
            },
            BinOp::Le => Range {
                hi: Some((v, false)),
                ..Range::any()
            },
            BinOp::Gt => Range { lo: above, ..Range::any() },
            BinOp::Lt => Range { hi: below, ..Range::any() },
            _ => Range::any(),
        }
    }
    fn tighter_lo(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b > a, // For the same value, excluding it is narrower
        }
    }
    fn tighter_hi(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b.0 < a.0 || (b.0 == a.0 && b.1 && !a.1),
        }
    }
    /// In both ranges. Relies on the assumptions of the other range only if it becomes narrower
    fn meet(&mut self, o: &Range) {
        let mut used = false;
        if Range::tighter_lo(self.lo, o.lo) {
            self.lo = o.lo;
            used = true;
        }
        if Range::tighter_hi(self.hi, o.hi) {
            self.hi = o.hi;
            used = true;
        }
        if used {
            self.deps.extend(o.deps.iter().copied());
        }
    }
    /// In at least one of the ranges
    fn hull(self, o: Range) -> Range {
        let deps = &self.deps | &o.deps;
        if self.empty {
            return Range { deps, ..o };
        }
        if o.empty {
            return Range { deps, ..self };
        }
        let lo = if self.lo.is_none() || o.lo.is_none() || Range::tighter_lo(self.lo, o.lo) {
            self.lo.and(o.lo).and(self.lo)
        } else {
            o.lo
        };
        let hi = if self.hi.is_none() || o.hi.is_none() || Range::tighter_hi(self.hi, o.hi) {
            self.hi.and(o.hi).and(self.hi)
        } else {
            o.hi
        };
        Range {
            lo,
            hi,
            empty: false,
            deps,
        }
    }
    fn neg(self) -> Range {
        let f = |b: Option<(Dec, bool)>| b.and_then(|(v, s)| Some((v.neg()?, s)));
        Range {
            lo: f(self.hi),
            hi: f(self.lo),
            ..self
        }
    }
    fn add(self, o: Range) -> Range {
        let f = |a: Option<(Dec, bool)>, b: Option<(Dec, bool)>| Some((a?.0.add(b?.0)?, a?.1 || b?.1));
        Range {
            lo: f(self.lo, o.lo),
            hi: f(self.hi, o.hi),
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
        }
    }
    fn mul(self, o: Range) -> Range {
        // The minimum and maximum of the products of the bounds. Infinity is represented by its sign (0 × infinity is 0)
        #[derive(PartialEq, PartialOrd, Clone, Copy)]
        enum X {
            NegInf,
            Fin(Dec),
            PosInf,
        }
        let sign = |x: X| match x {
            X::NegInf => -1,
            X::PosInf => 1,
            X::Fin(d) => (d > Dec::ZERO) as i32 - (d < Dec::ZERO) as i32,
        };
        let times = |a: X, b: X| match (a, b) {
            (X::Fin(a), X::Fin(b)) => a.mul(b).map(X::Fin),
            _ => Some(match sign(a) * sign(b) {
                0 => X::Fin(Dec::ZERO),
                1 => X::PosInf,
                _ => X::NegInf,
            }),
        };
        let ends = |r: &Range| (r.lo.map_or(X::NegInf, |b| X::Fin(b.0)), r.hi.map_or(X::PosInf, |b| X::Fin(b.0)));
        let ((a, b), (c, d)) = (ends(&self), ends(&o));
        let mut out = Range {
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
            ..Range::any()
        };
        let products: Option<Vec<X>> = [times(a, c), times(a, d), times(b, c), times(b, d)].into_iter().collect();
        if let Some(p) = products {
            let min = p.iter().copied().fold(X::PosInf, |m, x| if x < m { x } else { m });
            let max = p.iter().copied().fold(X::NegInf, |m, x| if x > m { x } else { m });
            if let X::Fin(v) = min {
                out.lo = Some((v, false));
            }
            if let X::Fin(v) = max {
                out.hi = Some((v, false));
            }
        }
        out
    }
    /// The range after rounding to `scale` decimal places. No rounding mode changes the order of values,
    /// and values with that many places stay the same. So it is enough to move the bounds outward to such values
    fn rounded(mut self, scale: u32) -> Range {
        let widen = |b: (Dec, bool), mode| {
            let v = b.0.round(scale, mode);
            // Even if a bound is excluded, rounding can reach it
            (v, false)
        };
        self.lo = self.lo.map(|b| widen(b, Round::Floor));
        self.hi = self.hi.map(|b| widen(b, Round::Ceil));
        self
    }
    /// Lists all integers in the range. None if there are more than `max` or no limit
    fn integers(&self, max: usize) -> Option<Vec<Expr>> {
        let ((lo, a), (hi, b)) = (self.lo?, self.hi?);
        let mut out = vec![];
        let mut x = lo.round(0, Round::Ceil);
        while x < hi || (x == hi && !b) {
            if !(a && x == lo) {
                out.push(Expr::Num { value: x, decimal: false });
            }
            x = x.add(Dec::ONE)?;
            if out.len() > max {
                return None;
            }
        }
        Some(out)
    }
    fn implies(&self, op: BinOp, v: Dec) -> bool {
        let ge = self.lo.is_some_and(|(x, _)| x >= v);
        let gt = self.lo.is_some_and(|(x, s)| x > v || (x == v && s));
        let le = self.hi.is_some_and(|(x, _)| x <= v);
        let lt = self.hi.is_some_and(|(x, s)| x < v || (x == v && s));
        self.empty
            || match op {
                BinOp::Ge => ge,
                BinOp::Gt => gt,
                BinOp::Le => le,
                BinOp::Lt => lt,
                BinOp::Eq => ge && le,
                _ => false,
            }
    }
}

// ---------------------------------------------------------------- Facts that may be used about a table

/// Properties of a table that later proofs may assume
#[derive(Debug, Clone, Default)]
struct Facts {
    /// Conditions that hold for every row: (left side of `implies`, condition that is true, assumptions). A column is `Col(0, column index)`
    rows: Vec<(Option<Expr>, Expr, Deps)>,
    grains: Vec<(Vec<usize>, Deps)>,
    cols: Vec<ColFacts>,
    /// Whether running it again on the same data gives the same result (except for floating-point rounding errors)
    stable: Option<Deps>,
}

#[derive(Debug, Clone)]
struct ColFacts {
    not_null: Option<Deps>,
    /// The possible values when it is not NULL
    domain: Option<Domain>,
    range: Range,
    /// Source columns whose total equals the total of this column
    totals: Vec<((RelId, usize), Deps)>,
    /// Columns that have all values of this column except NULL
    refs: Vec<((RelId, usize), Deps)>,
    /// Columns whose values except NULL are all in this column
    covers: Vec<((RelId, usize), Deps)>,
}

/// Picks the one that relies on fewer assumptions
fn better(a: Option<Deps>, b: Option<Deps>) -> Option<Deps> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.len() < a.len() { b } else { a }),
        (a, b) => a.or(b),
    }
}

// ---------------------------------------------------------------- Functional dependencies

/// An attribute in a dependency
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Attr {
    Col(usize, usize),
    /// The row of a table itself
    Row(usize),
    /// A GROUP BY key
    Key(usize),
    /// A PARTITION BY key of a `row_number()` in an output column
    Part(usize, usize),
    /// An output column
    Out(usize),
}

struct Fd {
    from: Vec<Attr>,
    to: Attr,
    deps: Deps,
}

type Closure = HashMap<Attr, Deps>;
/// Source columns with an equal total, and what that relies on
type Totals = Vec<((RelId, usize), Deps)>;

fn closure(start: impl IntoIterator<Item = Attr>, fds: &[Fd]) -> Closure {
    let mut c: Closure = start.into_iter().map(|a| (a, Deps::new())).collect();
    // Use up the unconditional rules first, so that `tested` contracts are used only when needed
    for conditional in [false, true] {
        let mut changed = true;
        while changed {
            changed = false;
            for fd in fds.iter().filter(|f| conditional || f.deps.is_empty()) {
                if !c.contains_key(&fd.to) && fd.from.iter().all(|a| c.contains_key(a)) {
                    let deps = fd.from.iter().fold(fd.deps.clone(), |d, a| &d | &c[a]);
                    c.insert(fd.to.clone(), deps);
                    changed = true;
                }
            }
        }
    }
    c
}

/// Subexpressions that cannot be NULL when the condition is true
fn non_null_if_true(e: &Expr) -> HashSet<Expr> {
    match e {
        Expr::Bin(BinOp::And, a, b) => &non_null_if_true(a) | &non_null_if_true(b),
        Expr::Bin(BinOp::Or, a, b) => &non_null_if_true(a) & &non_null_if_true(b),
        Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
        Expr::IsNull(x, true) => strict(x),
        Expr::In(x, ..) => strict(x),
        Expr::Between(x, a, b, false) => &(&strict(x) | &strict(a)) | &strict(b),
        Expr::Between(x, _, _, true) => strict(x),
        Expr::Not(x) => match &**x {
            Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
            Expr::In(x, ..) | Expr::Between(x, ..) => strict(x),
            Expr::IsNull(x, false) => strict(x),
            x @ Expr::Col(..) => strict(x),
            _ => HashSet::new(),
        },
        Expr::Col(..) => strict(e),
        _ => HashSet::new(),
    }
}

/// Subexpressions that are not NULL if `e` is not NULL (including `e` itself)
fn strict(e: &Expr) -> HashSet<Expr> {
    let mut s = match e {
        Expr::Neg(x) | Expr::Cast { x, .. } => strict(x),
        Expr::Bin(op, a, b) if op.is_arith() => &strict(a) | &strict(b),
        _ => HashSet::new(),
    };
    s.insert(e.clone());
    s
}

// ---------------------------------------------------------------- Proofs about a query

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
    /// Whether this is part of a proof that a text can be converted
    converting: bool,
}

impl<'a> Prover<'a> {
    fn new(p: &'a Program, q: &'a Query, all: &'a [Facts], product_scale: Option<u32>, fault: Fault) -> Self {
        let mut s = Prover::unfiltered(p, q, all);
        s.product_scale = product_scale;
        s.fault = fault;
        for e in s.row_conditions().into_iter().chain(&q.having) {
            s.assume(e, &Deps::new());
        }
        s.apply_upstream();
        s.apply_upstream();
        s.collect_fds();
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
            converting: false,
        }
    }

    fn ty(&self, e: &Expr) -> Option<Type> {
        e.ty(&self.p.query_col_ty(self.q))
    }

    fn is_left(&self, t: usize) -> bool {
        self.q.tables[t].join == Some(JoinKind::Left)
    }

    /// Conditions that are true for all remaining rows (not the ON of a LEFT JOIN)
    fn row_conditions(&self) -> Vec<&'a Expr> {
        let q = self.q;
        q.tables
            .iter()
            .filter(|t| t.join != Some(JoinKind::Left))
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

    fn collect_fds(&mut self) {
        let mut fds = vec![];
        let mut fd = |from: Vec<Attr>, to: Attr, deps: Deps| fds.push(Fd { from, to, deps });
        let col = |e: &Expr| if let Expr::Col(t, c) = e { Some(Attr::Col(*t, *c)) } else { None };

        // Equations that hold for all remaining rows
        let mut equalities: Vec<&Expr> = self.row_conditions();
        if self.fault == Fault::LeftOnAsInner {
            equalities.extend(self.q.tables.iter().filter_map(|t| t.on.as_ref()).flat_map(Expr::conjuncts));
        }
        if self.fault == Fault::EqualityInsideOr {
            let ors: Vec<&Expr> = equalities
                .iter()
                .filter(|e| matches!(e, Expr::Bin(BinOp::Or, ..)))
                .flat_map(|e| e.children())
                .collect();
            equalities.extend(ors);
        }
        for e in equalities {
            let Expr::Bin(BinOp::Eq, a, b) = e else { continue };
            if !self.exact(a, b) {
                continue;
            }
            match (col(a), col(b)) {
                (Some(x), Some(y)) => {
                    fd(vec![x.clone()], y.clone(), Deps::new());
                    fd(vec![y], x, Deps::new());
                }
                (Some(x), None) if b.is_const() => fd(vec![], x, Deps::new()),
                (None, Some(y)) if a.is_const() => fd(vec![], y, Deps::new()),
                _ => {}
            }
        }

        for (t, table) in self.q.tables.iter().enumerate() {
            for c in 0..self.facts[t].cols.len() {
                fd(vec![Attr::Row(t)], Attr::Col(t, c), Deps::new());
            }
            let on = if self.is_left(t) { table.on.as_ref() } else { None };
            for (grain, deps) in &self.facts[t].grains {
                let key: Vec<Attr> = grain.iter().map(|c| Attr::Col(t, *c)).collect();
                let Some(on) = on else {
                    fd(key, Attr::Row(t), deps.clone());
                    continue;
                };
                // LEFT JOIN: a row without a match is all NULL. Use the grain only if this differs from real rows where it is NULL
                let equated = |c: usize| {
                    on.conjuncts().iter().any(|e| match e {
                        Expr::Bin(BinOp::Eq, a, b) => **a == Expr::Col(t, c) || **b == Expr::Col(t, c),
                        _ => false,
                    })
                };
                let not_null = grain.iter().find_map(|c| self.facts[t].cols[*c].not_null.clone());
                if grain.iter().any(|c| equated(*c)) || self.fault == Fault::LeftGrainIgnoresNull {
                    fd(key, Attr::Row(t), deps.clone());
                } else if let Some(d) = not_null {
                    fd(key, Attr::Row(t), deps | &d);
                }
                // If equations bind the whole grain to left columns or constants, the left side determines the matching row
                let pinned = |c: usize| {
                    on.conjuncts().iter().any(|e| {
                        let Expr::Bin(BinOp::Eq, a, b) = e else { return false };
                        let other = if **a == Expr::Col(t, c) {
                            b
                        } else if **b == Expr::Col(t, c) {
                            a
                        } else {
                            return false;
                        };
                        let outer = match &**other {
                            Expr::Col(u, _) => *u != t || self.fault == Fault::LeftRightToRight,
                            x => x.is_const(),
                        };
                        outer && self.exact(a, b)
                    })
                };
                let covered =
                    grain.iter().all(|c| pinned(*c)) || (self.fault == Fault::LeftPartialGrain && grain.iter().any(|c| pinned(*c)));
                if covered {
                    let mut from: Vec<Attr> = if self.fault == Fault::LeftOnlyEquatedColumns {
                        on.conjuncts()
                            .iter()
                            .filter(|e| matches!(e, Expr::Bin(BinOp::Eq, ..)))
                            .flat_map(|e| e.columns())
                            .map(|(u, c)| Attr::Col(u, c))
                            .collect()
                    } else {
                        on.columns().into_iter().map(|(u, c)| Attr::Col(u, c)).collect()
                    };
                    from.retain(|a| !matches!(a, Attr::Col(u, _) if *u == t));
                    fd(from, Attr::Row(t), deps.clone());
                }
            }
        }

        // If all referenced columns are determined, so is the calculated value
        let mut computed = |e: &Expr, to: Attr| {
            let cols = e.columns();
            let float = |(t, c): &(usize, usize)| self.p.rels[self.q.tables[*t].rel].cols[*c].ty == Type::Float;
            // Floating-point values that count as equal do not always give the same result (0 and -0)
            let counted = matches!(e, Expr::RowNumber { .. }) && self.fault != Fault::RowNumberIgnoresTies;
            if !e.has_agg() && !counted && (matches!(e, Expr::Col(..)) || !cols.iter().any(float)) {
                fd(cols.into_iter().map(|(t, c)| Attr::Col(t, c)).collect(), to, Deps::new());
            }
        };
        for (i, k) in self.q.group_by.iter().enumerate() {
            computed(k, Attr::Key(i));
        }
        for (i, e) in self.q.items.iter().enumerate() {
            computed(e, Attr::Out(i));
            if let Expr::RowNumber { partition, .. } = e {
                partition.iter().enumerate().for_each(|(k, x)| computed(x, Attr::Part(i, k)));
            }
        }
        self.window_fds(&mut fds);
        for (i, e) in self.q.items.iter().enumerate() {
            if let Some(((t, c), deps)) = self.original(e) {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Col(t, c),
                    deps,
                });
            }
            if let Some(k) = self.q.group_by.iter().position(|k| k == e) {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Key(k),
                    deps: Deps::new(),
                });
                fds.push(Fd {
                    from: vec![Attr::Key(k)],
                    to: Attr::Out(i),
                    deps: Deps::new(),
                });
            }
        }
        self.fds = Rc::new(fds);
    }

    fn all(c: &Closure, want: impl IntoIterator<Item = Attr>) -> Option<Deps> {
        want.into_iter().try_fold(Deps::new(), |d, a| Some(&d | c.get(&a)?))
    }

    /// 4.1: whether a set of output columns determines the output row
    fn grain(&self, cols: &[usize]) -> Option<Deps> {
        let q = self.q;
        if q.is_aggregate() && q.group_by.is_empty() {
            return Some(Deps::new()); // At most one row
        }
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if self.fault == Fault::AnyGroupKey && (0..q.group_by.len()).any(|k| c.contains_key(&Attr::Key(k))) {
            return Some(Deps::new());
        }
        if self.fault == Fault::AnyDistinctColumn && q.distinct {
            return Some(Deps::new());
        }
        let rows = if q.group_by.is_empty() {
            Prover::all(&c, (0..q.tables.len()).map(Attr::Row))
        } else {
            Prover::all(&c, (0..q.group_by.len()).map(Attr::Key))
        };
        let distinct = if q.distinct {
            Prover::all(&c, (0..q.items.len()).map(Attr::Out))
        } else {
            None
        };
        better(rows, distinct)
    }

    /// Whether a set of output columns determines all other output columns
    fn decides_outputs(&self, cols: &[usize]) -> Option<Deps> {
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        Prover::all(&c, (0..self.q.items.len()).map(Attr::Out))
    }

    fn grain_reasons(&self, cols: &[usize]) -> Vec<String> {
        let q = self.q;
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if !q.group_by.is_empty() {
            let missing: Vec<_> = (0..q.group_by.len())
                .filter(|k| !c.contains_key(&Attr::Key(*k)))
                .map(|k| self.p.show(q, &q.group_by[k]))
                .collect();
            return vec![format!(
                "the declared grain does not determine the GROUP BY keys: {}",
                missing.join(", ")
            )];
        }
        let mut out: Vec<String> = (0..q.tables.len())
            .filter(|t| !c.contains_key(&Attr::Row(*t)))
            .map(|t| {
                format!(
                    "the declared grain does not determine a single row of {} ({})",
                    self.label(t),
                    self.grain_text(t)
                )
            })
            .collect();
        for i in cols {
            if let Expr::Cast {
                from: Type::Text,
                to: Type::Int | Type::Decimal,
                ..
            } = &q.items[*i]
            {
                out.push(format!(
                    "`{}` can turn different texts, such as '7' and '007', into the same number",
                    self.p.show(q, &q.items[*i])
                ));
            }
        }
        if q.distinct {
            out.push("there is a DISTINCT, but the grain does not determine the other output columns".into());
        }
        out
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

    fn grain_text(&self, t: usize) -> String {
        let rel = &self.p.rels[self.q.tables[t].rel];
        match self.facts[t].grains.first() {
            Some((g, _)) => format!(
                "the grain of `{}` is {}",
                rel.name,
                g.iter().map(|c| rel.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ")
            ),
            None => format!("the grain of `{}` is unknown or unproven", rel.name),
        }
    }

    /// 4.2: whether it cannot be NULL
    fn non_null(&self, e: &Expr) -> Option<Deps> {
        match self.not_null.get(e) {
            Some(d) if d.is_empty() => Some(d.clone()),
            // A `tested` contract may say it, but a reason that needs no test is better
            d => better(self.never_null(e), d.cloned()),
        }
    }

    /// The same, from how the value is calculated
    fn never_null(&self, e: &Expr) -> Option<Deps> {
        let all = |es: Vec<&Expr>| es.into_iter().try_fold(Deps::new(), |d, x| Some(&d | &self.non_null(x)?));
        match e {
            Expr::Col(t, _) if self.is_left(*t) && self.fault != Fault::LeftKeepsNotNull => None,
            Expr::Col(t, c) => self.facts[*t].cols[*c].not_null.clone(),
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_) | Expr::IsNull(..) => Some(Deps::new()),
            Expr::Null | Expr::Bin(BinOp::Div, ..) => None,
            Expr::Neg(_) | Expr::Not(_) | Expr::Bin(..) | Expr::In(..) | Expr::Between(..) => all(e.children()),
            Expr::Cast { x, from, to, .. } => {
                let d = self.non_null(x)?;
                if *from == Type::Text && self.fault != Fault::CastIgnoresFailures {
                    return Some(&d | &self.convertible(x, *to)?);
                }
                Some(d)
            }
            Expr::Coalesce(l) => l.iter().fold(None, |d, x| better(d, self.non_null(x))),
            Expr::Case(w, els) => {
                let (values, deps) = self.reachable(w, els);
                values.into_iter().try_fold(deps, |d, (v, p)| match v {
                    Some(v) => Some(&d | &p.non_null(v)?),
                    None if self.fault == Fault::CaseIgnoresMissingElse => Some(d),
                    None => None,
                })
            }
            Expr::Agg(AggFunc::Count, ..) | Expr::RowNumber { .. } => Some(Deps::new()),
            // Without GROUP BY, it is NULL when there are 0 rows
            Expr::Agg(..) if self.q.group_by.is_empty() && self.fault != Fault::GlobalAggregateNotNull => None,
            Expr::Agg(_, _, a) => self.non_null(a.as_ref()?),
        }
    }

    /// 4.3: the range of the value when it is not NULL
    fn range(&self, e: &Expr) -> Range {
        // No claims about ranges of floating-point values, because of rounding errors
        if !matches!(self.ty(e), Some(Type::Int | Type::Decimal)) {
            return Range {
                empty: *e == Expr::Null,
                ..Range::any()
            };
        }
        let mut r = match e {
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
            Expr::Cast { x, from: Type::Int, .. } => self.range(x),
            Expr::Coalesce(l) => l.iter().map(|x| self.range(x)).reduce(Range::hull).unwrap_or(Range::any()),
            Expr::Case(w, els) => {
                let (values, deps) = self.reachable(w, els);
                let mut r = values
                    .iter()
                    .filter_map(|(v, p)| Some(p.range((*v)?)))
                    .reduce(Range::hull)
                    .unwrap_or(Range::empty());
                r.deps.extend(deps);
                r
            }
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
            Expr::RowNumber { .. } => Range {
                lo: Some((Dec::ONE, false)),
                ..Range::any()
            },
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.range(a),
            Expr::Agg(AggFunc::Sum, _, Some(a)) => {
                let mut r = self.range(a);
                if self.fault != Fault::SumKeepsNegativeBound {
                    r.lo = r.lo.filter(|(v, _)| *v >= Dec::ZERO);
                }
                r.hi = r.hi.filter(|(v, _)| *v <= Dec::ZERO);
                r
            }
            _ => Range::any(),
        };
        for (x, known) in &self.ranges {
            if x == e {
                r.meet(known);
            }
        }
        r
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
        if q.distinct && self.fault != Fault::SumIgnoresDistinct {
            why.push("DISTINCT can merge equal rows, which changes the total".into());
        }
        let from_head = closure([Attr::Row(0)], &self.fds);
        for t in 1..q.tables.len() {
            let name = self.label(t);
            if !self.is_left(t) {
                if self.fault == Fault::SumIgnoresInnerJoin {
                    continue;
                }
                let Some(d) = self.always_matched(t) else {
                    why.push(format!("the INNER / CROSS JOIN with {name} can remove or repeat rows of {head}"));
                    if let Some(hint) = self.reference_hint(t) {
                        why.push(hint);
                    }
                    continue;
                };
                deps.extend(d);
            }
            if let Some(d) = from_head.get(&Attr::Row(t)) {
                deps.extend(d.iter().copied());
            } else if self.fault != Fault::SumIgnoresFanout {
                why.push(format!(
                    "one row of {head} can match several rows of {name}, so its amount is counted more than once ({})",
                    self.grain_text(t)
                ));
            }
        }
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
        let proven = |d: Option<Deps>, why: Vec<String>| d.map_or(Outcome::Unproven(why), Outcome::Proven);
        let row = |when, k| self.row_claim(when, k).map_or_else(Outcome::Unproven, Outcome::Proven);
        match kind {
            ClaimKind::Grain(g) => proven(self.grain(g), self.grain_reasons(g)),
            ClaimKind::NotNull(_) | ClaimKind::IsNull(_) | ClaimKind::Cmp(..) | ClaimKind::NullOr(..) | ClaimKind::OneOf { .. } => {
                row(None, kind)
            }
            ClaimKind::Implies(a, k) => row(Some(a), k),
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
            ClaimKind::Row(_) => Outcome::Unproven(vec!["sqpt cannot prove contracts of this form".into()]),
        }
    }

    fn null_hint(&self, e: &Expr) -> String {
        match e {
            Expr::Col(t, _) if self.is_left(*t) => format!(" (when the LEFT JOIN finds no row in {})", self.label(*t)),
            Expr::Agg(..) if self.q.group_by.is_empty() => " (when there are 0 rows, because there is no GROUP BY)".into(),
            Expr::Bin(BinOp::Div, ..) => " (sqpt does not treat a division as NOT NULL)".into(),
            Expr::Cast { x, from: Type::Text, .. } if self.non_null(x).is_some() => " (when the text cannot be converted)".into(),
            Expr::Case(_, None) => " (when no condition matches, because there is no else)".into(),
            _ => String::new(),
        }
    }
}

fn range_text(r: &Range) -> String {
    let mut v = vec![];
    if let Some((x, s)) = r.lo {
        v.push(format!("{} {x}", if s { ">" } else { ">=" }));
    }
    if let Some((x, s)) = r.hi {
        v.push(format!("{} {x}", if s { "<" } else { "<=" }));
    }
    if v.is_empty() {
        "unlimited".into()
    } else {
        format!("`{}`", v.join(" and "))
    }
}

// ---------------------------------------------------------------- The whole program

/// The result of the proof: `outcomes[table][contract]`
#[derive(Debug, Clone)]
pub struct Proof {
    pub outcomes: Vec<Vec<Outcome>>,
    /// Tables with a forgotten grain, and the grains that can be proven
    pub missing_grain: Vec<(RelId, Vec<Vec<usize>>)>,
    /// Gaps in `case` (warnings)
    pub gaps: Vec<Gap>,
    /// `cast`s that could fail
    pub casts: Vec<BadCast>,
    /// `row_number()` whose order can have ties (warnings)
    pub ties: Vec<Tie>,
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
    let mut proof = Proof {
        outcomes: vec![],
        missing_grain: vec![],
        gaps: vec![],
        casts: vec![],
        ties: vec![],
        facts: vec![],
    };
    // For each table, the query with LEFT JOINs that always find a match as INNER JOINs
    let mut inner: Vec<Option<(Query, Deps)>> = vec![];
    for (id, rel) in p.rels.iter().enumerate() {
        let mut numbered = vec![];
        let mut ties = vec![];
        inner.push(
            rel.query()
                .and_then(|q| references::rewrite(p, q, &proof.facts, product_scale, fault)),
        );
        let (mut facts, outcomes) = match &rel.kind {
            RelKind::Source {
                grain,
                not_null,
                checks,
                references,
                ..
            } => (source_facts(rel, grain, not_null, checks, references, fault), vec![]),
            _ => {
                let claims = |claim: &dyn Fn(&ClaimKind) -> Outcome| {
                    let one = |c: &Claim| {
                        if c.tested.is_some() {
                            Outcome::Tested
                        } else {
                            repeatable(p, &proof.facts, &c.kind, claim(&c.kind))
                        }
                    };
                    rel.claims.iter().map(one).collect::<Vec<_>>()
                };
                if let Some(union) = union::Union::new(p, id, &proof.facts, &inner, product_scale, fault) {
                    (union.derived(), claims(&|k| union.claim(k)))
                } else {
                    let query = rel.query().expect("neither a source nor a union");
                    let written = Prover::new(p, query, &proof.facts, product_scale, fault);
                    let inner = inner[id]
                        .as_ref()
                        .map(|(q, d)| (Prover::new(p, q, &proof.facts, product_scale, fault), d));
                    // If the rewritten query relies on nothing, its facts replace those of the query as written
                    let prover = inner.as_ref().filter(|(_, d)| d.is_empty()).map_or(&written, |(x, _)| x);
                    numbered = prover.window_grains();
                    ties = prover.ties(id);
                    (prover.derived(), claims(&|k| either(&written, inner.as_ref(), k)))
                }
            }
        };
        proof.ties.extend(ties);
        for (n, (c, o)) in rel.claims.iter().zip(&outcomes).enumerate() {
            // Unproven contracts are not used in later proofs
            let deps = match o {
                Outcome::Proven(d) => d.clone(),
                Outcome::Tested => Deps::from([(id, n)]),
                Outcome::Unproven(_) if fault == Fault::UsesUnproven => Deps::new(),
                Outcome::Unproven(_) => continue,
            };
            assume(rel, &proof.facts, &mut facts, &c.kind, deps);
        }
        // Put the declared grain first, and also allow grains known from row numbers
        facts.grains.extend(numbered);
        if let Some(q) = rel.query() {
            proof.gaps.extend(values::find_gaps(p, id, q, &proof.facts));
            // The arguments of a function are known only where it is called, and its calls are already expanded there
            if !p.is_function {
                let inner = inner[id].as_ref().filter(|(_, d)| d.is_empty()).map(|(q, _)| q);
                proof.casts.extend(casts::find(p, id, q, inner, &proof.facts, product_scale, fault));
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
fn repeatable(p: &Program, facts: &[Facts], kind: &ClaimKind, o: Outcome) -> Outcome {
    match (kind.other(), o) {
        (Some(t), Outcome::Proven(d)) => match &facts[t].stable {
            Some(s) => Outcome::Proven(&d | s),
            None => Outcome::Unproven(vec![format!(
                "the result of `{}` can change on each run when the order of its `row_number()` has ties, so the two cannot be compared",
                p.rels[t].name
            )]),
        },
        (_, o) => o,
    }
}

/// Adds proven and `tested` contracts to the assumptions of later proofs
fn assume(rel: &Rel, all: &[Facts], f: &mut Facts, kind: &ClaimKind, deps: Deps) {
    let mut range = |i: usize, op: BinOp, v: Dec| {
        if rel.cols[i].ty != Type::Float {
            let r = Range {
                deps: deps.clone(),
                ..Range::from_cmp(op, v, rel.cols[i].ty == Type::Int)
            };
            f.cols[i].range.meet(&r);
        }
    };
    match kind {
        ClaimKind::Grain(g) => return f.grains.push((g.clone(), deps)),
        ClaimKind::SumEq(i, t, j) => return f.cols[*i].totals.push(((*t, *j), deps)),
        ClaimKind::References(i, t, j) => {
            // If the other table changes on each run, a check of one run says nothing about the next
            if let Some(s) = &all[*t].stable {
                f.cols[*i].refs.push(((*t, *j), &deps | s));
            }
            return;
        }
        // The range of non-NULL values also holds on the right side of a LEFT JOIN
        ClaimKind::Cmp(i, op, v) | ClaimKind::NullOr(i, op, v) => range(*i, *op, *v),
        ClaimKind::OneOf { col, values, .. } if rel.cols[*col].ty != Type::Float => values::narrow(&mut f.cols[*col].domain, values, &deps),
        ClaimKind::NotNull(_) | ClaimKind::IsNull(_) | ClaimKind::OneOf { .. } | ClaimKind::Implies(..) | ClaimKind::Row(_) => {}
    }
    if let ClaimKind::NotNull(i) | ClaimKind::Cmp(i, ..) | ClaimKind::OneOf { col: i, null: false, .. } = kind {
        f.cols[*i].not_null = better(f.cols[*i].not_null.take(), Some(deps.clone()));
    }
    if let Some(e) = kind.row_condition() {
        f.rows.push((kind.when().cloned(), e, deps));
    }
}

fn source_facts(
    rel: &Rel,
    grain: &Option<Vec<usize>>,
    not_null: &[bool],
    checks: &[Expr],
    references: &[Option<(RelId, usize)>],
    fault: Fault,
) -> Facts {
    let mut f = Facts {
        stable: Some(Deps::new()),
        rows: vec![],
        grains: grain.iter().map(|g| (g.clone(), Deps::new())).collect(),
        cols: not_null
            .iter()
            .zip(references)
            .map(|(n, x)| ColFacts {
                not_null: n.then(Deps::new),
                domain: None,
                range: Range::any(),
                totals: vec![],
                refs: x.iter().map(|x| (*x, Deps::new())).collect(),
                covers: vec![],
            })
            .collect(),
    };
    // check guarantees "not false". Each condition separated by `and` is not false either, so it is true for values that are not NULL
    for e in checks.iter().flat_map(|c| c.conjuncts()) {
        if let Some((Expr::Col(_, c), v)) = values::listed(e) {
            values::narrow(&mut f.cols[*c].domain, &v, &Deps::new());
        }
        let int = |c: usize| rel.cols[c].ty == Type::Int;
        match e {
            Expr::IsNull(x, true) => {
                if let Expr::Col(_, c) = **x {
                    f.cols[c].not_null = Some(Deps::new());
                }
            }
            Expr::Bin(op, a, b) if op.is_comparison() => match (&**a, &**b) {
                (Expr::Col(_, c), Expr::Num { value, .. }) => f.cols[*c].range.meet(&Range::from_cmp(*op, *value, int(*c))),
                (Expr::Num { value, .. }, Expr::Col(_, c)) => f.cols[*c].range.meet(&Range::from_cmp(op.flip(), *value, int(*c))),
                _ => {}
            },
            Expr::Between(x, a, b, false) => {
                if let (Expr::Col(_, c), Expr::Num { value: lo, .. }, Expr::Num { value: hi, .. }) = (&**x, &**a, &**b) {
                    f.cols[*c].range.meet(&Range::from_cmp(BinOp::Ge, *lo, int(*c)));
                    f.cols[*c].range.meet(&Range::from_cmp(BinOp::Le, *hi, int(*c)));
                }
            }
            _ => {}
        }
    }
    // A condition on a conversion says something about the texts, so keep it as it is
    for e in checks.iter().flat_map(|c| c.conjuncts()).filter(|e| has_cast(e)) {
        if let Some(e) = true_if_not_false(e, &f, fault) {
            f.rows.push((None, e, Deps::new()));
        }
    }
    // `A or B` is not false, so where A is false, B is not false, and the other way around
    for e in checks.iter().flat_map(|c| c.conjuncts()) {
        if let Expr::Bin(BinOp::Or, a, b) = e {
            for (a, b) in [(a, b), (b, a)] {
                if let Some(b) = true_if_not_false(b, &f, fault) {
                    f.rows.push((Some(Expr::Not(a.clone())), b, Deps::new()));
                }
            }
        }
    }
    f
}

fn has_cast(e: &Expr) -> bool {
    matches!(e, Expr::Cast { .. }) || e.children().into_iter().any(has_cast)
}

/// What is true about a row of a source when the condition is not false. None if nothing simple can be said
fn true_if_not_false(e: &Expr, f: &Facts, fault: Fault) -> Option<Expr> {
    fn never_null(e: &Expr, f: &Facts) -> bool {
        match e {
            Expr::Col(_, c) => f.cols[*c].not_null.is_some(),
            Expr::IsNull(..) => true,
            Expr::Not(_) | Expr::Neg(_) | Expr::In(..) | Expr::Between(..) => e.children().into_iter().all(|x| never_null(x, f)),
            Expr::Bin(op, ..) if *op != BinOp::Div => e.children().into_iter().all(|x| never_null(x, f)),
            e => e.is_const() && *e != Expr::Null,
        }
    }
    if never_null(e, f) || fault == Fault::CheckOrIgnoresNull {
        return Some(e.clone());
    }
    match e {
        // The column is NULL, or the comparison is true
        Expr::Bin(op, x, v) if op.is_comparison() && matches!(**x, Expr::Col(..) | Expr::Cast { .. }) && never_null(v, f) => {
            Some(Expr::Bin(BinOp::Or, Box::new(Expr::IsNull(x.clone(), false)), Box::new(e.clone())))
        }
        _ => None,
    }
}

/// Grains that can be proven and have no unnecessary column (up to 3 columns)
pub fn grain_candidates(p: &Program, proof: &Proof, r: RelId) -> Vec<Vec<usize>> {
    let union = union::Union::new(p, r, &proof.facts, &[], None, Fault::None);
    let prover = p.rels[r].query().map(|q| Prover::new(p, q, &proof.facts, None, Fault::None));
    let proven = |cols: &[usize]| match (&union, &prover) {
        (Some(u), _) => u.grain(cols).is_ok(),
        (_, Some(p)) => p.grain(cols).is_some(),
        _ => false,
    };
    let n = p.rels[r].cols.len();
    let mut found: Vec<Vec<usize>> = vec![];
    let mut level: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    for _ in 0..3 {
        let mut next = vec![];
        for s in level {
            if found.iter().any(|f| f.iter().all(|i| s.contains(i))) {
                continue;
            }
            if proven(&s) {
                found.push(s);
            } else {
                next.extend((s.last().unwrap() + 1..n).map(|i| [s.clone(), vec![i]].concat()));
            }
            if found.len() + next.len() > 2000 {
                return found;
            }
        }
        level = next;
    }
    found
}
