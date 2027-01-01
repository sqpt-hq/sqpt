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

/// A `not in` that is never true if there is a NULL, and there can be one
#[derive(Debug, Clone)]
pub struct BadNotIn {
    pub rel: RelId,
    /// Which table of the query it reads
    pub table: usize,
    /// Whether the left side can be NULL, and whether the values it is compared with can
    pub value: bool,
    pub of: bool,
}

/// The output has `not exists` instead of `not in`, which is the same only without NULL
pub(super) fn find_not_in(cx: Context, id: RelId, q: &Query) -> Vec<BadNotIn> {
    let mut out = vec![];
    for (table, t) in q.tables.iter().enumerate() {
        let Some(n) = &t.not_in else { continue };
        // Every pair of a row that the rest of the WHERE keeps and a row that passes the filter in the `not in`
        let mut pairs = Query {
            distinct: false,
            items: vec![],
            group_by: vec![],
            having: None,
            qualify: None,
            ..q.clone()
        };
        pairs.tables[table] = Table {
            join: Some(JoinKind::Exists),
            on: n.filter.clone(),
            not_in: None,
            ..t.clone()
        };
        let p = Prover::new(cx, &pairs);
        let (value, of) = (p.non_null(&n.value).is_none(), p.non_null(&n.of).is_none());
        if value || of {
            out.push(BadNotIn { rel: id, table, value, of });
        }
    }
    out
}

/// The parts of `a and b and c`, or of `a or b or c`
fn parts<'e>(op: BinOp, e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Bin(o, a, b) if *o == op => {
            parts(op, a, out);
            parts(op, b, out);
        }
        _ => out.push(e),
    }
}

/// The `x` in `x is null`, or in `x is not null` if `negated`
fn null_test(e: &Expr, negated: bool) -> Option<&Expr> {
    match e {
        Expr::IsNull(x, n) if *n == negated => Some(x),
        Expr::Not(x) => null_test(x, !negated),
        _ => None,
    }
}

impl Prover<'_> {
    /// Whether a condition cannot be NULL where the expressions in `set` are not NULL.
    ///
    /// In `x is null or x > 0`, the second part only matters where `x` is not NULL: where it is, the result is true. In the same way,
    /// `x is not null and x > 0` is false there. Looks at each part only once, because conditions can be deeply nested
    fn defined(&self, e: &Expr, set: &[&Expr]) -> Option<Deps> {
        if set.contains(&e) {
            return Some(Deps::new());
        }
        let all = |es: Vec<&Expr>, set: &[&Expr]| es.into_iter().try_fold(Deps::new(), |d, x| Some(&d | &self.defined(x, set)?));
        match e {
            Expr::Bin(op @ (BinOp::And | BinOp::Or), ..) => {
                if let Some(d) = self.not_null.get(e) {
                    return Some(d.clone());
                }
                let mut l = vec![];
                parts(*op, e, &mut l);
                let mut set = set.to_vec();
                set.extend(l.iter().filter_map(|x| null_test(x, *op == BinOp::And)));
                all(l, &set)
            }
            Expr::Not(x) => self.defined(x, set),
            Expr::Bin(op, ..) if op.is_comparison() => all(e.children(), set),
            Expr::In(..) | Expr::Between(..) => all(e.children(), set),
            _ => self.non_null(e),
        }
    }
}

impl Prover<'_> {
    /// 4.2: whether it cannot be NULL
    pub(super) fn non_null(&self, e: &Expr) -> Option<Deps> {
        if let Some(d) = self.found.non_null.borrow().get(e) {
            return d.clone();
        }
        let d = match self.not_null.get(e) {
            Some(d) if d.is_empty() => Some(d.clone()),
            // A `tested` contract may say it, but a reason that needs no test is better
            d => better(self.never_null(e), d.cloned()),
        };
        self.found.non_null.borrow_mut().insert(e.clone(), d.clone());
        d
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
            Expr::Bin(BinOp::And | BinOp::Or, ..) => self.defined(e, &[]),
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
            Expr::Agg(AggFunc::Count, ..) => Some(Deps::new()),
            Expr::Window(w) => self.window_not_null(w),
            // Without GROUP BY, it is NULL when there are 0 rows
            Expr::Agg(..) | Expr::StringAgg(_) if self.q.group_by.is_empty() && self.fault != Fault::GlobalAggregateNotNull => None,
            Expr::Agg(_, _, a) => self.non_null(a.as_ref()?),
            Expr::StringAgg(s) => self.non_null(&s.x),
        }
    }

    /// The hint for the operand that can be NULL
    fn operand_hint(&self, e: &Expr) -> String {
        let operand = e.children().into_iter().find(|x| self.non_null(x).is_none());
        operand.map_or(String::new(), |x| self.null_hint(x))
    }

    pub(super) fn null_hint(&self, e: &Expr) -> String {
        match e {
            Expr::Col(t, _) if self.is_left(*t) => format!(" (when the LEFT JOIN finds no row in {})", self.label(*t)),
            Expr::Agg(..) | Expr::StringAgg(_) if self.q.group_by.is_empty() => {
                " (when there are 0 rows, because there is no GROUP BY)".into()
            }
            Expr::Window(w) if matches!(w.func, WindowFunc::Shift { default: None, .. }) => {
                " (when there is no such row). To use another value there, write it after the number of rows, such as `lag(x, 1, 0)`".into()
            }
            Expr::Window(w) if !w.has_current() => " (when there are no such rows)".into(),
            Expr::Bin(BinOp::Div, ..) => " (when the divisor is 0)".into(),
            Expr::Cast { x, from: Type::Text, .. } if self.non_null(x).is_some() => " (when the text cannot be converted)".into(),
            Expr::Bin(op, ..) if op.is_arith() => self.operand_hint(e),
            Expr::Func(Func::Days, _) => self.operand_hint(e),
            Expr::Case(_, None) => " (when no condition matches, because there is no else)".into(),
            _ => String::new(),
        }
    }
}
