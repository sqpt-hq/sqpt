//! Functional dependencies: which columns determine a row, and so which grains hold.

use super::*;

/// An attribute in a dependency
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Attr {
    Col(usize, usize),
    /// The row of a table itself
    Row(usize),
    /// A GROUP BY key
    Key(usize),
    /// A PARTITION BY key of a `row_number()` in an output column, or after the last column, in QUALIFY
    Part(usize, usize),
    /// An output column
    Out(usize),
}

pub(super) struct Fd {
    pub(super) from: Vec<Attr>,
    pub(super) to: Attr,
    pub(super) deps: Deps,
}

/// Whether it has the same value in every row
fn is_fixed(e: &Expr) -> bool {
    e.is_const() || e.has_today() && e.columns().is_empty() && !e.has_agg() && e.windows().is_empty()
}

/// The two sides, if this says that they are the same: `a = b`, or `a is not distinct from b`. In the second, both can be NULL, which counts
/// as one value in a grain
fn equated(e: &Expr) -> Option<(&Expr, &Expr)> {
    match e {
        Expr::Bin(BinOp::Eq, a, b) => Some((a, b)),
        e => sides_of_same(e),
    }
}

pub(super) type Closure = HashMap<Attr, Deps>;

pub(super) fn closure(start: impl IntoIterator<Item = Attr>, fds: &[Fd]) -> Closure {
    let mut c: Closure = start.into_iter().map(|a| (a, Deps::new())).collect();
    // Use up the unconditional rules first, so that `tested` contracts are used only when needed
    for conditional in [false, true] {
        let mut changed = true;
        while changed {
            changed = false;
            for fd in fds.iter().filter(|f| conditional || f.deps.is_empty()) {
                if !c.contains_key(&fd.to) && fd.from.iter().all(|a| c.contains_key(a)) {
                    let deps = fd.from.iter().fold(fd.deps.clone(), |d, a| &d | &c[a]);
                    c.insert(fd.to.clone(), deps);
                    changed = true;
                }
            }
        }
    }
    c
}

impl Prover<'_> {
    pub(super) fn collect_fds(&mut self) {
        let mut fds = vec![];
        let mut fd = |from: Vec<Attr>, to: Attr, deps: Deps| fds.push(Fd { from, to, deps });
        let col = |e: &Expr| if let Expr::Col(t, c) = e { Some(Attr::Col(*t, *c)) } else { None };

        // Equations that hold for all remaining rows
        let mut equalities: Vec<&Expr> = self.row_conditions();
        if self.fault == Fault::LeftOnAsInner {
            let left = self.q.tables.iter().filter(|t| t.join == Some(JoinKind::Left));
            equalities.extend(left.filter_map(|t| t.on.as_ref()).flat_map(Expr::conjuncts));
        }
        if self.fault == Fault::EqualityInsideOr {
            let ors: Vec<&Expr> = equalities
                .iter()
                .filter(|e| matches!(e, Expr::Bin(BinOp::Or, ..)))
                .flat_map(|e| e.children())
                .collect();
            equalities.extend(ors);
        }
        for e in equalities {
            let Some((a, b)) = equated(e) else { continue };
            if !self.exact(a, b) {
                continue;
            }
            match (col(a), col(b)) {
                (Some(x), Some(y)) => {
                    fd(vec![x.clone()], y.clone(), Deps::new());
                    fd(vec![y], x, Deps::new());
                }
                (Some(x), None) if is_fixed(b) => fd(vec![], x, Deps::new()),
                (None, Some(y)) if is_fixed(a) => fd(vec![], y, Deps::new()),
                _ => {}
            }
        }

        // For `exists`, the proofs take one of the matching rows for each row, and for `not exists` a row of NULLs
        let joined = self.q.tables.iter().take_while(|t| !t.is_test()).count();
        for t in joined..self.q.tables.len() {
            fd((0..joined).map(Attr::Row).collect(), Attr::Row(t), Deps::new());
        }
        for (t, table) in self.q.tables.iter().enumerate() {
            for c in 0..self.facts[t].cols.len() {
                fd(vec![Attr::Row(t)], Attr::Col(t, c), Deps::new());
            }
            let on = if self.is_left(t) { table.on.as_ref() } else { None };
            for (grain, deps) in &self.facts[t].grains {
                let key: Vec<Attr> = grain.iter().map(|c| Attr::Col(t, *c)).collect();
                let Some(on) = on else {
                    fd(key, Attr::Row(t), deps.clone());
                    continue;
                };
                // LEFT JOIN: a row without a match is all NULL. Use the grain only if this differs from real rows where it is NULL
                let set = |c: usize| {
                    on.conjuncts().iter().any(|e| match equated(e) {
                        // `is not distinct from` also matches NULL
                        Some(_) if !matches!(e, Expr::Bin(BinOp::Eq, ..)) && self.fault != Fault::SameMeansSet => false,
                        Some((a, b)) => *a == Expr::Col(t, c) || *b == Expr::Col(t, c),
                        None => false,
                    })
                };
                let not_null = grain.iter().find_map(|c| self.facts[t].cols[*c].not_null.clone());
                if grain.iter().any(|c| set(*c)) || self.fault == Fault::LeftGrainIgnoresNull {
                    fd(key, Attr::Row(t), deps.clone());
                } else if let Some(d) = not_null {
                    fd(key, Attr::Row(t), deps | &d);
                }
                // If equations bind the whole grain to left columns or constants, the left side determines the matching row
                let pinned = |c: usize| {
                    on.conjuncts().iter().any(|e| {
                        let Some((a, b)) = equated(e) else { return false };
                        let other = if *a == Expr::Col(t, c) {
                            b
                        } else if *b == Expr::Col(t, c) {
                            a
                        } else {
                            return false;
                        };
                        let outer = match other {
                            Expr::Col(u, _) => *u != t || self.fault == Fault::LeftRightToRight,
                            x => x.is_const(),
                        };
                        outer && self.exact(a, b)
                    })
                };
                let covered =
                    grain.iter().all(|c| pinned(*c)) || (self.fault == Fault::LeftPartialGrain && grain.iter().any(|c| pinned(*c)));
                if covered {
                    let mut from: Vec<Attr> = if self.fault == Fault::LeftOnlyEquatedColumns {
                        on.conjuncts()
                            .iter()
                            .filter(|e| matches!(e, Expr::Bin(BinOp::Eq, ..)))
                            .flat_map(|e| e.columns())
                            .map(|(u, c)| Attr::Col(u, c))
                            .collect()
                    } else {
                        on.columns().into_iter().map(|(u, c)| Attr::Col(u, c)).collect()
                    };
                    from.retain(|a| !matches!(a, Attr::Col(u, _) if *u == t));
                    fd(from, Attr::Row(t), deps.clone());
                }
            }
        }

        // If all referenced columns are determined, so is the calculated value
        let mut computed = |e: &Expr, to: Attr| {
            let cols = e.columns();
            let float = |(t, c): &(usize, usize)| self.p.rels[self.q.tables[*t].rel].cols[*c].ty == Type::Float;
            // Floating-point values that count as equal do not always give the same result (0 and -0)
            let counted = !e.windows().is_empty() && self.fault != Fault::RowNumberIgnoresTies;
            if !e.has_agg() && !counted && (matches!(e, Expr::Col(..)) || !cols.iter().any(float)) {
                fd(cols.into_iter().map(|(t, c)| Attr::Col(t, c)).collect(), to, Deps::new());
            }
        };
        for (i, k) in self.q.group_by.iter().enumerate() {
            computed(k, Attr::Key(i));
        }
        for (i, e) in self.q.items.iter().enumerate() {
            computed(e, Attr::Out(i));
        }
        for (i, partition) in self.partitions() {
            partition.iter().enumerate().for_each(|(k, x)| computed(x, Attr::Part(i, k)));
        }
        for (i, e) in self.q.items.iter().enumerate() {
            if let Some(((t, c), deps)) = self.original(e) {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Col(t, c),
                    deps,
                });
            }
            if let Some(k) = self.q.group_by.iter().position(|k| k == e) {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Key(k),
                    deps: Deps::new(),
                });
                fds.push(Fd {
                    from: vec![Attr::Key(k)],
                    to: Attr::Out(i),
                    deps: Deps::new(),
                });
            }
        }
        // Last, because some of them do not hold for all rows that are numbered
        let mut before_qualify = usize::MAX;
        self.window_fds(&mut fds, &mut before_qualify);
        self.before_qualify = before_qualify.min(fds.len());
        self.fds = Rc::new(fds);
    }

    pub(super) fn all(c: &Closure, want: impl IntoIterator<Item = Attr>) -> Option<Deps> {
        want.into_iter().try_fold(Deps::new(), |d, a| Some(&d | c.get(&a)?))
    }

    /// 4.1: whether a set of output columns determines the output row
    pub(super) fn grain(&self, cols: &[usize]) -> Option<Deps> {
        let q = self.q;
        if q.is_aggregate() && q.group_by.is_empty() {
            return Some(Deps::new()); // At most one row
        }
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if self.fault == Fault::AnyGroupKey && (0..q.group_by.len()).any(|k| c.contains_key(&Attr::Key(k))) {
            return Some(Deps::new());
        }
        if self.fault == Fault::AnyDistinctColumn && q.distinct {
            return Some(Deps::new());
        }
        let rows = if q.group_by.is_empty() {
            Prover::all(&c, (0..q.tables.len()).map(Attr::Row))
        } else {
            Prover::all(&c, (0..q.group_by.len()).map(Attr::Key))
        };
        let distinct = if q.distinct {
            Prover::all(&c, (0..q.items.len()).map(Attr::Out))
        } else {
            None
        };
        better(rows, distinct)
    }

    /// Whether a set of output columns determines all other output columns
    pub(super) fn decides_outputs(&self, cols: &[usize]) -> Option<Deps> {
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        Prover::all(&c, (0..self.q.items.len()).map(Attr::Out))
    }

    pub(super) fn grain_reasons(&self, cols: &[usize]) -> Vec<String> {
        let q = self.q;
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if !q.group_by.is_empty() {
            let missing: Vec<_> = (0..q.group_by.len())
                .filter(|k| !c.contains_key(&Attr::Key(*k)))
                .map(|k| self.p.show(q, &q.group_by[k]))
                .collect();
            return vec![format!(
                "the declared grain does not determine the GROUP BY keys: {}",
                missing.join(", ")
            )];
        }
        let mut out: Vec<String> = (0..q.tables.len())
            .filter(|t| !c.contains_key(&Attr::Row(*t)))
            .map(|t| {
                format!(
                    "the declared grain does not determine a single row of {} ({})",
                    self.label(t),
                    self.grain_text(t)
                )
            })
            .collect();
        for i in cols {
            if let Expr::Cast {
                from: Type::Text,
                to: Type::Int | Type::Decimal,
                ..
            } = &q.items[*i]
            {
                out.push(format!(
                    "`{}` can turn different texts, such as '7' and '007', into the same number",
                    self.p.show(q, &q.items[*i])
                ));
            }
        }
        for i in cols {
            if let e @ Expr::Func(..) = &q.items[*i] {
                out.push(format!("`{}` can give the same result for different values", self.p.show(q, e)));
            }
        }
        for i in cols {
            let e = &q.items[*i];
            let unit = match e {
                Expr::Cast { from: Type::Timestamp, .. } => "day",
                Expr::Trunc(unit, _) => unit.name(),
                _ => continue,
            };
            out.push(format!("`{}` is the same for everything in one {unit}", self.p.show(q, e)));
        }
        if let Some(Expr::Window(w)) = q.kept_number().map(|(e, _)| e)
            && matches!(w.func, WindowFunc::Rank { .. })
        {
            out.push("rows with the same order have the same rank, so QUALIFY can keep several. To keep one, use `row_number()`".into());
        }
        if q.distinct {
            out.push("there is a DISTINCT, but the grain does not determine the other output columns".into());
        }
        out
    }

    pub(super) fn grain_text(&self, t: usize) -> String {
        let rel = &self.p.rels[self.q.tables[t].rel];
        match self.facts[t].grains.first() {
            Some((g, _)) => format!(
                "the grain of `{}` is {}",
                rel.name,
                g.iter().map(|c| rel.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ")
            ),
            None => format!("the grain of `{}` is unknown or unproven", rel.name),
        }
    }
}

/// Grains that can be proven and have no unnecessary column (up to 3 columns)
pub fn grain_candidates(p: &Program, proof: &Proof, r: RelId) -> Vec<Vec<usize>> {
    let cx = Context::exact(p, &proof.facts);
    let union = union::Union::new(cx, r, &[]);
    let prover = p.rels[r].query().map(|q| Prover::new(cx, q));
    let proven = |cols: &[usize]| match (&union, &prover) {
        (Some(u), _) => u.grain(cols).is_ok(),
        (_, Some(p)) => p.grain(cols).is_some(),
        _ => false,
    };
    let n = p.rels[r].cols.len();
    let mut found: Vec<Vec<usize>> = vec![];
    let mut level: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    for _ in 0..3 {
        let mut next = vec![];
        for s in level {
            if found.iter().any(|f| f.iter().all(|i| s.contains(i))) {
                continue;
            }
            if proven(&s) {
                found.push(s);
            } else {
                next.extend((s.last().unwrap() + 1..n).map(|i| [s.clone(), vec![i]].concat()));
            }
            if found.len() + next.len() > 2000 {
                return found;
            }
        }
        level = next;
    }
    found
}
