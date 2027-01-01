//! Proofs from `references`: every value of a column is in a column of another table.
//!
//! If a join only compares such a column with the other one, each row has a match.
//! An INNER JOIN then removes no rows, and a LEFT JOIN gives the same result as an INNER JOIN.

use super::*;

type Column = (RelId, usize);

impl<'a> Prover<'a> {
    /// Columns that have all values of the column `c` of table `t`, except NULL
    fn column_refs(&self, t: usize, c: usize) -> Vec<(Column, Deps)> {
        let mut v = self.facts[t].cols[c].refs.clone();
        // Its own table has them too, if it gives the same rows each time it is read
        if let Some(d) = &self.facts[t].stable {
            v.push(((self.q.tables[t].rel, c), d.clone()));
        }
        v
    }

    /// Whether the column `to` has all values of the column `from`
    fn has_all(&self, to: Column, from: Column) -> Option<Deps> {
        if to == from {
            return Some(Deps::new());
        }
        let covers = self.all[to.0].cols[to.1].covers.iter();
        covers.filter(|(x, _)| *x == from).map(|(_, d)| d.clone()).min_by_key(Deps::len)
    }

    /// Columns that a condition of the query compares `e` with, so they have all of its values that are left
    fn matched_refs(&self, e: &Expr) -> Vec<(Column, Deps)> {
        let mut conditions = self.row_conditions();
        if self.fault == Fault::ReferenceThroughLeftJoin {
            conditions.extend(self.q.tables.iter().filter_map(|t| t.on.as_ref()).flat_map(Expr::conjuncts));
        }
        let mut out = vec![];
        for c in conditions {
            let Expr::Bin(BinOp::Eq, a, b) = c else { continue };
            for (x, y) in [(a, b), (b, a)] {
                if **x == *e
                    && self.exact(a, b)
                    && let Expr::Col(t, c) = **y
                {
                    out.extend(self.column_refs(t, c));
                }
            }
        }
        out
    }

    /// Whether every value of `e` except NULL is in the column `to`
    pub(super) fn refers(&self, e: &Expr, to: Column) -> Option<Deps> {
        self.refers_after(e, to, true)
    }

    /// If `filtered`, the conditions of the query can be used, because they removed the other rows
    fn refers_after(&self, e: &Expr, to: Column, filtered: bool) -> Option<Deps> {
        let all = |es: Vec<&Expr>| {
            es.into_iter()
                .try_fold(Deps::new(), |d, x| Some(&d | &self.refers_after(x, to, filtered)?))
        };
        let matched = if filtered { self.matched_refs(e) } else { vec![] };
        let matched = matched.into_iter().filter_map(|(x, d)| Some(&d | &self.has_all(to, x)?));
        let matched = matched.min_by_key(Deps::len);
        let direct = match e {
            Expr::Null => Some(Deps::new()),
            Expr::Col(t, c) => {
                let refs = self.column_refs(*t, *c).into_iter();
                refs.filter_map(|(x, d)| Some(&d | &self.has_all(to, x)?)).min_by_key(Deps::len)
            }
            Expr::Case(w, els) => all(w.iter().map(|(_, v)| v).chain(els.as_deref()).collect()),
            Expr::Coalesce(l) => all(l.iter().collect()),
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.refers_after(a, to, filtered),
            // This only uses what holds for all rows
            Expr::Window(w) => self
                .window_sources(w)
                .and_then(|(x, default)| all([x].into_iter().chain(default).collect())),
            _ => None,
        };
        direct.or(matched)
    }

    pub(super) fn refs(&self, i: usize) -> Vec<(Column, Deps)> {
        let mut e = &self.q.items[i];
        if let Expr::Window(w) = e
            && let Some((x, None)) = self.window_sources(w)
        {
            e = x;
        }
        let mut v = match e {
            Expr::Col(t, c) => self.column_refs(*t, *c),
            _ => vec![],
        };
        v.extend(self.matched_refs(e));
        v
    }

    /// Only a column of the first table in FROM, if no row of that table is lost
    pub(super) fn covers(&self, i: usize) -> Vec<(Column, Deps)> {
        let q = self.q;
        let Expr::Col(0, c) = q.items[i] else { return vec![] };
        if (q.where_.is_some() || q.having.is_some() || q.qualify.is_some()) && self.fault != Fault::ReferenceIgnoresFilter {
            return vec![];
        }
        let tests = q.tables.iter().filter(|_| self.fault != Fault::ExistsKeepsRows);
        if tests.clone().any(|t| t.join == Some(JoinKind::NotExists)) {
            return vec![];
        }
        let inner = (1..q.tables.len()).filter(|t| !self.is_left(*t));
        let inner = inner.filter(|t| !q.tables[*t].is_test() || self.fault != Fault::ExistsKeepsRows);
        let Some(deps) = inner.map(|t| self.always_matched(t)).try_fold(Deps::new(), |d, x| Some(&d | &x?)) else {
            return vec![];
        };
        let mut v = self.facts[0].cols[c].covers.clone();
        if let Some(d) = &self.facts[0].stable {
            v.push(((q.tables[0].rel, c), d.clone()));
        }
        v.iter_mut().for_each(|(_, d)| d.extend(deps.iter().copied()));
        v
    }

    /// Whether the column `i` has every value of the column `from` except NULL
    pub(super) fn covers_all(&self, i: usize, from: Column) -> Option<Deps> {
        let refs = &self.all[from.0].cols[from.1].refs;
        let through = |x: Column, d: Deps| {
            if x == from {
                return Some(d);
            }
            // The values of `from` are all in `x`
            refs.iter().find(|(y, _)| *y == x).map(|(_, e)| &d | e)
        };
        let all = self.covers(i).into_iter().filter_map(|(x, d)| through(x, d));
        all.min_by_key(Deps::len)
    }

    /// Why `covers_all` is not known
    pub(super) fn covers_reasons(&self, i: usize) -> Vec<String> {
        let (q, head) = (self.q, self.label(0));
        let mut why = vec![];
        if !matches!(q.items[i], Expr::Col(0, _)) {
            why.push(format!(
                "`{}` is not a column of {head}, the first table in FROM",
                self.p.show(q, &q.items[i])
            ));
        }
        if q.where_.is_some() {
            why.push(format!("WHERE can remove rows of {head}"));
        }
        if q.having.is_some() {
            why.push("HAVING can remove groups".into());
        }
        if q.qualify.is_some() {
            why.push(format!("QUALIFY can remove rows of {head}"));
        }
        for t in (1..q.tables.len()).filter(|t| q.tables[*t].join == Some(JoinKind::NotExists)) {
            why.push(format!(
                "the `not exists` or `not in` with {} can remove rows of {head}",
                self.label(t)
            ));
        }
        for t in (1..q.tables.len()).filter(|t| !self.is_left(*t) && self.always_matched(*t).is_none()) {
            let kind = if q.tables[t].is_test() {
                "`exists` or `in`"
            } else {
                "INNER / CROSS JOIN"
            };
            why.push(format!("the {kind} with {} can remove rows of {head}", self.label(t)));
            why.extend(self.reference_hint(t));
        }
        if why.is_empty() {
            why.push(format!("{head} is not known to have all the values"));
        }
        why
    }

    /// If the ON of table `t` only compares one of its columns with a column of an earlier table: (that table and column, column of `t`)
    fn link(&self, t: usize) -> Option<((usize, usize), usize)> {
        let on = self.q.tables[t].on.as_ref()?.conjuncts();
        if on.len() != 1 && self.fault != Fault::ReferenceIgnoresConditions {
            return None;
        }
        on.into_iter().find_map(|e| {
            let Expr::Bin(BinOp::Eq, a, b) = e else { return None };
            let (Expr::Col(s, x), Expr::Col(u, y)) = (&**a, &**b) else {
                return None;
            };
            if !self.exact(a, b) {
                return None;
            }
            match (*s == t, *u == t) {
                (false, true) => Some(((*s, *x), *y)),
                (true, false) => Some(((*u, *y), *x)),
                _ => None,
            }
        })
    }

    /// Whether every value of the compared column except NULL has a match in table `t`
    fn linked(&self, t: usize) -> Option<((usize, usize), Deps)> {
        let (from, c) = self.link(t)?;
        let (from_column, to) = (Expr::Col(from.0, from.1), (self.q.tables[t].rel, c));
        // The join itself must not be used to prove that it finds a match
        let d = self.refers_after(&from_column, to, self.fault == Fault::ReferenceUsesJoin)?;
        Some((from, d))
    }

    /// Whether the INNER JOIN with table `t` finds a match for every row before it.
    /// Conditions of the query must not be used, because the join itself removes rows with NULL
    pub(super) fn always_matched(&self, t: usize) -> Option<Deps> {
        let ((s, c), d) = self.linked(t)?;
        if self.fault == Fault::ReferenceIgnoresNull {
            return Some(d);
        }
        if self.is_left(s) {
            return None;
        }
        Some(&d | self.facts[s].cols[c].not_null.as_ref()?)
    }

    /// The query with each LEFT JOIN that always finds a match as an INNER JOIN, which gives the same result.
    /// None if there is no such join
    pub(super) fn with_inner_joins(&self) -> Option<(Query, Deps)> {
        let mut q = self.q.clone();
        let mut deps = Deps::new();
        for t in 1..q.tables.len() {
            if q.tables[t].join == Some(JoinKind::Left)
                && let Some(((s, c), d)) = self.linked(t)
            {
                // Rows removed by the conditions of the query do not matter here
                let not_null = self.non_null(&Expr::Col(s, c));
                let Some(n) = not_null.or((self.fault == Fault::ReferenceIgnoresNull).then(Deps::new)) else {
                    continue;
                };
                q.tables[t].join = Some(JoinKind::Inner);
                deps.extend(&d | &n);
            }
        }
        q.tables
            .iter()
            .zip(&self.q.tables)
            .any(|(a, b)| a.join != b.join)
            .then_some((q, deps))
    }

    /// Why `refers` is not known
    pub(super) fn reference_reason(&self, e: &Expr, to: Column) -> String {
        let name = |(r, c): Column| format!("{}.{}", self.p.rels[r].name, self.p.rels[r].cols[c].name);
        if let Expr::Col(t, c) = e
            && let Some((from, _)) = self.facts[*t].cols[*c].refs.first()
        {
            return format!(
                "the values of `{}` are in `{}`, but `{}` is not known to have all of them",
                self.p.show(self.q, e),
                name(*from),
                name(to)
            );
        }
        format!("`{}` is not known to have only values of `{}`", self.p.show(self.q, e), name(to))
    }

    /// Suggests a declaration if it is all that is missing for the INNER JOIN with table `t`
    pub(super) fn reference_hint(&self, t: usize) -> Option<String> {
        let ((s, c), d) = self.link(t)?;
        let name = |t: usize, c: usize| {
            let rel = &self.p.rels[self.q.tables[t].rel];
            (rel.name.clone(), rel.cols[c].name.clone())
        };
        let ((from, column), (to, key)) = (name(s, c), name(t, d));
        if self.linked(t).is_some() {
            return Some(format!("`{from}.{column}` can be NULL, and rows with NULL have no match"));
        }
        let otherwise = if self.q.tables[t].is_test() {
            ""
        } else {
            ". Otherwise, use a LEFT JOIN"
        };
        Some(format!(
            "if every `{from}.{column}` is in `{to}`, declare it with `references {to} ({key})`{otherwise}"
        ))
    }
}

/// Repeats `with_inner_joins`, because a match in one table can lead to a match in the next
pub(super) fn rewrite(cx: Context, q: &Query) -> Option<(Query, Deps)> {
    let (mut q, mut deps) = Prover::new(cx, q).with_inner_joins()?;
    while let Some((next, d)) = Prover::new(cx, &q).with_inner_joins() {
        q = next;
        deps.extend(d);
    }
    Some((q, deps))
}
