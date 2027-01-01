//! Conversions between types: when they give a value, and `cast`s that could fail.
//!
//! The value of a `cast` that fails is NULL here, and the output SQL does the same. So nothing that is proven depends on
//! whether a `cast` fails, and a `cast` that could fail is reported separately.

use super::*;
use crate::eval::convert_constant;

/// A `cast` that is not known to always succeed
#[derive(Debug, Clone)]
pub struct BadCast {
    pub rel: RelId,
    /// The output column, if the `cast` is in one
    pub column: Option<usize>,
    pub span: Span,
    /// The whole `cast`. Columns are those of the query of `rel`
    pub expr: Expr,
    /// Constants that the text can be, and that cannot be converted
    pub values: Vec<Expr>,
}

impl<'a> Prover<'a> {
    /// Whether the text `x` is always NULL or a text that can be converted
    pub(super) fn convertible(&self, x: &Expr, to: Type) -> Option<Deps> {
        if let Some(d) = self.always_null(x) {
            return Some(d);
        }
        let known = |p: &Self| {
            let cast = Expr::Cast {
                x: Box::new(x.clone()),
                from: Type::Text,
                to,
                strict: Strict(None),
            };
            let values = p.domain(x).filter(|(v, _)| v.iter().all(|v| convert_constant(v, to).is_some()));
            better(p.not_null.get(&cast).cloned(), values.map(|(_, d)| d))
        };
        if let Some(d) = known(self) {
            return Some(d);
        }
        match x {
            Expr::Case(whens, els) => {
                let (values, deps) = self.reachable(whens, els);
                values.into_iter().try_fold(deps, |d, (v, mut p)| match v {
                    Some(v) => {
                        // `settle` can ask about this same `case` again
                        if !std::mem::replace(&mut p.converting, true) {
                            p.settle();
                        }
                        Some(&d | &p.convertible(v, to)?)
                    }
                    None => Some(d),
                })
            }
            Expr::Coalesce(l) => l.iter().try_fold(Deps::new(), |d, x| Some(&d | &self.convertible(x, to)?)),
            // Nothing is assumed here that could differ between the rows of a group
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.convertible(a, to),
            _ if self.converting => None,
            _ => {
                // A NULL is not a failure, so look only at the rows where the text is not NULL
                let mut p = self.clone();
                p.converting = true;
                p.assume(&Expr::IsNull(Box::new(x.clone()), true), &Deps::new());
                for (t, _) in non_null_columns(x) {
                    // The row of the LEFT JOIN has a match, because its column is not NULL
                    p.apply_facts(t, &Deps::new());
                }
                p.settle();
                known(&p)
            }
        }
    }

    /// The column that has a different value for each different value of `e`
    pub(super) fn original(&self, e: &Expr) -> Option<((usize, usize), Deps)> {
        match e {
            Expr::Col(t, c) => Some(((*t, *c), Deps::new())),
            Expr::Cast { x, from, to, .. } => {
                let (column, deps) = self.original(x)?;
                match (from, to) {
                    (Type::Text, Type::Date) if self.fault == Fault::CastForgetsFailures => Some((column, deps)),
                    // Only one text gives a date, but all texts that cannot be converted give NULL
                    (Type::Text, Type::Date) => Some((column, &deps | &self.convertible(x, *to)?)),
                    // '7' and '007' give the same number
                    (Type::Text, _) => (self.fault == Fault::CastKeepsTexts).then_some((column, deps)),
                    // All times of a day give the same date
                    (Type::Timestamp, _) => (self.fault == Fault::CastKeepsTimes).then_some((column, deps)),
                    _ => Some((column, deps)),
                }
            }
            Expr::FromUtc(x) | Expr::AddDays(x, _) | Expr::AddMonths(x, _) => self.original(x),
            Expr::AtZone(x, zone) if zone == "UTC" => self.original(x),
            // All dates of a month start on the same day
            Expr::Trunc(_, x) if self.fault == Fault::TruncKeepsDates => self.original(x),
            Expr::Func(_, l) if self.fault == Fault::FunctionKeepsValues => self.original(l.first()?),
            // In other zones, when clocks are set back, two points in time show the same time
            _ => None,
        }
    }

    /// Finds the `cast`s in `e` that could fail. The conditions of `case`, `and`, `or` and `coalesce` before a `cast` are taken into account
    fn bad_casts(&self, e: &Expr, out: &mut Vec<BadCast>) {
        if e.strict_cast().is_none() {
            return;
        }
        match e {
            Expr::Cast { x, to, strict, .. } => {
                self.bad_casts(x, out);
                if let Strict(Some(span)) = strict
                    && self.convertible(x, *to).is_none()
                {
                    let mut values = self.domain(x).map_or(vec![], |(v, _)| v);
                    values.retain(|v| convert_constant(v, *to).is_none());
                    out.push(BadCast {
                        rel: 0,
                        column: None,
                        span: *span,
                        expr: e.clone(),
                        values,
                    });
                }
            }
            Expr::Bin(BinOp::And, a, b) => {
                self.bad_casts(a, out);
                let mut p = self.clone();
                p.assume(a, &Deps::new());
                p.settle();
                p.bad_casts(b, out);
            }
            Expr::Bin(BinOp::Or, a, b) => {
                self.bad_casts(a, out);
                let mut p = self.clone();
                p.assume_not_true(a, &Deps::new());
                p.settle();
                p.bad_casts(b, out);
            }
            Expr::Coalesce(l) => {
                let mut p = self.clone();
                for x in l {
                    p.bad_casts(x, out);
                    p.assume(&Expr::IsNull(Box::new(x.clone()), false), &Deps::new());
                    p.settle();
                }
            }
            Expr::Case(whens, els) => {
                let mut rest = self.clone();
                for (cond, value) in whens {
                    rest.bad_casts(cond, out);
                    let truth = rest.truth(cond);
                    if truth.t {
                        let mut here = rest.clone();
                        here.assume(cond, &Deps::new());
                        here.settle();
                        here.bad_casts(value, out);
                    }
                    if truth.certain() {
                        return;
                    }
                    rest.assume_not_true(cond, &Deps::new());
                    rest.settle();
                }
                els.iter().for_each(|e| rest.bad_casts(e, out));
            }
            Expr::Window(_) => self.in_arguments(e, &mut |p, x| p.bad_casts(x, out)),
            _ => e.children().into_iter().for_each(|c| self.bad_casts(c, out)),
        }
    }
}

/// The columns that are not NULL if `x` is not NULL
fn non_null_columns(x: &Expr) -> Vec<(usize, usize)> {
    let mut v: Vec<_> = strict(x)
        .into_iter()
        .filter_map(|e| if let Expr::Col(t, c) = e { Some((t, c)) } else { None })
        .collect();
    v.sort();
    v
}

/// The `cast`s in a query that could fail for a row that reaches them.
/// `inner` is the query with LEFT JOINs that always find a match as INNER JOINs
pub(super) fn find(cx: Context, id: RelId, q: &Query, inner: Option<&Query>) -> Vec<BadCast> {
    let mut out: Vec<BadCast> = vec![];
    let mut add = |found: Vec<BadCast>, column: Option<usize>| {
        for b in found {
            // The same function can be called several times
            if !out.iter().any(|o| o.span == b.span && o.expr == b.expr) {
                out.push(BadCast { rel: id, column, ..b });
            }
        }
    };
    let look = |q: &Query, e: &Expr| {
        let mut found = vec![];
        let mut prover = Prover::new(cx, q);
        // The database may move a condition such as `b.id is not null` below the join, and calculate the `cast` there
        prover.matched = None;
        prover.bad_casts(e, &mut found);
        found
    };
    let has = |e: &&Expr| e.strict_cast().is_some();
    for (t, table) in q.tables.iter().enumerate() {
        // ON is calculated for every pair of rows, before any condition holds
        let Some(on) = table.on.as_ref().filter(has) else { continue };
        let mut q = q.clone();
        q.tables.truncate(t + 1);
        q.tables[t].join = Some(JoinKind::Inner);
        let mut prover = Prover::unfiltered(cx.p, &q, cx.facts);
        prover.apply_upstream();
        prover.apply_upstream();
        let mut found = vec![];
        prover.bad_casts(on, &mut found);
        add(found, None);
    }
    if let Some(e) = q.where_.as_ref().filter(has) {
        let mut before = q.clone();
        if cx.fault != Fault::CastAssumesFilter {
            before.where_ = None;
            // They are in the same WHERE, and the database chooses the order
            before.tables.retain(|t| !t.is_test());
        }
        (before.having, before.group_by, before.qualify) = (None, vec![], None);
        add(look(&before, e), None);
    }
    let either = |e: &Expr, having: bool| {
        let with = |q: &Query| {
            let mut q = q.clone();
            if !having {
                q.having = None;
            }
            // The database can calculate the columns before it removes rows
            if cx.fault != Fault::CastAssumesFilter {
                q.qualify = None;
            }
            look(&q, e)
        };
        let found = with(q);
        if !found.is_empty() && inner.is_some_and(|q| with(q).is_empty()) {
            return vec![];
        }
        found
    };
    for e in q.group_by.iter().chain(&q.having).chain(&q.qualify).filter(has) {
        add(either(e, false), None);
    }
    for (i, e) in q.items.iter().enumerate().filter(|(_, e)| has(e)) {
        add(either(e, true), Some(i));
    }
    out
}
