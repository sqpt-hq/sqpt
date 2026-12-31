//! Proofs about the result of a `union`.
//!
//! A contract on single rows must hold in every SELECT.
//! For a grain, each SELECT must determine its rows, and rows of different SELECTs must not have the same key.

use super::*;

pub(super) struct Union<'a> {
    p: &'a Program,
    cols: &'a [Col],
    all: bool,
    fault: Fault,
    provers: Vec<Prover<'a>>,
    /// The same with LEFT JOINs that always find a match as INNER JOINs
    inner: Vec<Option<(Prover<'a>, &'a Deps)>>,
    /// The facts about each SELECT
    facts: Vec<&'a Facts>,
}

impl<'a> Union<'a> {
    pub fn new(cx: Context<'a>, r: RelId, inner: &'a [Option<(Query, Deps)>]) -> Option<Self> {
        let p = cx.p;
        let (parts, all) = p.rels[r].union()?;
        let prover = |x: &RelId| Prover::new(cx, p.rels[*x].query().expect("SELECT"));
        Some(Union {
            p,
            cols: &p.rels[r].cols,
            all,
            fault: cx.fault,
            provers: parts.iter().map(prover).collect(),
            inner: parts
                .iter()
                .map(|x| inner.get(*x)?.as_ref().map(|(q, d)| (Prover::new(cx, q), d)))
                .collect(),
            facts: parts.iter().map(|x| &cx.facts[*x]).collect(),
        })
    }

    pub fn derived(&self) -> Facts {
        let every = |f: &dyn Fn(&Facts) -> Option<Deps>| self.facts.iter().try_fold(Deps::new(), |d, x| Some(&d | &f(x)?));
        let column = |i: usize| {
            let parts = || self.facts.iter().map(|f| &f.cols[i]);
            // Combining decimal values into a floating-point column can change them
            let float = self.cols[i].ty == Type::Float;
            ColFacts {
                not_null: every(&|f| f.cols[i].not_null.clone()),
                domain: if float {
                    None
                } else {
                    parts().map(|c| c.domain.clone()).reduce(values::join).flatten()
                },
                range: if float {
                    Range::any()
                } else {
                    parts().map(|c| c.range.clone()).reduce(Range::hull).expect("two or more")
                },
                totals: vec![],
                refs: self.refs(i),
                // It is enough that one of the SELECTs has them all
                covers: parts().flat_map(|c| c.covers.clone()).collect(),
            }
        };
        Facts {
            rows: vec![],
            grains: vec![],
            cols: (0..self.cols.len()).map(column).collect(),
            stable: every(&|f| f.stable.clone()),
        }
    }

    /// Columns that have the values of every SELECT. A SELECT with `null` as the column does not matter
    fn refs(&self, i: usize) -> Vec<((RelId, usize), Deps)> {
        let parts = self.facts.iter().zip(&self.provers);
        parts
            .filter(|(_, p)| p.q.items[i] != Expr::Null)
            .map(|(f, _)| f.cols[i].refs.clone())
            .reduce(|a, b| {
                let both = |(x, d): (_, Deps)| b.iter().find(|(y, _)| *y == x).map(|(_, e)| (x, &d | e));
                a.into_iter().filter_map(both).collect()
            })
            .unwrap_or_default()
    }

    /// Whether no possible value in SELECT `a` can be a value in SELECT `b`
    fn excluded(&self, c: usize, a: usize, b: usize) -> Option<Deps> {
        let (a, b) = (&self.provers[a], &self.provers[b]);
        let (values, mut deps) = a.domain(&a.q.items[c])?;
        for v in values {
            let equal = Expr::Bin(BinOp::Eq, Box::new(b.q.items[c].clone()), Box::new(v));
            let truth = b.truth(&equal);
            if truth.t {
                return None;
            }
            deps.extend(truth.deps);
        }
        Some(deps)
    }

    /// Whether the column never has the same value in both SELECTs
    fn apart(&self, c: usize, a: usize, b: usize) -> Option<Deps> {
        if self.cols[c].ty == Type::Float {
            return None;
        }
        let (p, q) = (&self.provers[a], &self.provers[b]);
        let (x, y) = (&p.q.items[c], &q.q.items[c]);
        let (r, s) = (p.range(x), q.range(y));
        let before = |r: &Range, s: &Range| matches!((r.hi, s.lo), (Some((h, m)), Some((l, n))) if h < l || (h == l && (m || n)));
        let ranges = (r.empty || s.empty || before(&r, &s) || before(&s, &r)).then(|| &r.deps | &s.deps);
        let values = better(better(self.excluded(c, a, b), self.excluded(c, b, a)), ranges)?;
        // In a grain, two NULLs count as the same value
        let one_not_null = match better(p.non_null(x), q.non_null(y)) {
            None if self.fault == Fault::UnionOverlapIgnoresNull => Deps::new(),
            d => d?,
        };
        Some(&values | &one_not_null)
    }

    pub fn grain(&self, cols: &[usize]) -> Result<Deps, Vec<String>> {
        // Without duplicates, all columns together determine the row
        if !self.all && (0..self.cols.len()).all(|c| cols.contains(&c)) {
            return Ok(Deps::new());
        }
        let mut deps = Deps::new();
        let mut why = vec![];
        for (k, p) in self.provers.iter().enumerate() {
            // If duplicates are removed, it is enough to determine all output columns
            let outputs = if self.all { None } else { p.decides_outputs(cols) };
            match better(p.grain(cols), outputs) {
                Some(d) => deps.extend(d),
                None => why.extend(self.in_part(k, p.grain_reasons(cols))),
            }
        }
        let names = cols.iter().map(|c| self.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ");
        let mut overlap = false;
        for b in 1..self.provers.len() {
            for a in 0..b {
                match cols.iter().filter_map(|c| self.apart(*c, a, b)).min_by_key(Deps::len) {
                    Some(d) => deps.extend(d),
                    None if self.fault == Fault::UnionIgnoresOverlap => {}
                    None => {
                        overlap = true;
                        why.push(format!(
                            "SELECT {} and SELECT {} may return rows with the same {names}",
                            a + 1,
                            b + 1
                        ));
                    }
                }
            }
        }
        if overlap {
            why.push(
                "to tell them apart, add a column that shows which SELECT a row comes from (a different constant in each SELECT, such as `'store' as channel`), and include it in the grain"
                    .into(),
            );
        }
        if why.is_empty() { Ok(deps) } else { Err(why) }
    }

    fn in_part(&self, k: usize, why: Vec<String>) -> Vec<String> {
        why.into_iter().map(|w| format!("SELECT {}: {w}", k + 1)).collect()
    }

    /// Whether other types are combined into a floating-point column. This can change the values, so comparisons cannot be checked on the original ones
    fn converted(&self, c: usize) -> bool {
        self.cols[c].ty == Type::Float
            && self.provers.iter().any(|p| {
                let e = &p.q.items[c];
                *e != Expr::Null && p.ty(e) != Some(Type::Float)
            })
    }

    pub fn claim(&self, kind: &ClaimKind) -> Outcome {
        match kind {
            ClaimKind::Grain(g) => return self.grain(g).map_or_else(Outcome::Unproven, Outcome::Proven),
            ClaimKind::SumEq(_, t, _) => {
                return Outcome::Unproven(vec![format!(
                    "the total of a union cannot be compared with the total of `{}` alone",
                    self.p.rels[*t].name
                )]);
            }
            // It is enough that one of the SELECTs has all values
            ClaimKind::Covers(i, t, j) => {
                let parts = self.provers.iter().zip(&self.inner);
                let has = |p: &Prover| p.covers_all(*i, (*t, *j));
                let found = parts.filter_map(|(p, inner)| has(p).or_else(|| inner.as_ref().and_then(|(p, d)| Some(&has(p)? | d))));
                return found.min_by_key(Deps::len).map_or_else(
                    || {
                        Outcome::Unproven(vec![format!(
                            "none of the SELECTs is known to have all values of `{}`",
                            self.p.rels[*t].name
                        )])
                    },
                    Outcome::Proven,
                );
            }
            _ => {}
        }
        let target = if let ClaimKind::Implies(_, k) = kind { k } else { kind };
        let mut used: Vec<Expr> = kind.when().cloned().into_iter().collect();
        if !matches!(target, ClaimKind::NotNull(_) | ClaimKind::IsNull(_)) {
            used.extend(target.row_condition());
        }
        if let Some((_, c)) = used.iter().flat_map(Expr::columns).find(|(_, c)| self.converted(*c)) {
            return Outcome::Unproven(vec![format!(
                "the union converts some values of column `{}` to floating point, so sqpt does not prove conditions on its values",
                self.cols[c].name
            )]);
        }
        let mut deps = Deps::new();
        let mut why = vec![];
        let checked = if self.fault == Fault::UnionFirstOnly {
            1
        } else {
            self.provers.len()
        };
        for (k, p) in self.provers.iter().enumerate().take(checked) {
            match either(p, self.inner[k].as_ref(), kind) {
                Outcome::Proven(d) => deps.extend(d),
                Outcome::Unproven(w) => why.extend(self.in_part(k, w)),
                Outcome::Tested => unreachable!("removed before the call"),
            }
        }
        if why.is_empty() {
            Outcome::Proven(deps)
        } else {
            Outcome::Unproven(why)
        }
    }
}
