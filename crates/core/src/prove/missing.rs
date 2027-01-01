//! For an unproven contract, finds the contracts that are missing in the tables it reads.

use super::*;

/// How many tables upstream to try
const MAX_TABLES: usize = 8;

/// What to prove again after adding contracts. Everything else stays as in `proof`
pub(super) struct Again<'a> {
    pub(super) proof: &'a Proof,
    pub(super) rels: BTreeSet<RelId>,
}

impl ClaimKind {
    /// The same contract on other columns
    fn on_columns(&self, to: &impl Fn(usize) -> Option<usize>) -> Option<ClaimKind> {
        let condition = |e: &Expr| {
            let known = e.columns().iter().all(|(_, c)| to(*c).is_some());
            let put = |x: &Expr| match x {
                Expr::Col(t, c) => Some(Expr::Col(*t, to(*c)?)),
                _ => None,
            };
            known.then(|| e.replace(&put))
        };
        Some(match self {
            // `with` already needs a grain, and the grain of a model says more than a column
            ClaimKind::Grain(_) | ClaimKind::All(..) => return None,
            ClaimKind::NotNull(c) => ClaimKind::NotNull(to(*c)?),
            ClaimKind::IsNull(c) => ClaimKind::IsNull(to(*c)?),
            ClaimKind::Cmp(c, op, v) => ClaimKind::Cmp(to(*c)?, *op, *v),
            ClaimKind::NullOr(c, op, v) => ClaimKind::NullOr(to(*c)?, *op, *v),
            ClaimKind::OneOf { col, values, null } => ClaimKind::OneOf {
                col: to(*col)?,
                values: values.clone(),
                null: *null,
            },
            ClaimKind::Implies(a, k) => ClaimKind::Implies(condition(a)?, Box::new(k.on_columns(to)?)),
            ClaimKind::SumEq(c, t, x) => ClaimKind::SumEq(to(*c)?, *t, *x),
            ClaimKind::References(c, t, x) => ClaimKind::References(to(*c)?, *t, *x),
            ClaimKind::Covers(c, t, x) => ClaimKind::Covers(to(*c)?, *t, *x),
            ClaimKind::Row(e) => ClaimKind::Row(condition(e)?),
        })
    }
}

/// The column that an output mostly passes on, such as in `coalesce(x, 0)` and `sum(x)`
fn passed_on(e: &Expr) -> Option<(usize, usize)> {
    match e {
        Expr::Col(t, c) => Some((*t, *c)),
        Expr::Coalesce(l) => passed_on(&l[0]),
        Expr::Agg(AggFunc::Sum | AggFunc::Min | AggFunc::Max, _, Some(x)) => passed_on(x),
        _ => None,
    }
}

/// The same contract on the columns of the table that `r` takes them from
fn one_up(p: &Program, r: RelId, kind: &ClaimKind) -> Option<(RelId, ClaimKind)> {
    let q = p.rels[r].query()?;
    let table = Cell::new(None);
    let same = Cell::new(true);
    let up = kind.on_columns(&|c| {
        let (t, c) = passed_on(q.items.get(c)?)?;
        same.set(same.get() && table.replace(Some(t)).is_none_or(|before| before == t));
        Some(c)
    })?;
    let rel = q.tables[table.get().filter(|_| same.get())?].rel;
    // The other table must come before the one that gets the contract
    let known = up.other().is_none_or(|t| t < rel);
    (known && !p.rels[rel].is_source() && !p.rels[rel].is_part()).then_some((rel, up))
}

/// The contracts to add to the tables upstream, so that contract `n` of `r` can be proven.
/// Adds them and proves again, so the result is known to work. None if there are none
pub fn missing_contracts(p: &Program, proof: &Proof, r: RelId, n: usize, product_scale: Option<u32>) -> Option<Vec<(RelId, Claim)>> {
    let mut p = p.clone();
    let mut claim = p.rels[r].claims[n].clone();
    let mut at = r;
    let mut added = vec![];
    for _ in 0..MAX_TABLES {
        let (rel, kind) = one_up(&p, at, &claim.kind)?;
        // It is there already, but cannot be proven either
        if p.rels[rel].claims.iter().any(|c| c.kind == kind) {
            return None;
        }
        claim = Claim {
            kind,
            tested: None,
            span: p.rels[rel].span,
        };
        p.rels[rel].claims.push(claim.clone());
        added.push((rel, claim.clone()));
        at = rel;
        let mut rels = BTreeSet::from([rel]);
        for x in p.upstream(r).into_iter().filter(|x| *x > rel) {
            if p.deps(x).iter().any(|d| rels.contains(d)) {
                rels.insert(x);
            }
        }
        let after = prove_some(&p, product_scale, Fault::None, Some(&Again { proof, rels }));
        let proven = |o: Option<&Outcome>| matches!(o, Some(Outcome::Proven(_)));
        if proven(after.outcomes[rel].last()) {
            let all = added.iter().all(|(t, _)| proven(after.outcomes[*t].last()));
            return (all && proven(after.outcomes[r].get(n))).then_some(added);
        }
    }
    None
}
