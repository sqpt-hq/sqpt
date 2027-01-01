//! For an unproven grain or total, finds which JOIN multiplies the rows and how to fix it.

use super::*;

/// A JOIN that multiplies rows
#[derive(Debug, Clone, PartialEq)]
pub struct Fanout {
    /// The index of the table in the query
    pub table: usize,
    /// A fix that is known to work: once all JOINs are fixed, this JOIN no longer multiplies rows (and a grain can be proven as declared)
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fix {
    /// Remove a LEFT JOIN whose columns are not used
    DropJoin,
    /// Group into one row per join key before joining
    Aggregate {
        /// The columns to group by
        keys: Vec<usize>,
        /// The conditions in ON to move to the WHERE before grouping
        filters: Vec<Expr>,
        /// The columns that are used elsewhere and need an aggregate
        others: Vec<usize>,
    },
}

/// What one output row really represents
#[derive(Debug, Clone, PartialEq)]
pub enum Unit {
    /// One row per combination of rows of these tables
    Rows(Vec<usize>),
    /// One row per combination of these GROUP BY keys
    Keys(Vec<usize>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    pub unit: Option<Unit>,
    pub fanouts: Vec<Fanout>,
    /// The source columns that form a grain if they are in the output, including those already there
    pub key: Vec<(usize, usize)>,
}

/// Removes items from the front as long as the condition still holds
pub(super) fn minimal<T: Clone + PartialEq>(all: Vec<T>, enough: impl Fn(&[T]) -> bool) -> Option<Vec<T>> {
    if !enough(&all) {
        return None;
    }
    let mut kept = all.clone();
    for x in &all {
        let less: Vec<T> = kept.iter().filter(|y| *y != x).cloned().collect();
        if enough(&less) {
            kept = less;
        }
    }
    Some(kept)
}

impl Prover<'_> {
    fn rows_from(&self, start: Vec<Attr>, fds: &[Fd]) -> bool {
        let c = closure(start, fds);
        (0..self.q.tables.len()).all(|t| c.contains_key(&Attr::Row(t)))
    }

    /// The expressions in the query except the ON of `t`
    fn elsewhere(&self, t: usize) -> Vec<&Expr> {
        let q = self.q;
        let on = q
            .tables
            .iter()
            .enumerate()
            .filter(|(u, _)| *u != t)
            .filter_map(|(_, x)| x.on.as_ref());
        on.chain(&q.items)
            .chain(&q.where_)
            .chain(&q.group_by)
            .chain(&q.having)
            .chain(&q.qualify)
            .collect()
    }

    /// The fix, and the dependency from the left columns to the row of this table that holds after it
    fn fix(&self, t: usize) -> Option<(Fix, Fd)> {
        let table = &self.q.tables[t];
        let of_t = |e: &Expr| e.columns().into_iter().filter(|(u, _)| *u == t).map(|(_, c)| c).collect::<Vec<_>>();
        let used: BTreeSet<usize> = self.elsewhere(t).into_iter().flat_map(of_t).collect();
        let determined = |from| Fd {
            from,
            to: Attr::Row(t),
            deps: Deps::new(),
        };
        if self.is_left(t) && used.is_empty() {
            return Some((Fix::DropJoin, determined(vec![])));
        }
        let (mut keys, mut filters, mut outer) = (vec![], vec![], vec![]);
        for e in table.on.iter().flat_map(Expr::conjuncts) {
            let cols = e.columns();
            if let Expr::Bin(BinOp::Eq, a, b) = e
                && self.exact(a, b)
                && let (Expr::Col(u, x), Expr::Col(v, y)) = (&**a, &**b)
                && (*u == t) != (*v == t)
            {
                let (key, other) = if *u == t { (*x, (*v, *y)) } else { (*y, (*u, *x)) };
                if !keys.contains(&key) {
                    keys.push(key);
                }
                outer.push(Attr::Col(other.0, other.1));
            } else if !cols.is_empty() && cols.iter().all(|(u, _)| *u == t) {
                filters.push(e.clone());
            } else {
                // With a condition that compares each row with the left side, the table cannot be grouped first
                return None;
            }
        }
        // A condition on only the grouped columns works the same after grouping
        filters.retain(|e| of_t(e).iter().any(|c| !keys.contains(c)));
        // Grouping changes the meaning of a column used to join another table
        let joined = (0..self.q.tables.len())
            .filter(|u| *u != t)
            .filter_map(|u| self.q.tables[u].on.as_ref());
        if keys.is_empty() || joined.flat_map(of_t).any(|c| !keys.contains(&c)) {
            return None;
        }
        let others = used.into_iter().filter(|c| !keys.contains(c)).collect();
        Some((Fix::Aggregate { keys, filters, others }, determined(outer)))
    }

    /// Tables whose row is determined neither by `start` nor by the rows to their left, and how to fix them
    fn fanouts(&self, start: Vec<Attr>, only_left: bool) -> Vec<Fanout> {
        let known = closure(start.clone(), &self.fds);
        let tables: Vec<usize> = (1..self.q.tables.len())
            .filter(|t| !only_left || self.is_left(*t))
            .filter(|t| !known.contains_key(&Attr::Row(*t)))
            .filter(|t| !closure((0..*t).map(Attr::Row), &self.fds).contains_key(&Attr::Row(*t)))
            .collect();
        let fixes: Vec<_> = tables.iter().map(|t| self.fix(*t)).collect();
        // An equation moved to the WHERE before grouping is no longer known in the join
        let moved = |f: &Fd| {
            let Attr::Col(t, c) = f.to else { return false };
            let inside = f.from.iter().all(|a| matches!(a, Attr::Col(u, _) if *u == t));
            let filters = tables.iter().zip(&fixes).filter(|(u, _)| **u == t).flat_map(|(_, x)| match x {
                Some((Fix::Aggregate { filters, .. }, _)) => &filters[..],
                _ => &[],
            });
            let mut equal = filters.filter(|e| matches!(e, Expr::Bin(BinOp::Eq, ..)));
            inside && equal.any(|e| e.columns().contains(&(t, c)))
        };
        let mut fds: Vec<Fd> = self
            .fds
            .iter()
            .filter(|f| !moved(f))
            .map(|f| Fd {
                from: f.from.clone(),
                to: f.to.clone(),
                deps: f.deps.clone(),
            })
            .collect();
        let mut out = vec![];
        for (t, fix) in tables.iter().zip(fixes) {
            let fix = fix.map(|(fix, fd)| {
                fds.push(fd);
                fix
            });
            out.push(Fanout { table: *t, fix });
        }
        let after = closure(start, &fds);
        let solved = (0..self.q.tables.len())
            .filter(|t| !only_left || *t == 0 || self.is_left(*t))
            .all(|t| after.contains_key(&Attr::Row(t)));
        if !solved || out.iter().any(|f| f.fix.is_none()) {
            out.iter_mut().for_each(|f| f.fix = None);
        }
        out
    }

    fn unit(&self) -> Option<Unit> {
        let q = self.q;
        if !q.group_by.is_empty() {
            let enough = |keys: &[usize]| {
                let c = closure(keys.iter().map(|k| Attr::Key(*k)), &self.fds);
                (0..q.group_by.len()).all(|k| c.contains_key(&Attr::Key(k)))
            };
            return minimal((0..q.group_by.len()).collect(), enough).map(Unit::Keys);
        }
        if q.is_aggregate() || q.distinct {
            return None;
        }
        let enough = |rows: &[usize]| self.rows_from(rows.iter().map(|t| Attr::Row(*t)).collect(), &self.fds);
        // `exists` and `in` do not add rows
        minimal((0..q.tables.len()).filter(|t| !q.tables[*t].is_test()).collect(), enough).map(Unit::Rows)
    }

    /// The columns that form a grain if they are added to the output
    fn key_columns(&self, unit: &Option<Unit>) -> Vec<(usize, usize)> {
        let Some(Unit::Rows(tables)) = unit else { return vec![] };
        let grains: Option<Vec<_>> = tables
            .iter()
            .map(|t| Some(self.facts[*t].grains.first()?.0.iter().map(|c| (*t, *c)).collect::<Vec<_>>()))
            .collect();
        let enough = |cols: &[(usize, usize)]| self.rows_from(cols.iter().map(|(t, c)| Attr::Col(*t, *c)).collect(), &self.fds);
        grains.and_then(|g| minimal(g.concat(), enough)).unwrap_or_default()
    }
}

/// Explains an unproven contract. None except for contracts on the grain and on totals
pub fn explain(p: &Program, proof: &Proof, r: RelId, kind: &ClaimKind) -> Option<Explanation> {
    let q = p.rels[r].query()?;
    let prover = Prover::new(Context::exact(p, &proof.facts), q);
    match kind {
        ClaimKind::Grain(cols) => {
            let unit = prover.unit();
            let by_rows = matches!(unit, Some(Unit::Rows(_)));
            Some(Explanation {
                key: prover.key_columns(&unit),
                unit,
                fanouts: if by_rows {
                    prover.fanouts(cols.iter().map(|c| Attr::Out(*c)).collect(), false)
                } else {
                    vec![]
                },
            })
        }
        ClaimKind::SumEq(..) => Some(Explanation {
            unit: None,
            key: vec![],
            fanouts: prover.fanouts(vec![Attr::Row(0)], true),
        }),
        _ => None,
    }
}
