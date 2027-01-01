//! Proofs about SELECTs that are combined with `union`, `except` or `intersect`, and about the two parts of a FULL JOIN.
//!
//! For a `union`, a contract on single rows must hold in every SELECT.
//! For a grain, each SELECT must determine its rows, and rows of different SELECTs must not have the same key.
//! The rows of an `except` are rows of the first SELECT, and those of an `intersect` are rows of every SELECT.

use super::*;
use crate::full::{Split, split};
use sqpt_syntax::ast::SetOp;

pub(super) struct Parts<'a> {
    p: &'a Program,
    cols: &'a [Col],
    op: SetOp,
    fault: Fault,
    provers: Vec<Prover<'a>>,
    /// The same with LEFT JOINs that always find a match as INNER JOINs
    inner: Vec<Option<(Prover<'a>, &'a Deps)>>,
    /// The facts about each SELECT
    facts: Vec<&'a Facts>,
    full: Option<FullJoin>,
}

struct FullJoin {
    /// The values that are never the same in both parts, if they are not NULL. See `full::Split`
    keys: Option<Vec<(Expr, Expr)>>,
    /// The table that comes first
    head: RelId,
}

impl<'a> Parts<'a> {
    pub fn new(cx: Context<'a>, r: RelId, inner: &'a [Option<(Query, Deps)>]) -> Option<Self> {
        let p = cx.p;
        let (parts, op) = p.rels[r].parts()?;
        let prover = |x: &RelId| Prover::new(cx, p.rels[*x].query().expect("SELECT"));
        Some(Parts {
            p,
            cols: &p.rels[r].cols,
            op,
            fault: cx.fault,
            provers: parts.iter().map(prover).collect(),
            inner: parts
                .iter()
                .map(|x| inner.get(*x)?.as_ref().map(|(q, d)| (Prover::new(cx, q), d)))
                .collect(),
            facts: parts.iter().map(|x| &cx.facts[*x]).collect(),
            full: p.rels[r].full_join().map(|q| FullJoin {
                keys: split(q, 0, &p.query_col_ty(q)).keys,
                head: q.tables[0].rel,
            }),
        })
    }

    /// The same FULL JOIN with the rows of its second table first, which can prove more about that table
    pub fn turned(cx: Context<'a>, r: RelId, other: &'a Split) -> Self {
        Parts {
            p: cx.p,
            cols: &cx.p.rels[r].cols,
            op: SetOp::UnionAll,
            fault: cx.fault,
            provers: vec![Prover::new(cx, &other.left), Prover::new(cx, &other.rest)],
            inner: vec![None, None],
            facts: vec![],
            full: Some(FullJoin {
                keys: other.keys.clone(),
                head: other.left.tables[0].rel,
            }),
        }
    }

    /// Whether the contract compares with the table that comes first here
    pub fn is_about_head(&self, kind: &ClaimKind) -> bool {
        self.full.as_ref().is_some_and(|f| kind.other() == Some(f.head))
    }

    /// For a FULL JOIN, the totals of the first table reach a column that the other part leaves out, and all of its rows are kept
    pub fn add_head_facts(&self, facts: &mut Facts) {
        if self.full.is_none() {
            return;
        }
        for (i, f) in facts.cols.iter_mut().enumerate() {
            if self.only_first(i) {
                f.totals.extend(self.provers[0].totals(i).0);
            }
            f.covers.extend(self.provers[0].covers(i));
        }
    }

    /// Whether the column is NULL in the second part of a FULL JOIN
    fn only_first(&self, i: usize) -> bool {
        self.provers[1].q.items[i] == Expr::Null || self.fault == Fault::FullTotalIgnoresRest
    }

    pub fn derived(&self) -> Facts {
        let stable = self.facts.iter().try_fold(Deps::new(), |d, f| Some(&d | f.stable.as_ref()?));
        let cols = (0..self.cols.len()).map(|i| match self.op {
            SetOp::UnionAll | SetOp::Union => self.in_any(i),
            SetOp::Except => self.in_all(i, &self.facts[..1]),
            SetOp::Intersect => self.in_all(i, &self.facts),
        });
        Facts {
            rows: vec![],
            grains: vec![],
            cols: cols.collect(),
            stable,
        }
    }

    /// The facts about a column if each row comes from one of the SELECTs
    fn in_any(&self, i: usize) -> ColFacts {
        let parts = || self.facts.iter().map(|f| &f.cols[i]);
        // Combining decimal values into a floating-point column can change them
        let float = self.cols[i].ty == Type::Float;
        ColFacts {
            not_null: parts().try_fold(Deps::new(), |d, c| Some(&d | c.not_null.as_ref()?)),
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
    }

    /// The facts about a column if each row is in all of these SELECTs
    fn in_all(&self, i: usize, facts: &[&Facts]) -> ColFacts {
        let parts = || facts.iter().map(|f| &f.cols[i]);
        let mut range = Range::any();
        parts().for_each(|c| range.meet(&c.range));
        let first = self.facts[0].cols[i].covers.clone();
        ColFacts {
            not_null: parts().filter_map(|c| c.not_null.clone()).min_by_key(Deps::len),
            domain: parts().filter_map(|c| c.domain.clone()).min_by_key(|(values, _)| values.len()),
            range,
            totals: vec![],
            refs: parts().flat_map(|c| c.refs.clone()).collect(),
            covers: if self.fault == Fault::ExceptKeepsRows { first } else { vec![] },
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

    /// Whether a row of the second part of a FULL JOIN never has the same values in these columns as one of the first, because it would be a
    /// match for it
    fn no_match(&self, cols: &[usize]) -> Option<Deps> {
        let keys = self.full.as_ref()?.keys.as_ref()?;
        let (left, rest) = (&self.provers[0], &self.provers[1]);
        let apart = |(x, y): &(Expr, Expr)| {
            let mut found = cols.iter().filter(|c| left.q.items[**c] == *x && rest.q.items[**c] == *y);
            found.next()?;
            // Two NULLs are not a match, but they count as the same in a grain
            match better(left.non_null(x), rest.non_null(y)) {
                None if self.fault == Fault::FullKeysIgnoreNull => Some(Deps::new()),
                d => d,
            }
        };
        keys.iter().try_fold(Deps::new(), |d, k| Some(&d | &apart(k)?))
    }

    /// Whether these columns determine the row of one SELECT, or all of its columns if duplicates are removed
    fn part_grain(&self, k: usize, cols: &[usize]) -> Option<Deps> {
        let p = &self.provers[k];
        let outputs = if self.op == SetOp::UnionAll {
            None
        } else {
            p.decides_outputs(cols)
        };
        better(p.grain(cols), outputs)
    }

    pub fn grain(&self, cols: &[usize]) -> Result<Deps, Vec<String>> {
        // Without duplicates, all columns together determine the row
        if self.op != SetOp::UnionAll && (0..self.cols.len()).all(|c| cols.contains(&c)) {
            return Ok(Deps::new());
        }
        let every = match self.op {
            SetOp::UnionAll | SetOp::Union => 0,
            SetOp::Except => 1,
            SetOp::Intersect => self.provers.len(),
        };
        if every > 0 {
            let found = (0..every).filter_map(|k| self.part_grain(k, cols)).min_by_key(Deps::len);
            let why = || {
                (0..every)
                    .flat_map(|k| self.in_part(k, self.provers[k].grain_reasons(cols)))
                    .collect()
            };
            return found.ok_or_else(why);
        }
        let mut deps = Deps::new();
        let mut why = vec![];
        for (k, p) in self.provers.iter().enumerate() {
            match self.part_grain(k, cols) {
                Some(d) => deps.extend(d),
                None => why.extend(self.in_part(k, p.grain_reasons(cols))),
            }
        }
        let names = cols.iter().map(|c| self.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ");
        let mut overlap = false;
        for b in 1..self.provers.len() {
            for a in 0..b {
                let apart = cols.iter().filter_map(|c| self.apart(*c, a, b)).min_by_key(Deps::len);
                match better(self.no_match(cols), apart) {
                    Some(d) => deps.extend(d),
                    None if self.fault == Fault::UnionIgnoresOverlap => {}
                    None if let Some(full) = &self.full => why.push(self.why_same(full, &names)),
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
        let part = match (&self.full, self.op) {
            (Some(_), _) => {
                let (head, other) = (self.provers[0].label(0), self.provers[1].label(0));
                if k == 0 {
                    format!("in the rows of {head}, with or without a match")
                } else {
                    format!("in the rows of {other} without a match")
                }
            }
            (_, SetOp::Except) => return why,
            _ => format!("SELECT {}", k + 1),
        };
        why.into_iter().map(|w| format!("{part}: {w}")).collect()
    }

    /// Why a FULL JOIN may have two rows with the same key
    fn why_same(&self, full: &FullJoin, names: &str) -> String {
        let (left, rest) = (&self.provers[0], &self.provers[1]);
        let same = format!(
            "a row of {} without a match may have the same {names} as a row of {}",
            rest.label(0),
            left.label(0)
        );
        let Some(keys) = &full.keys else { return same };
        let keys: Vec<_> = keys
            .iter()
            .map(|(x, y)| format!("`coalesce({}, {})`", left.p.show(left.q, x), rest.p.show(rest.q, y)))
            .collect();
        format!(
            "{same}. They differ if the grain includes {}, and the key is not NULL in one of the tables",
            keys.join(" and ")
        )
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
            ClaimKind::SumEq(i, ..) if let Some(full) = &self.full => {
                let out = self.provers[0].claim(kind);
                if self.only_first(*i) || matches!(out, Outcome::Unproven(_)) {
                    return out;
                }
                return Outcome::Unproven(vec![format!(
                    "`{}` also has values in the rows without a match in `{}`, which adds to the total",
                    self.cols[*i].name, self.p.rels[full.head].name
                )]);
            }
            ClaimKind::SumEq(_, t, _) => {
                return Outcome::Unproven(vec![format!(
                    "the total of {} `{}` cannot be compared with the total of `{}` alone",
                    if self.op == SetOp::Union || self.op == SetOp::UnionAll {
                        "a"
                    } else {
                        "an"
                    },
                    self.op.name(),
                    self.p.rels[*t].name
                )]);
            }
            ClaimKind::Covers(..) if matches!(self.op, SetOp::Except | SetOp::Intersect) && self.fault != Fault::ExceptKeepsRows => {
                return Outcome::Unproven(vec![format!("`{}` can remove rows", self.op.name())]);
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
        if matches!(self.op, SetOp::Except | SetOp::Intersect) {
            let parts = match self.op {
                SetOp::Except if self.fault != Fault::ExceptUsesOthers => 1,
                _ => self.provers.len(),
            };
            let mut why = vec![];
            for (k, p) in self.provers.iter().enumerate().take(parts) {
                match either(p, self.inner[k].as_ref(), kind) {
                    Outcome::Unproven(w) => why.extend(self.in_part(k, w)),
                    proven => return proven,
                }
            }
            return Outcome::Unproven(why);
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
