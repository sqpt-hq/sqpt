//! What later proofs may assume about a table.

use super::*;

/// Properties of a table that later proofs may assume
#[derive(Debug, Clone, Default)]
pub(super) struct Facts {
    /// Conditions that hold for every row: (left side of `implies`, condition that is true, assumptions). A column is `Col(0, column index)`
    pub(super) rows: Vec<(Option<Expr>, Expr, Deps)>,
    pub(super) grains: Vec<(Vec<usize>, Deps)>,
    pub(super) cols: Vec<ColFacts>,
    /// Whether running it again on the same data gives the same result (except for floating-point rounding errors)
    pub(super) stable: Option<Deps>,
}

#[derive(Debug, Clone)]
pub(super) struct ColFacts {
    pub(super) not_null: Option<Deps>,
    /// The possible values when it is not NULL
    pub(super) domain: Option<Domain>,
    pub(super) range: Range,
    /// Source columns whose total equals the total of this column
    pub(super) totals: Vec<((RelId, usize), Deps)>,
    /// Columns that have all values of this column except NULL
    pub(super) refs: Vec<((RelId, usize), Deps)>,
    /// Columns whose values except NULL are all in this column
    pub(super) covers: Vec<((RelId, usize), Deps)>,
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

/// Picks the one that relies on fewer assumptions
pub(super) fn better(a: Option<Deps>, b: Option<Deps>) -> Option<Deps> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.len() < a.len() { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// Adds proven and `tested` contracts to the assumptions of later proofs
pub(super) fn assume(rel: &Rel, all: &[Facts], f: &mut Facts, kind: &ClaimKind, deps: Deps) {
    let mut range = |i: usize, op: BinOp, v: Dec| {
        if rel.cols[i].ty != Type::Float || linear::safe_in_float(v) {
            let r = Range {
                deps: deps.clone(),
                ..Range::from_cmp(op, v, rel.cols[i].ty == Type::Int)
            };
            f.cols[i].range.meet(&r);
        }
    };
    // A table keeps what `today` was when it was created
    if rel.is_materialized() && kind.conditions().iter().any(Expr::has_today) {
        return;
    }
    match kind {
        ClaimKind::All(..) => return,
        ClaimKind::Grain(g) => return f.grains.push((g.clone(), deps)),
        ClaimKind::SumEq(i, t, j) => return f.cols[*i].totals.push(((*t, *j), deps)),
        ClaimKind::References(i, t, j) => {
            // If the other table changes on each run, a check of one run says nothing about the next
            if let Some(s) = &all[*t].stable {
                f.cols[*i].refs.push(((*t, *j), &deps | s));
            }
            return;
        }
        ClaimKind::Covers(i, t, j) => {
            if let Some(s) = &all[*t].stable {
                f.cols[*i].covers.push(((*t, *j), &deps | s));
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

pub(super) fn source_facts(rel: &Rel, fault: Fault) -> Facts {
    let RelKind::Source {
        grain,
        not_null,
        checks,
        references,
        ..
    } = &rel.kind
    else {
        unreachable!("only for sources")
    };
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
    // A condition on a conversion says something about the texts, so keep it as it is.
    // The same for a comparison between columns, and for `<>`, which are not in the ranges and values above
    for e in checks
        .iter()
        .flat_map(|c| c.conjuncts())
        .filter(|e| has_cast(e) || is_about_time(rel, e) || is_between_columns(e))
    {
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

fn is_between_columns(e: &Expr) -> bool {
    matches!(e, Expr::Bin(op, a, b) if op.is_comparison() && (*op == BinOp::Ne || (!a.is_const() && !b.is_const())))
}

fn is_about_time(rel: &Rel, e: &Expr) -> bool {
    let time = |e: &Expr| matches!(e.ty(&|_, c| rel.cols[c].ty), Some(Type::Date | Type::Timestamp | Type::TimestampTz));
    e.children().into_iter().any(time)
}

pub(super) fn has_cast(e: &Expr) -> bool {
    matches!(e, Expr::Cast { .. }) || e.children().into_iter().any(has_cast)
}

/// What is true about a row of a source when the condition is not false. None if nothing simple can be said
pub(super) fn true_if_not_false(e: &Expr, f: &Facts, fault: Fault) -> Option<Expr> {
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
        // One of the columns is NULL, or the comparison is true
        Expr::Bin(op, x, y) if op.is_comparison() && matches!((&**x, &**y), (Expr::Col(..), Expr::Col(..))) => {
            let or_null = |x: &Expr, e: Expr| Expr::Bin(BinOp::Or, Box::new(Expr::IsNull(Box::new(x.clone()), false)), Box::new(e));
            let columns = [x, y].into_iter().filter(|x| !never_null(x, f));
            Some(columns.fold(e.clone(), |e, x| or_null(x, e)))
        }
        // The column is NULL, or the comparison is true
        Expr::Bin(op, x, v) if op.is_comparison() && matches!(**x, Expr::Col(..) | Expr::Cast { .. }) && never_null(v, f) => {
            Some(Expr::Bin(BinOp::Or, Box::new(Expr::IsNull(x.clone(), false)), Box::new(e.clone())))
        }
        _ => None,
    }
}
