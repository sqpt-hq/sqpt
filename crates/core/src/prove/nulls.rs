//! Which expressions are never NULL.

use super::*;

/// Subexpressions that cannot be NULL when the condition is true
pub(super) fn non_null_if_true(e: &Expr) -> HashSet<Expr> {
    match e {
        Expr::Bin(BinOp::And, a, b) => &non_null_if_true(a) | &non_null_if_true(b),
        Expr::Bin(BinOp::Or, a, b) => &non_null_if_true(a) & &non_null_if_true(b),
        Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
        Expr::IsNull(x, true) => strict(x),
        Expr::In(x, ..) => strict(x),
        Expr::Func(Func::Like(_), _) => strict(e),
        Expr::Between(x, a, b, false) => &(&strict(x) | &strict(a)) | &strict(b),
        Expr::Between(x, _, _, true) => strict(x),
        Expr::Not(x) => match &**x {
            Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
            Expr::In(x, ..) | Expr::Between(x, ..) => strict(x),
            Expr::IsNull(x, false) => strict(x),
            x @ (Expr::Col(..) | Expr::Func(Func::Like(_), _)) => strict(x),
            _ => HashSet::new(),
        },
        Expr::Col(..) => strict(e),
        _ => HashSet::new(),
    }
}

/// Subexpressions that are not NULL if `e` is not NULL (including `e` itself)
pub(super) fn strict(e: &Expr) -> HashSet<Expr> {
    let mut s = match e {
        Expr::Neg(x) | Expr::Cast { x, .. } | Expr::AtZone(x, _) | Expr::FromUtc(x) | Expr::Trunc(_, x) => strict(x),
        Expr::AddDays(x, _) | Expr::AddMonths(x, _) | Expr::StartOfDay(x, _) => strict(x),
        Expr::Bin(op, a, b) if op.is_arith() => &strict(a) | &strict(b),
        Expr::Func(f, l) if !matches!(f, Func::Greatest | Func::Least) => l.iter().flat_map(strict).collect(),
        _ => HashSet::new(),
    };
    s.insert(e.clone());
    s
}

fn tests_null(e: &Expr) -> bool {
    match e {
        Expr::IsNull(..) => true,
        Expr::Not(x) => tests_null(x),
        Expr::Bin(BinOp::And | BinOp::Or, a, b) => tests_null(a) || tests_null(b),
        _ => false,
    }
}

impl Prover<'_> {
    /// 4.2: whether it cannot be NULL
    pub(super) fn non_null(&self, e: &Expr) -> Option<Deps> {
        match self.not_null.get(e) {
            Some(d) if d.is_empty() => Some(d.clone()),
            // A `tested` contract may say it, but a reason that needs no test is better
            d => better(self.never_null(e), d.cloned()),
        }
    }

    /// The same, from how the value is calculated
    pub(super) fn never_null(&self, e: &Expr) -> Option<Deps> {
        let all = |es: Vec<&Expr>| es.into_iter().try_fold(Deps::new(), |d, x| Some(&d | &self.non_null(x)?));
        match e {
            Expr::Col(t, _) if self.is_left(*t) && self.fault != Fault::LeftKeepsNotNull => None,
            Expr::Col(t, c) => self.facts[*t].cols[*c].not_null.clone(),
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Timestamp(_) | Expr::TimestampTz(_) | Expr::Bool(_) => {
                Some(Deps::new())
            }
            Expr::IsNull(..) => Some(Deps::new()),
            Expr::Today(_) => Some(Deps::new()),
            Expr::AddDays(x, _) | Expr::AddMonths(x, _) | Expr::StartOfDay(x, _) => self.non_null(x),
            Expr::Null => None,
            // Dividing by 0 gives NULL or an error
            Expr::Bin(BinOp::Div, a, b) => {
                let zero = Expr::Num {
                    value: Dec::ZERO,
                    decimal: false,
                };
                if !self.is_exact(b) {
                    return None;
                }
                let not_zero = self.truth(&Expr::Bin(BinOp::Ne, b.clone(), Box::new(zero)));
                (!not_zero.f).then_some(not_zero.deps).and_then(|d| Some(&d | &all(vec![a, b])?))
            }
            Expr::Bin(op @ (BinOp::And | BinOp::Or), a, b) => {
                // In `x is null or x > 0`, the second part only matters where `x` is not NULL
                let guarded = |a: &Expr, b: &Expr| {
                    let d = self.non_null(a).filter(|_| tests_null(a))?;
                    let mut p = self.clone();
                    if *op == BinOp::And {
                        p.assume(a, &Deps::new());
                    } else {
                        p.assume_false(a, &Deps::new());
                    }
                    Some(&d | &p.non_null(b)?)
                };
                all(vec![a, b]).or_else(|| guarded(a, b)).or_else(|| guarded(b, a))
            }
            Expr::Neg(_)
            | Expr::Not(_)
            | Expr::AtZone(..)
            | Expr::FromUtc(_)
            | Expr::Trunc(..)
            | Expr::Bin(..)
            | Expr::In(..)
            | Expr::Between(..) => all(e.children()),
            Expr::Cast { x, from, to, .. } => {
                let d = self.non_null(x)?;
                if *from == Type::Text && self.fault != Fault::CastIgnoresFailures {
                    return Some(&d | &self.convertible(x, *to)?);
                }
                Some(d)
            }
            Expr::Coalesce(l) => l.iter().fold(None, |d, x| better(d, self.non_null(x))),
            Expr::Func(f, l) => self.func_not_null(f, l),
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

    pub(super) fn null_hint(&self, e: &Expr) -> String {
        match e {
            Expr::Col(t, _) if self.is_left(*t) => format!(" (when the LEFT JOIN finds no row in {})", self.label(*t)),
            Expr::Agg(..) if self.q.group_by.is_empty() => " (when there are 0 rows, because there is no GROUP BY)".into(),
            Expr::Bin(BinOp::Div, ..) => " (when the divisor is 0)".into(),
            Expr::Cast { x, from: Type::Text, .. } if self.non_null(x).is_some() => " (when the text cannot be converted)".into(),
            Expr::Case(_, None) => " (when no condition matches, because there is no else)".into(),
            _ => String::new(),
        }
    }
}
