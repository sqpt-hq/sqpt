//! The possible values of expressions, and gaps in `case`.

use super::rows::Truth;
use super::*;
use crate::eval::constant_truth;

/// The limit when listing the values of an integer range
const MAX_INTEGERS: usize = 32;

/// If a condition is about one expression and constants, returns that expression
fn subject(e: &Expr) -> Option<&Expr> {
    fn go<'e>(e: &'e Expr, found: &mut Option<&'e Expr>) -> bool {
        let mut is = |x: &'e Expr| match *found {
            Some(f) => f == x,
            None => {
                *found = Some(x);
                true
            }
        };
        match e {
            Expr::Bool(_) => true,
            Expr::Not(x) => go(x, found),
            Expr::Bin(BinOp::And | BinOp::Or, a, b) => go(a, found) && go(b, found),
            Expr::Bin(op, a, b) if op.is_comparison() => match (a.is_const(), b.is_const()) {
                (true, true) => true,
                (false, true) => is(a),
                (true, false) => is(b),
                (false, false) => false,
            },
            Expr::In(x, l, _) => l.iter().all(Expr::is_const) && (x.is_const() || is(x)),
            Expr::Between(x, a, b, _) => a.is_const() && b.is_const() && (x.is_const() || is(x)),
            Expr::IsNull(x, _) => is(x),
            Expr::Func(Func::Like(_), l) => l[0].is_const() || is(&l[0]),
            Expr::Col(..) | Expr::Case(..) | Expr::Coalesce(_) => is(e),
            _ => false,
        }
    }
    let mut found = None;
    if go(e, &mut found) { found } else { None }
}

/// Values such that, if the condition is not false, any non-NULL value is one of them
pub(super) fn listed(e: &Expr) -> Option<(&Expr, Vec<Expr>)> {
    match e {
        Expr::In(x, l, false) if !x.is_const() && l.iter().all(Expr::is_const) => Some((x, l.clone())),
        Expr::Bin(BinOp::Eq, a, b) if b.is_const() && !a.is_const() => Some((a, vec![(**b).clone()])),
        Expr::Bin(BinOp::Eq, a, b) if a.is_const() && !b.is_const() => Some((b, vec![(**a).clone()])),
        Expr::IsNull(x, false) => Some((x, vec![])),
        Expr::Bin(BinOp::Or, a, b) => {
            let ((x, mut v), (y, w)) = (listed(a)?, listed(b)?);
            v.extend(w);
            (x == y).then_some((x, v))
        }
        _ => None,
    }
}

pub(super) fn same(a: &Expr, b: &Expr) -> bool {
    a == b || compare_constants(BinOp::Eq, a, b) == Some(true)
}

/// The possible values that are not NULL, and the assumptions
pub(super) type Domain = (Vec<Expr>, Deps);

/// Values in at least one of the lists. None if either is unknown
pub(super) fn join(a: Option<Domain>, b: Option<Domain>) -> Option<Domain> {
    let ((mut v, d), (w, e)) = (a?, b?);
    for x in w {
        if !v.iter().any(|y| same(&x, y)) {
            v.push(x);
        }
    }
    Some((v, &d | &e))
}

/// Keeps only values in both lists. Relies on the assumptions of the other list only if it becomes smaller
pub(super) fn narrow(d: &mut Option<Domain>, values: &[Expr], deps: &Deps) {
    match d {
        None => *d = Some((values.to_vec(), deps.clone())),
        Some((v, used)) => {
            let n = v.len();
            v.retain(|x| values.iter().any(|y| same(x, y)));
            if v.len() < n {
                used.extend(deps.iter().copied());
            }
        }
    }
}

fn with_value(cond: &Expr, subject: &Expr, value: &Expr) -> Option<Option<bool>> {
    constant_truth(&cond.replace(&|x| (x == subject).then(|| value.clone())))
}

impl<'a> Prover<'a> {
    /// The possible values of `e` when it is not NULL. None if unknown
    pub(super) fn domain(&self, e: &Expr) -> Option<Domain> {
        let ty = self.ty(e);
        if ty == Some(Type::Float) {
            return None;
        }
        let union = |parts: Vec<Option<Domain>>| parts.into_iter().fold(Some((vec![], Deps::new())), join);
        let mut out: Option<Domain> = match e {
            e if e.is_const() => return Some((vec![e.clone()], Deps::new())),
            Expr::Null => return Some((vec![], Deps::new())),
            Expr::Col(t, c) => self.facts[*t].cols[*c].domain.clone(),
            Expr::Case(whens, els) => {
                let (branches, deps) = self.reachable(whens, els);
                let mut parts: Vec<_> = branches
                    .iter()
                    .map(|(v, p)| v.map_or(Some((vec![], Deps::new())), |v| p.domain(v)))
                    .collect();
                parts.push(Some((vec![], deps)));
                union(parts)
            }
            // A text that cannot be converted gives NULL, which is not in the list
            Expr::Cast { x, to, .. } => self.domain(x).map(|(values, deps)| {
                let values = values.iter().filter_map(|v| convert_constant(v, *to));
                let mut distinct: Vec<Expr> = vec![];
                values.for_each(|v| {
                    if !distinct.iter().any(|w| same(&v, w)) {
                        distinct.push(v);
                    }
                });
                (distinct, deps)
            }),
            Expr::Func(f, l) => self.func_domain(f, l),
            Expr::Coalesce(l) => union(l.iter().map(|x| self.domain(x)).collect()),
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.domain(a),
            Expr::Window(w) => self.window_domain(w),
            _ => None,
        };
        if out.is_none() && ty == Some(Type::Bool) {
            out = Some((vec![Expr::Bool(true), Expr::Bool(false)], Deps::new()));
        }
        if out.is_none() && ty == Some(Type::Int) {
            let r = self.range(e);
            out = r.integers(MAX_INTEGERS).map(|v| (v, r.deps));
        }
        if out.is_none() && ty == Some(Type::Date) {
            out = self.dates(e, MAX_INTEGERS as i64);
        }
        for (cond, is_true, deps) in &self.truths {
            if *is_true
                && let Some((x, values)) = listed(cond)
                && x == e
            {
                narrow(&mut out, &values, deps);
            }
        }
        if let Some((values, used)) = &mut out {
            for (cond, is_true, deps) in &self.truths {
                if subject(cond) != Some(e) {
                    continue;
                }
                let n = values.len();
                values.retain(|v| with_value(cond, e, v).is_none_or(|r| (r == Some(true)) == *is_true));
                if values.len() < n {
                    used.extend(deps.iter().copied());
                }
            }
        }
        out
    }

    /// Tries each possible value to narrow down the condition
    pub(super) fn truth_by_values(&self, cond: &Expr, out: &mut Truth) {
        let Some(x) = subject(cond) else { return };
        let Some((mut values, mut deps)) = self.domain(x) else { return };
        match self.non_null(x) {
            Some(d) => deps.extend(d),
            None => values.push(Expr::Null),
        }
        let (mut t, mut f, mut n) = (false, false, false);
        for v in &values {
            match with_value(cond, x, v) {
                Some(Some(true)) => t = true,
                Some(Some(false)) => f = true,
                Some(None) => n = true,
                None => return,
            }
        }
        if (out.t && !t) || (out.f && !f) || (out.n && !n) {
            out.t &= t;
            out.f &= f;
            out.n &= n;
            out.deps.extend(deps);
        }
    }

    /// The `case` expressions without else that may have rows that match no condition: (case, explanation)
    pub(super) fn gaps(&self, e: &Expr, out: &mut Vec<(Expr, Vec<String>)>) {
        if let Expr::Window(_) = e {
            return self.in_arguments(e, &mut |p, x| p.gaps(x, out));
        }
        // `count(case when c then 1 end)` counts some of the rows, like `filter`. With several conditions, one may be missing
        if let Expr::Agg(_, _, Some(x)) = e
            && let Expr::Case(whens, None) = &**x
            && let [(cond, value)] = &whens[..]
        {
            self.gaps(cond, out);
            let mut here = self.clone();
            here.assume(cond, &Deps::new());
            return here.gaps(value, out);
        }
        let Expr::Case(whens, els) = e else {
            return e.children().into_iter().for_each(|c| self.gaps(c, out));
        };
        let mut rest = self.clone();
        for (cond, value) in whens {
            rest.gaps(cond, out);
            let truth = rest.truth(cond);
            if truth.t {
                let mut here = rest.clone();
                here.assume(cond, &Deps::new());
                here.gaps(value, out);
            }
            if truth.certain() {
                return;
            }
            rest.assume_not_true(cond, &Deps::new());
        }
        if let Some(els) = els {
            return rest.gaps(els, out);
        }
        if out.iter().any(|(x, _)| x == e) {
            return;
        }
        let mut subjects: Vec<&Expr> = vec![];
        for x in whens.iter().filter_map(|(c, _)| subject(c)) {
            if !subjects.contains(&x) {
                subjects.push(x);
            }
        }
        // If all conditions are about one expression, show the missing values
        let notes = match subjects[..] {
            [x] if whens.iter().all(|(c, _)| subject(c).is_some()) => {
                let show = self.p.show(self.q, x);
                let mut v = vec![];
                match rest.domain(x) {
                    Some((values, _)) if !values.is_empty() => {
                        let all: Vec<_> = values.iter().map(|v| self.p.show(self.q, v)).collect();
                        v.push(format!("no condition matches when `{show}` is {}", all.join(" or ")));
                    }
                    Some(_) => {}
                    None => v.push(format!("no condition matches for some values of `{show}`")),
                }
                if rest.non_null(x).is_none() {
                    v.push(format!("no condition matches when `{show}` is NULL"));
                }
                v
            }
            _ => vec!["there may be rows that match no condition".into()],
        };
        out.push((e.clone(), notes));
    }
}

/// A gap in a `case`, where the result is NULL
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub rel: RelId,
    /// The output column, if the `case` is in one
    pub column: Option<usize>,
    pub notes: Vec<String>,
}

pub(super) fn find_gaps(cx: Context, id: RelId, q: &Query) -> Vec<Gap> {
    let mut found: Vec<(Expr, Vec<String>)> = vec![];
    let mut out = vec![];
    let after = Prover::new(Context::exact(cx.p, cx.facts), q);
    // ON and WHERE are calculated before the rows are filtered
    let before = Prover::unfiltered(cx.p, q, cx.facts);
    let mut look = |prover: &Prover, e: &Expr, column: Option<usize>| {
        let n = found.len();
        prover.work.restart();
        prover.gaps(e, &mut found);
        out.extend(found[n..].iter().map(|(_, notes)| Gap {
            rel: id,
            column,
            notes: notes.clone(),
        }));
    };
    q.items.iter().enumerate().for_each(|(i, e)| look(&after, e, Some(i)));
    q.group_by
        .iter()
        .chain(&q.having)
        .chain(&q.qualify)
        .for_each(|e| look(&after, e, None));
    q.tables
        .iter()
        .filter_map(|t| t.on.as_ref())
        .chain(&q.where_)
        .for_each(|e| look(&before, e, None));
    out
}
