//! What is known from `row_number()`.
//!
//! Numbers are unique within a PARTITION BY group, so the partition keys and the number determine the row.
//! For rows that tie in the order, it is not fixed which one gets which number. The result of such a table can change on each run.

use super::*;

/// A `row_number()` whose order can have ties
#[derive(Debug, Clone, PartialEq)]
pub struct Tie {
    pub rel: RelId,
    /// None if it is in QUALIFY
    pub column: Option<usize>,
    /// Columns that make the order unique when added to it: (index of the table in the query, column index)
    pub add: Vec<(usize, usize)>,
}

impl<'a> Prover<'a> {
    /// All `row_number()`s: (index of the output column, or the number of columns for the one in QUALIFY)
    fn numbers(&self) -> Vec<(usize, &'a Expr)> {
        let items = self.q.items.iter().enumerate().filter(|(_, e)| matches!(e, Expr::RowNumber { .. }));
        items.chain(self.q.kept_number().map(|(e, _)| (self.q.items.len(), e))).collect()
    }

    /// The PARTITION BY keys of each `row_number()`
    pub(super) fn partitions(&self) -> Vec<(usize, &'a [Expr])> {
        let numbers = self.numbers().into_iter();
        numbers
            .filter_map(|(i, e)| match e {
                Expr::RowNumber { partition, .. } => Some((i, &partition[..])),
                _ => None,
            })
            .collect()
    }

    /// Adds what follows from the numbers. `before_qualify` becomes the number of dependencies that also hold before QUALIFY removes rows
    pub(super) fn window_fds(&self, fds: &mut Vec<Fd>, before_qualify: &mut usize) {
        for (i, partition) in self.partitions() {
            let mut from = if i < self.q.items.len() { vec![Attr::Out(i)] } else { vec![] };
            if self.fault != Fault::RowNumberIgnoresPartition {
                from.extend((0..partition.len()).map(|k| Attr::Part(i, k)));
            }
            for (k, x) in partition.iter().enumerate() {
                if let Some(o) = self.q.items.iter().position(|y| x == y) {
                    fds.push(Fd {
                        from: vec![Attr::Out(o)],
                        to: Attr::Part(i, k),
                        deps: Deps::new(),
                    });
                }
            }
            // The number in QUALIFY decides the row only if one number is left
            let one = self.q.kept_number().is_some_and(|(_, one)| one) || self.fault == Fault::QualifyKeepsOne;
            if i == self.q.items.len() && !one {
                continue;
            }
            if i == self.q.items.len() {
                *before_qualify = fds.len();
            }
            fds.extend((0..self.q.tables.len()).map(|t| Fd {
                from: from.clone(),
                to: Attr::Row(t),
                deps: Deps::new(),
            }));
        }
    }

    /// If all partition keys are in the output, they form a grain together with the number
    pub(super) fn window_grains(&self) -> Vec<(Vec<usize>, Deps)> {
        let items = &self.q.items;
        let grain = |(i, e): (usize, &Expr)| {
            let Expr::RowNumber { partition, .. } = e else { return None };
            let mut cols: Vec<usize> = partition.iter().map(|x| items.iter().position(|y| x == y)).collect::<Option<_>>()?;
            cols.push(i);
            let deps = self.grain(&cols)?;
            Some((cols, deps))
        };
        let mut out: Vec<_> = items.iter().enumerate().filter_map(grain).collect();
        // With only one row left for each group, the keys alone are a grain
        if let Some((Expr::RowNumber { partition, .. }, true)) = self.q.kept_number()
            && let Some(cols) = partition
                .iter()
                .map(|x| items.iter().position(|y| x == y))
                .collect::<Option<Vec<_>>>()
            && let Some(deps) = self.grain(&cols)
        {
            out.push((cols, deps));
        }
        out
    }

    /// Whether these columns determine the rows of all tables, among all rows that are numbered. QUALIFY removes rows only after that
    fn decides(&self, cols: impl Iterator<Item = (usize, usize)>) -> Option<Deps> {
        let c = closure(cols.map(|(t, c)| Attr::Col(t, c)), &self.fds[..self.before_qualify]);
        Prover::all(&c, (0..self.q.tables.len()).map(Attr::Row))
    }

    /// The partition and order keys that are plain columns. Calculated values are not used, because different rows can have the same value
    fn sorted_by(e: &Expr) -> Vec<(usize, usize)> {
        let column = |x: &&Expr| if let Expr::Col(t, c) = x { Some((*t, *c)) } else { None };
        e.children().iter().filter_map(column).collect()
    }

    pub(super) fn stable(&self) -> Option<Deps> {
        let mut deps = Deps::new();
        for f in &self.facts {
            deps.extend(f.stable.as_ref()?);
        }
        for (_, e) in self.numbers() {
            deps.extend(self.decides(Self::sorted_by(e).into_iter())?);
        }
        Some(deps)
    }

    pub(super) fn ties(&self, rel: RelId) -> Vec<Tie> {
        let mut out = vec![];
        let mut seen: Vec<&Expr> = vec![];
        for (column, e) in self.numbers() {
            let known = Self::sorted_by(e);
            let with = |add: &[(usize, usize)]| self.decides(known.iter().chain(add).copied()).is_some();
            // Report the same order only once
            if seen.contains(&e) || with(&[]) {
                continue;
            }
            seen.push(e);
            let grains = self.facts.iter().enumerate().filter_map(|(t, f)| Some((t, &f.grains.first()?.0)));
            let all = grains.flat_map(|(t, g)| g.iter().map(move |c| (t, *c))).collect();
            out.push(Tie {
                rel,
                column: (column < self.q.items.len()).then_some(column),
                add: explain::minimal(all, with).unwrap_or_default(),
            });
        }
        out
    }
}
