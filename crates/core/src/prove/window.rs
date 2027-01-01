//! What is known from functions with `over`.
//!
//! The numbers of `row_number()` are unique within a PARTITION BY group, so the partition keys and the number determine the row.
//! For rows that tie in the order, it is not fixed which one gets which number, or which one `lag` finds. The result of such a table can
//! change on each run. Ranks and running totals do not have this problem, because rows that tie get the same value.
//!
//! The arguments are calculated for other rows too. So only what holds for every row is used for them, and not the conditions of a `case`
//! around the function.

use super::*;

/// A function with `over`, or a `string_agg`, whose order can have ties, which changes the result
#[derive(Debug, Clone, PartialEq)]
pub struct Tie {
    pub rel: RelId,
    /// None if it is in `place`
    pub column: Option<usize>,
    pub place: &'static str,
    /// Columns that make the order unique when added to it: (index of the table in the query, column index)
    pub add: Vec<(usize, usize)>,
}

impl<'a> Prover<'a> {
    /// What is known about all rows of the query, without the assumptions about the current one
    pub(super) fn every_row(&self) -> Rc<Prover<'a>> {
        if self.fault == Fault::OtherRowsAreTheSame {
            return Rc::new(self.clone());
        }
        self.every_row.clone().unwrap_or_else(|| {
            Rc::new(Prover {
                product_scale: self.product_scale,
                fault: self.fault,
                work: self.work.clone(),
                ..Prover::unfiltered(self.p, self.q, self.all)
            })
        })
    }

    fn has_current(&self, w: &Window) -> bool {
        w.has_current() || self.fault == Fault::FrameHasCurrentRow
    }

    pub(super) fn window_not_null(&self, w: &Window) -> Option<Deps> {
        match &w.func {
            WindowFunc::RowNumber | WindowFunc::Rank { .. } | WindowFunc::Agg(AggFunc::Count, _) => Some(Deps::new()),
            // The value of the current row is one of them
            WindowFunc::Agg(_, x) if self.has_current(w) => self.non_null(x.as_ref()?),
            WindowFunc::Agg(..) => None,
            WindowFunc::Shift { x, default, .. } => {
                let found = self.every_row().non_null(x)?;
                match default {
                    Some(d) => Some(&found | &self.non_null(d)?),
                    None => (self.fault == Fault::ShiftFindsRow).then_some(found),
                }
            }
        }
    }

    /// `part` is the range of a part whose value becomes the result
    pub(super) fn window_range(&self, w: &Window, part: &impl Fn(&Self, &Expr) -> Range) -> Range {
        let at_least = |n: Dec, deps| Range {
            lo: Some((n, false)),
            deps,
            ..Range::any()
        };
        match &w.func {
            WindowFunc::RowNumber | WindowFunc::Rank { .. } => at_least(Dec::ONE, Deps::new()),
            WindowFunc::Agg(AggFunc::Count, x) => {
                let one = self
                    .has_current(w)
                    .then(|| x.as_ref().map_or(Some(Deps::new()), |x| self.non_null(x)));
                match one.flatten() {
                    Some(d) => at_least(Dec::ONE, d),
                    None => at_least(Dec::ZERO, Deps::new()),
                }
            }
            WindowFunc::Agg(f, Some(x)) => match f {
                AggFunc::Avg => self.every_row().average(x),
                // Rounding errors can add up
                AggFunc::Sum if self.ty(x) == Some(Type::Float) => Range::any(),
                AggFunc::Sum => self.every_row().range(x).of_sum(self.fault),
                _ => self.every_row().range(x),
            },
            WindowFunc::Agg(_, None) => Range::any(),
            WindowFunc::Shift { x, default, .. } => {
                let found = part(&self.every_row(), x);
                match default {
                    Some(d) => found.hull(part(self, d)),
                    None => found,
                }
            }
        }
    }

    /// The expressions whose values, from any row, are all values of the result
    pub(super) fn window_sources<'e>(&self, w: &'e Window) -> Option<(&'e Expr, Option<&'e Expr>)> {
        match &w.func {
            WindowFunc::Agg(AggFunc::Min | AggFunc::Max, Some(x)) => Some((x, None)),
            WindowFunc::Shift { x, default, .. } => Some((x, default.as_ref())),
            _ => None,
        }
    }

    pub(super) fn window_domain(&self, w: &Window) -> Option<values::Domain> {
        let (x, default) = self.window_sources(w)?;
        let found = self.every_row().domain(x);
        match default {
            Some(d) => values::join(found, self.domain(d)),
            None => found,
        }
    }

    /// The gaps, and the `cast`s that could fail, in the arguments
    pub(super) fn in_arguments(&self, w: &Expr, look: &mut impl FnMut(&Prover, &Expr)) {
        let p = self.every_row();
        w.children().into_iter().for_each(|x| look(&p, x));
    }

    /// If the result of an aggregate is always at least, or at most, the value of the current row: (that value, whether it is at least)
    pub(super) fn beyond_current<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, bool, Deps)> {
        let Expr::Window(w) = e else { return None };
        let WindowFunc::Agg(f, Some(x)) = &w.func else { return None };
        if !self.has_current(w) {
            return None;
        }
        match f {
            AggFunc::Min => Some((x, false, Deps::new())),
            AggFunc::Max => Some((x, true, Deps::new())),
            // Only if the values of the other rows cannot make it smaller
            AggFunc::Sum => {
                let r = self.every_row().range(x);
                if r.implies(BinOp::Ge, Dec::ZERO) || self.fault == Fault::TotalIgnoresSign {
                    return Some((x, true, r.deps));
                }
                r.implies(BinOp::Le, Dec::ZERO).then_some((x, false, r.deps))
            }
            _ => None,
        }
    }

    /// All functions with `over`: (index of the output column, or the number of columns for the one in QUALIFY)
    fn windows(&self) -> Vec<(usize, &'a Window)> {
        let all = self.q.items.iter().chain(&self.q.qualify).enumerate();
        all.flat_map(|(i, e)| e.windows().into_iter().map(move |w| (i, w))).collect()
    }

    /// The PARTITION BY keys of each output column that is a `row_number()`, and of the one in QUALIFY
    pub(super) fn partitions(&self) -> Vec<(usize, &'a [Expr])> {
        let n = self.q.items.len();
        let number = self.q.kept_number().map(|(e, _)| (n, e));
        let all = self.q.items.iter().enumerate().chain(number);
        all.filter_map(|(i, e)| Some((i, self.numbered(e)?))).collect()
    }

    /// The PARTITION BY keys, if it is a `row_number()`
    fn numbered<'e>(&self, e: &'e Expr) -> Option<&'e [Expr]> {
        match e {
            Expr::Window(w) if w.func == WindowFunc::RowNumber => Some(&w.partition),
            Expr::Window(w) if matches!(w.func, WindowFunc::Rank { .. }) && self.fault == Fault::RankIsUnique => Some(&w.partition),
            _ => None,
        }
    }

    /// Whether QUALIFY keeps at most one row of each group
    fn keeps_one(&self) -> bool {
        let one = |(e, one): (&Expr, bool)| one || (self.fault == Fault::RankIsUnique && self.numbered(e).is_some());
        self.q.kept_number().is_some_and(one) || self.fault == Fault::QualifyKeepsOne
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
            let one = self.keeps_one();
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
            let partition = self.numbered(e)?;
            let mut cols: Vec<usize> = partition.iter().map(|x| items.iter().position(|y| x == y)).collect::<Option<_>>()?;
            cols.push(i);
            let deps = self.grain(&cols)?;
            Some((cols, deps))
        };
        let mut out: Vec<_> = items.iter().enumerate().filter_map(grain).collect();
        // With only one row left for each group, the keys alone are a grain
        if let Some((number, true)) = self.q.kept_number()
            && let Some(partition) = self.numbered(number)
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
    fn sorted_by(w: &Window) -> Vec<(usize, usize)> {
        let column = |x: &Expr| if let Expr::Col(t, c) = x { Some((*t, *c)) } else { None };
        w.keys().filter_map(column).collect()
    }

    /// All `string_agg`: (index of the output column, or the number of columns for those in HAVING)
    fn string_aggs(&self) -> Vec<(usize, &'a StringAgg)> {
        let all = self.q.items.iter().chain(&self.q.having).enumerate();
        all.flat_map(|(i, e)| e.string_aggs().into_iter().map(move |s| (i, s))).collect()
    }

    /// Whether rows of a group with the same order, and the same values in `add`, always have the same text
    fn decides_text(&self, s: &StringAgg, add: &[(usize, usize)]) -> Option<Deps> {
        let ordered = || s.order.iter().map(|o| &o.expr);
        if s.distinct || ordered().any(|e| *e == s.x) || self.fault == Fault::StringAggIgnoresTies {
            return Some(Deps::new());
        }
        let column = |x: &Expr| if let Expr::Col(t, c) = x { Some(Attr::Col(*t, *c)) } else { None };
        let known = self.q.group_by.iter().chain(ordered()).filter_map(column);
        let c = closure(known.chain(add.iter().map(|(t, c)| Attr::Col(*t, *c))), &self.fds);
        Prover::all(&c, s.x.columns().into_iter().map(|(t, c)| Attr::Col(t, c)))
    }

    pub(super) fn stable(&self) -> Option<Deps> {
        let mut deps = Deps::new();
        for f in &self.facts {
            deps.extend(f.stable.as_ref()?);
        }
        for (_, e) in self.windows().into_iter().filter(|(_, w)| w.needs_order()) {
            deps.extend(self.decides(Self::sorted_by(e).into_iter())?);
        }
        for (_, s) in self.string_aggs() {
            deps.extend(self.decides_text(s, &[])?);
        }
        Some(deps)
    }

    /// The columns of a grain of each table, as far as they are known
    fn all_grains(&self) -> Vec<(usize, usize)> {
        let grains = self.facts.iter().enumerate().filter_map(|(t, f)| Some((t, &f.grains.first()?.0)));
        grains.flat_map(|(t, g)| g.iter().map(move |c| (t, *c))).collect()
    }

    pub(super) fn ties(&self, rel: RelId) -> Vec<Tie> {
        let mut out = vec![];
        let mut seen: Vec<&Window> = vec![];
        for (column, e) in self.windows().into_iter().filter(|(_, w)| w.needs_order()) {
            let known = Self::sorted_by(e);
            let with = |add: &[(usize, usize)]| self.decides(known.iter().chain(add).copied()).is_some();
            // Report the same order only once
            let same = |w: &&Window| w.partition == e.partition && w.order == e.order;
            if seen.iter().any(same) || with(&[]) {
                continue;
            }
            seen.push(e);
            out.push(Tie {
                rel,
                column: (column < self.q.items.len()).then_some(column),
                add: explain::minimal(self.all_grains(), with).unwrap_or_default(),
                place: "QUALIFY",
            });
        }
        for (column, s) in self.string_aggs() {
            let with = |add: &[(usize, usize)]| self.decides_text(s, add).is_some();
            if !with(&[]) {
                out.push(Tie {
                    rel,
                    column: (column < self.q.items.len()).then_some(column),
                    add: explain::minimal(self.all_grains(), with).unwrap_or_default(),
                    place: "HAVING",
                });
            }
        }
        out
    }
}
