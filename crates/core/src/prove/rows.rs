//! Proofs of contracts on single rows.
//!
//! Replaces output columns with their expressions, assumes each branch of `case` and `coalesce` in turn, and checks that the contract holds in all of them.
//!
//! In an aggregate query, one row stands for one group. Only what all rows of the group share may be assumed:
//! conditions on the GROUP BY keys and on the aggregates. Branches inside a key can differ within a group, so they are not followed.

use super::*;

/// The possible values of a condition
#[derive(Debug, Clone)]
pub(super) struct Truth {
    pub t: bool,
    pub f: bool,
    pub n: bool,
    pub deps: Deps,
}

impl Truth {
    fn unknown() -> Truth {
        Truth {
            t: true,
            f: true,
            n: true,
            deps: Deps::new(),
        }
    }
    fn only(v: Option<bool>, deps: Deps) -> Truth {
        Truth {
            t: v == Some(true),
            f: v == Some(false),
            n: v.is_none(),
            deps,
        }
    }
    /// Whether it is always true
    pub(super) fn certain(&self) -> bool {
        self.t && !self.f && !self.n
    }
    fn not(self) -> Truth {
        Truth {
            t: self.f,
            f: self.t,
            ..self
        }
    }
    fn and(self, o: Truth) -> Truth {
        Truth {
            t: self.t && o.t,
            f: self.f || o.f,
            n: (self.n && (o.n || o.t)) || (o.n && self.t),
            deps: &self.deps | &o.deps,
        }
    }
}

/// The limit on the number of cases
const MAX_CASES: usize = 256;

fn is_null(x: &Expr, negated: bool) -> Expr {
    Expr::IsNull(Box::new(x.clone()), negated)
}

fn compare(op: BinOp, a: &Expr, b: &Expr) -> Expr {
    Expr::Bin(op, Box::new(a.clone()), Box::new(b.clone()))
}

fn negate(op: BinOp) -> BinOp {
    match op {
        BinOp::Eq => BinOp::Ne,
        BinOp::Ne => BinOp::Eq,
        BinOp::Lt => BinOp::Ge,
        BinOp::Le => BinOp::Gt,
        BinOp::Gt => BinOp::Le,
        BinOp::Ge => BinOp::Lt,
        _ => unreachable!("comparisons only"),
    }
}

/// Whether it compares something with a fixed date or time, including today
fn about_fixed_time(e: &Expr) -> bool {
    matches!(e, Expr::Date(_) | Expr::Timestamp(_) | Expr::TimestampTz(_) | Expr::Today(_))
        || e.children().into_iter().any(about_fixed_time)
}

/// Puts the constant of a comparison on the right
fn canonical(e: &Expr) -> Expr {
    match e {
        Expr::Bin(op, a, b) if op.is_comparison() && a.is_const() && !b.is_const() => compare(op.flip(), b, a),
        e => e.clone(),
    }
}

/// One branch of `case` or `coalesce`
pub(super) struct Case {
    /// The conditions before it, which are not true
    not_true: Vec<Expr>,
    is_true: Option<Expr>,
    pub result: Expr,
}

pub(super) fn cases(branch: &Expr) -> Vec<Case> {
    match branch {
        Expr::Case(whens, els) => {
            let before = |n: usize| whens[..n].iter().map(|w| w.0.clone()).collect();
            let mut v: Vec<_> = whens
                .iter()
                .enumerate()
                .map(|(n, (c, v))| Case {
                    not_true: before(n),
                    is_true: Some(c.clone()),
                    result: v.clone(),
                })
                .collect();
            v.push(Case {
                not_true: before(whens.len()),
                is_true: None,
                result: els.as_deref().cloned().unwrap_or(Expr::Null),
            });
            v
        }
        Expr::Coalesce(l) => {
            let rest = match &l[1..] {
                [] => Expr::Null,
                [one] => one.clone(),
                more => Expr::Coalesce(more.to_vec()),
            };
            let when = |negated, result| Case {
                not_true: vec![],
                is_true: Some(is_null(&l[0], negated)),
                result,
            };
            vec![when(true, l[0].clone()), when(false, rest)]
        }
        _ => unreachable!("only expressions with branches"),
    }
}

impl<'a> Prover<'a> {
    /// Every assumption goes through this, before the facts that follow from it are stored. Returns false if it is not new.
    /// Without this check, the list would grow each time that the upstream contracts are applied again
    fn learn(&mut self, e: Expr, is_true: bool, deps: &Deps) -> bool {
        let known = |(x, is, d): &(Expr, bool, Deps)| *is == is_true && d.is_subset(deps) && *x == e;
        if self.truths.iter().any(known) {
            return false;
        }
        self.found = Found::default();
        self.truths.push((e, is_true, deps.clone()));
        true
    }

    /// `truth`, while `choosing`
    fn truth_to_choose(&mut self, e: &Expr) -> Truth {
        let found = std::mem::take(&mut self.found);
        self.choosing = true;
        let truth = self.truth(e);
        self.choosing = false;
        self.found = found;
        truth
    }

    fn know_not_null(&mut self, x: Expr, deps: &Deps) {
        let d = better(self.not_null.remove(&x), Some(deps.clone())).unwrap();
        self.not_null.insert(x, d);
    }

    fn know_range(&mut self, x: &Expr, op: BinOp, v: Dec, deps: &Deps) {
        let ty = self.ty(x);
        if matches!(ty, Some(Type::Int | Type::Decimal)) || (ty == Some(Type::Float) && linear::safe_in_float(v)) {
            let r = Range {
                deps: deps.clone(),
                ..Range::from_cmp(op, v, ty == Some(Type::Int))
            };
            self.ranges.push((x.clone(), r));
        }
    }

    /// `e` is true
    pub(super) fn assume(&mut self, e: &Expr, deps: &Deps) {
        let e = &canonical(e);
        match e {
            Expr::Bin(BinOp::And, a, b) => {
                self.assume(a, deps);
                self.assume(b, deps);
                return;
            }
            Expr::Not(x) => return self.assume_false(x, deps),
            _ => {}
        }
        if !self.learn(e.clone(), true, deps) {
            return;
        }
        for x in non_null_if_true(e) {
            self.know_not_null(x, deps);
        }
        match e {
            Expr::Col(..) => {
                self.values.insert(e.clone(), (Expr::Bool(true), deps.clone()));
            }
            Expr::IsNull(x, false) => {
                self.nulls.insert((**x).clone(), deps.clone());
            }
            Expr::Bin(op, x, c) if op.is_comparison() && c.is_const() => {
                if let Expr::Num { value, .. } = **c {
                    self.know_range(x, *op, value, deps);
                }
                if *op == BinOp::Eq && self.exact(x, c) {
                    self.values.insert((**x).clone(), ((**c).clone(), deps.clone()));
                }
            }
            // A form that allows NULL gives the range of values that are not NULL
            Expr::Bin(BinOp::Or, a, b) => {
                let (null, cmp) = if matches!(**a, Expr::IsNull(..)) { (a, b) } else { (b, a) };
                if let (Expr::IsNull(n, false), Expr::Bin(op, x, c)) = (&**null, &canonical(cmp))
                    && let Expr::Num { value, .. } = **c
                    && op.is_comparison()
                    && n == x
                {
                    self.know_range(x, *op, value, deps);
                }
            }
            Expr::Between(x, lo, hi, false) => {
                self.assume(&compare(BinOp::Ge, x, lo), deps);
                self.assume(&compare(BinOp::Le, x, hi), deps);
            }
            Expr::In(x, l, false) => {
                if let [one] = &l[..] {
                    return self.assume(&compare(BinOp::Eq, x, one), deps);
                }
                let v: Option<Vec<Dec>> = l
                    .iter()
                    .map(|i| if let Expr::Num { value, .. } = i { Some(*value) } else { None })
                    .collect();
                if let Some(v) = v {
                    self.know_range(x, BinOp::Ge, *v.iter().min().unwrap(), deps);
                    self.know_range(x, BinOp::Le, *v.iter().max().unwrap(), deps);
                }
            }
            Expr::In(x, l, true) => l.iter().for_each(|i| self.assume(&compare(BinOp::Ne, x, i), deps)),
            _ => {}
        }
    }

    /// `e` is false (not NULL)
    pub(super) fn assume_false(&mut self, e: &Expr, deps: &Deps) {
        let e = &canonical(e);
        self.learn(e.clone(), false, deps);
        match e {
            Expr::Not(x) => self.assume(x, deps),
            Expr::Bin(BinOp::Or, a, b) => {
                self.assume_false(a, deps);
                self.assume_false(b, deps);
            }
            Expr::Bin(op, a, b) if op.is_comparison() => self.assume(&compare(negate(*op), a, b), deps),
            Expr::IsNull(x, n) => self.assume(&is_null(x, !n), deps),
            Expr::In(x, l, n) => self.assume(&Expr::In(x.clone(), l.clone(), !n), deps),
            Expr::Between(x, a, b, true) => self.assume(&Expr::Between(x.clone(), a.clone(), b.clone(), false), deps),
            Expr::Col(..) => {
                self.values.insert(e.clone(), (Expr::Bool(false), deps.clone()));
                self.know_not_null(e.clone(), deps);
            }
            _ => {}
        }
    }

    /// `e` is not true (false or NULL)
    pub(super) fn assume_not_true(&mut self, e: &Expr, deps: &Deps) {
        self.learn(canonical(e), false, deps);
        if self.fault == Fault::CoverageIgnoresNull
            && let Some((x, _)) = values::listed(e)
        {
            self.know_not_null(x.clone(), deps);
        }
        if let Expr::Bin(BinOp::Or, a, b) = e {
            self.assume_not_true(a, deps);
            self.assume_not_true(b, deps);
        } else if let Some(d) = self.non_null(e) {
            // If it cannot be NULL, it is false
            self.assume_false(e, &(deps | &d));
        } else if self.fault == Fault::NotTrueMeansFalse {
            self.assume_false(e, deps);
        }
    }

    /// Uses facts learned later to get more out of earlier assumptions
    pub(super) fn settle(&mut self) {
        let not_true: Vec<_> = self.truths.iter().filter(|(_, is, _)| !is).cloned().collect();
        for (e, _, deps) in not_true {
            if let Some(d) = self.non_null(&e) {
                self.assume_false(&e, &(&deps | &d));
            }
        }
        if self.choosing {
            return self.apply_upstream();
        }
        self.apply_matches();
        // `A or B` is true, so where A is not true, B is true
        let ors: Vec<_> = self
            .truths
            .iter()
            .filter(|(e, is, _)| *is && matches!(e, Expr::Bin(BinOp::Or, ..)))
            .cloned()
            .collect();
        for (e, _, deps) in ors {
            let Expr::Bin(BinOp::Or, a, b) = &e else { continue };
            for (a, b) in [(a, b), (b, a)] {
                let truth = self.truth_to_choose(a);
                if !truth.t && !self.truths.iter().any(|(x, is, _)| *is && x == &**b) {
                    self.assume(b, &(&deps | &truth.deps));
                }
            }
        }
        self.apply_upstream();
    }

    /// Where a column of a table in a LEFT JOIN is not NULL, the join found a row. So its ON is true, and what is known about the table holds
    pub(super) fn apply_matches(&mut self) {
        let Some(matched) = self.matched.clone() else { return };
        for (t, table) in self.q.tables.iter().enumerate() {
            if table.join != Some(JoinKind::Left) || matched.contains_key(&t) {
                continue;
            }
            let of_t = |e: &Expr| strict(e).iter().any(|x| matches!(x, Expr::Col(u, _) if *u == t));
            // Fewer assumptions first, so that the result does not depend on the order of the map
            let found = self.not_null.iter().filter(|(e, _)| of_t(e)).map(|(_, d)| d);
            let found = found.min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b))).cloned();
            let found = found.or_else(|| (self.fault == Fault::LeftAlwaysMatches).then(Deps::new));
            let Some(deps) = found else { continue };
            self.matched.iter_mut().for_each(|m| _ = m.insert(t, deps.clone()));
            self.found = Found::default();
            for c in table.on.iter().flat_map(Expr::conjuncts) {
                self.assume(c, &deps);
            }
            for (c, col) in self.facts[t].cols.iter().enumerate() {
                if let Some(d) = &col.not_null {
                    self.know_not_null(Expr::Col(t, c), &(&deps | d));
                }
            }
        }
    }

    /// Applies upstream contracts on single rows to the rows of the referenced tables
    pub(super) fn apply_upstream(&mut self) {
        for t in 0..self.facts.len() {
            // A row without a match in a LEFT JOIN is all NULL and may not satisfy the upstream contracts
            if !self.is_left(t) || self.fault == Fault::LeftKeepsRowContracts {
                self.apply_facts(t, &Deps::new());
            } else if let Some(deps) = self.matched.as_ref().and_then(|m| m.get(&t)).cloned() {
                self.apply_facts(t, &deps);
            }
        }
    }

    /// Applies the upstream contracts on single rows to the row of table `t`, which must be a real one. `real` is what this depends on
    pub(super) fn apply_facts(&mut self, t: usize, real: &Deps) {
        let here = |e: &Expr| e.replace(&|x| if let Expr::Col(_, c) = x { Some(Expr::Col(t, *c)) } else { None });
        for (when, then, deps) in &self.facts[t].rows {
            let mut deps = deps | real;
            if let Some(a) = when {
                if self.choosing {
                    continue;
                }
                let truth = self.truth_to_choose(&here(a));
                if !truth.certain() {
                    continue;
                }
                deps.extend(truth.deps);
            }
            self.assume(&here(then), &deps);
        }
    }

    fn known_null(&self, e: &Expr) -> Option<Deps> {
        match e {
            Expr::Null => return Some(Deps::new()),
            // A constant that cannot be converted
            Expr::Cast { x, to, .. } if !self.nulls.contains_key(e) => {
                let (v, d) = self.value(x)?;
                return convert_constant(&v, *to).is_none().then_some(d);
            }
            _ => {}
        }
        self.nulls.get(e).cloned()
    }

    /// Whether it is NULL in every row, also because one of its operands is
    pub(super) fn always_null(&self, e: &Expr) -> Option<Deps> {
        if self.fault == Fault::LeftIsNull && matches!(e, Expr::Col(t, _) if self.is_left(*t)) {
            return Some(Deps::new());
        }
        // Fewer assumptions first, so that the result does not depend on the order of the set
        strict(e)
            .iter()
            .filter_map(|x| self.known_null(x))
            .min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
    }

    fn value(&self, e: &Expr) -> Option<(Expr, Deps)> {
        if e.is_const() {
            return Some((e.clone(), Deps::new()));
        }
        if let Expr::Cast { x, to, .. } = e
            && let Some((v, d)) = self.value(x)
        {
            return Some((convert_constant(&v, *to)?, d));
        }
        self.values.get(e).cloned()
    }

    fn compare_truth(&self, op: BinOp, a: &Expr, b: &Expr) -> Truth {
        if let Some(d) = self.known_null(a).or_else(|| self.known_null(b)) {
            return Truth::only(None, d);
        }
        if let (Some((x, d)), Some((y, e))) = (self.value(a), self.value(b)) {
            return Truth::only(compare_constants(op, &x, &y), &d | &e);
        }
        let mut out = Truth::unknown();
        if let Expr::Num { value, .. } = b
            && (self.is_exact(a) || (self.ty(a) == Some(Type::Float) && linear::safe_in_float(*value)))
        {
            let r = self.range(a);
            let implied = |op: BinOp| match op {
                BinOp::Ne => r.implies(BinOp::Lt, *value) || r.implies(BinOp::Gt, *value),
                op => r.implies(op, *value),
            };
            if implied(op) {
                out.f = false;
                out.deps.extend(r.deps.iter().copied());
            }
            if implied(negate(op)) {
                out.t = false;
                out.deps.extend(r.deps.iter().copied());
            }
        }
        for (always, never) in [
            (
                out.f.then(|| self.always(op, a, b)).flatten(),
                out.t.then(|| self.always(negate(op), a, b)).flatten(),
            ),
            self.compare_times(op, a, b),
        ] {
            if let Some(d) = always {
                out.f = false;
                out.deps.extend(d);
            }
            if let Some(d) = never {
                out.t = false;
                out.deps.extend(d);
            }
        }
        out
    }

    /// Whether `A or B` is true because B is true wherever A is not
    fn either(&self, e: &Expr) -> Option<Deps> {
        let Expr::Bin(BinOp::Or, a, b) = e else { return None };
        [(a, b), (b, a)].into_iter().find_map(|(a, b)| {
            let mut p = self.clone();
            p.assume_not_true(a, &Deps::new());
            p.settle();
            p.settle();
            let truth = p.truth(b);
            truth.certain().then_some(truth.deps)
        })
    }

    /// What a `case` or `coalesce` is in this row, if it is known which branch it takes
    pub(super) fn taken(&self, e: &Expr) -> Option<(Expr, Deps)> {
        let mut deps = Deps::new();
        match e {
            Expr::Case(whens, els) => {
                for (c, v) in whens {
                    let truth = self.truth(c);
                    deps.extend(truth.deps.iter().copied());
                    if truth.certain() {
                        return Some((v.clone(), deps));
                    }
                    if truth.t {
                        return None;
                    }
                }
                Some((els.as_deref().cloned().unwrap_or(Expr::Null), deps))
            }
            Expr::Coalesce(l) => Some((l[0].clone(), self.non_null(&l[0])?)),
            _ => Some((e.clone(), deps)),
        }
    }

    /// The possible values of a condition. Allows more values if they are not known
    pub(super) fn truth(&self, e: &Expr) -> Truth {
        let e = &canonical(e);
        if let Some(t) = self.found.truth.borrow().get(e) {
            return t.clone();
        }
        let t = self.find_truth(e);
        self.found.truth.borrow_mut().insert(e.clone(), t.clone());
        t
    }

    fn find_truth(&self, e: &Expr) -> Truth {
        if !self.work.step() {
            return Truth::unknown();
        }
        let any = |op: BinOp, x: &Expr, l: &[Expr]| {
            l.iter()
                .map(|i| self.truth(&compare(op, x, i)).not())
                .reduce(Truth::and)
                .expect("at least one")
                .not()
        };
        let mut out = match e {
            Expr::Bool(b) => Truth::only(Some(*b), Deps::new()),
            Expr::Null => Truth::only(None, Deps::new()),
            Expr::Not(x) => self.truth(x).not(),
            Expr::Bin(BinOp::And, a, b) => self.truth(a).and(self.truth(b)),
            Expr::Bin(BinOp::Or, a, b) => self.truth(a).not().and(self.truth(b).not()).not(),
            Expr::Bin(op, a, b) if op.is_comparison() => self.compare_truth(*op, a, b),
            Expr::IsNull(x, negated) => {
                let r = if let Some(d) = self.non_null(x) {
                    Truth::only(Some(false), d)
                } else if let Some(d) = self.known_null(x) {
                    Truth::only(Some(true), d)
                } else {
                    Truth {
                        n: false,
                        ..Truth::unknown()
                    }
                };
                if *negated { r.not() } else { r }
            }
            Expr::In(x, l, negated) => {
                let r = any(BinOp::Eq, x, l);
                if *negated { r.not() } else { r }
            }
            Expr::Between(x, a, b, negated) => {
                let r = self.truth(&compare(BinOp::Ge, x, a)).and(self.truth(&compare(BinOp::Le, x, b)));
                if *negated { r.not() } else { r }
            }
            e => match self.value(e) {
                Some((Expr::Bool(b), d)) => Truth::only(Some(b), d),
                _ => Truth::unknown(),
            },
        };
        if let Expr::Bin(BinOp::Or, a, b) = e
            && !out.certain()
            && let (Expr::IsNull(x, false), then) | (then, Expr::IsNull(x, false)) = (&**a, &**b)
        {
            // It is enough that the other part is true where this one is not NULL
            let mut p = self.clone();
            p.assume(&is_null(x, true), &Deps::new());
            let truth = p.truth(then);
            if truth.certain() {
                out = truth;
            }
        }
        self.truth_by_values(e, &mut out);
        for (x, is_true, deps) in &self.truths {
            if x == e {
                if *is_true && (out.f || out.n) {
                    out.f = false;
                    out.n = false;
                    out.deps.extend(deps.iter().copied());
                } else if !is_true && out.t {
                    out.t = false;
                    out.deps.extend(deps.iter().copied());
                }
            }
        }
        if out.n
            && let Some(d) = self.non_null(e)
        {
            out.n = false;
            out.deps.extend(d);
        }
        out
    }

    /// The possible results of a `case`, and what is known in each branch. None is the NULL of a missing else
    pub(super) fn reachable<'e>(
        &self,
        whens: &'e [(Expr, Expr)],
        els: &'e Option<Box<Expr>>,
    ) -> (Vec<(Option<&'e Expr>, Prover<'a>)>, Deps) {
        let mut out = vec![];
        let mut deps = Deps::new();
        let mut rest = self.clone();
        for (c, v) in whens {
            let truth = rest.truth(c);
            let certain = truth.certain();
            if truth.t {
                let mut here = rest.clone();
                here.assume(c, &Deps::new());
                out.push((Some(v), here));
            }
            if !truth.t || certain {
                deps.extend(truth.deps);
            }
            if certain {
                return (out, deps);
            }
            rest.assume_not_true(c, &Deps::new());
        }
        out.push((els.as_deref(), rest));
        (out, deps)
    }

    /// The subexpressions with branches that may be split into cases
    fn branching(&self, e: &Expr) -> Option<Expr> {
        if self.q.group_by.contains(e) && self.fault != Fault::SplitsGroupKeys {
            return None;
        }
        match e {
            Expr::Agg(..) | Expr::StringAgg(_) | Expr::Window(_) => None,
            // If a branch of a floating-point expression is decimal, replacing the expression with it would change the comparison (no rounding)
            Expr::Case(..) | Expr::Coalesce(_) if self.ty(e) != Some(Type::Float) => Some(e.clone()),
            e => e.children().into_iter().find_map(|c| self.branching(c)),
        }
    }

    /// Whether `target` (not NULL / the comparison holds) holds for every row where `when` is true
    pub(super) fn row_claim(&self, when: Option<&Expr>, target: &ClaimKind) -> Result<Deps, Vec<String>> {
        let item = |e: &Expr| {
            e.replace(&|x| {
                if let Expr::Col(_, c) = x {
                    Some(self.q.items[*c].clone())
                } else {
                    None
                }
            })
        };
        let value = match target {
            ClaimKind::NotNull(i)
            | ClaimKind::IsNull(i)
            | ClaimKind::Cmp(i, ..)
            | ClaimKind::NullOr(i, ..)
            | ClaimKind::OneOf { col: i, .. } => self.q.items[*i].clone(),
            ClaimKind::Row(e) => item(e),
            _ => unreachable!("not a contract on single rows"),
        };
        let mut budget = MAX_CASES;
        self.split(when.map(item), value, target, &mut vec![], &mut budget)
    }

    /// What is known in one branch, or why it is never reached
    pub(super) fn enter(&self, case: &Case) -> Result<Prover<'a>, Deps> {
        let mut p = self.clone();
        for c in &case.not_true {
            let truth = p.truth(c);
            if truth.certain() {
                // If an earlier condition is always true, this branch is never reached
                return Err(truth.deps);
            }
            p.assume_not_true(c, &Deps::new());
        }
        if let Some(c) = &case.is_true {
            let truth = p.truth(c);
            if !truth.t {
                return Err(truth.deps);
            }
            p.assume(c, &Deps::new());
        }
        p.settle();
        Ok(p)
    }

    fn split(
        &self,
        when: Option<Expr>,
        value: Expr,
        target: &ClaimKind,
        path: &mut Vec<String>,
        budget: &mut usize,
    ) -> Result<Deps, Vec<String>> {
        let Some(branch) = when.as_ref().and_then(|a| self.branching(a)).or_else(|| self.branching(&value)) else {
            if *budget == 0 {
                return Err(vec![format!(
                    "case and coalesce give too many cases to check (the limit is {MAX_CASES})"
                )]);
            }
            *budget -= 1;
            return self.leaf(when, &value, target, path);
        };
        let mut deps = Deps::new();
        for (n, case) in cases(&branch).into_iter().enumerate() {
            if n > 0 && self.fault == Fault::FirstBranchOnly {
                break;
            }
            let p = match self.enter(&case) {
                Ok(p) => p,
                Err(d) => {
                    deps.extend(d);
                    continue;
                }
            };
            let Case { not_true, is_true, result } = case;
            let label = match &is_true {
                Some(c) => format!("when `{}`", self.p.show(self.q, c)),
                None => match &not_true[..] {
                    [one] => format!("when `{}` is not true", self.p.show(self.q, one)),
                    all => {
                        let all: Vec<_> = all.iter().map(|c| format!("`{}`", self.p.show(self.q, c))).collect();
                        format!("when none of {} is true", all.join(", "))
                    }
                },
            };
            let put = |e: &Expr| e.replace_here(&|x| (*x == branch).then(|| result.clone()));
            // Do not repeat the explanation when several case expressions have the same condition
            let repeated = path.contains(&label);
            if !repeated {
                path.push(label);
            }
            deps.extend(p.split(when.as_ref().map(put), put(&value), target, path, budget)?);
            if !repeated {
                path.pop();
            }
        }
        Ok(deps)
    }

    fn leaf(&self, when: Option<Expr>, value: &Expr, target: &ClaimKind, path: &[String]) -> Result<Deps, Vec<String>> {
        let mut p = self.clone();
        let mut path = path.to_vec();
        if let Some(a) = &when {
            let truth = p.truth(a);
            if !truth.t {
                return Ok(truth.deps); // The left condition is never true, so nothing needs to hold
            }
            p.assume(a, &Deps::new());
            p.settle();
            p.settle();
            if !truth.certain() {
                path.push(format!("when `{}`", self.p.show(self.q, a)));
            }
        }
        let show = self.p.show(self.q, value);
        let place = if path.is_empty() {
            String::new()
        } else {
            format!("{}, ", path.join(", "))
        };
        let not_null = || {
            p.non_null(value).ok_or_else(|| {
                let what = if *value == Expr::Null {
                    "the result is NULL".into()
                } else {
                    format!("`{show}` can be NULL{}", p.null_hint(value))
                };
                vec![format!("{place}{what}")]
            })
        };
        let range = |i: usize, op: BinOp, v: Dec| {
            let r = p.range(value);
            let float = p.ty(&p.q.items[i]) == Some(Type::Float);
            // An exact number in a branch is converted to floating point
            let r = if float && p.ty(value) != Some(Type::Float) {
                r.in_float()
            } else {
                r
            };
            if r.implies(op, v) && (!float || linear::safe_in_float(v)) {
                return Ok(r.deps);
            }
            let bound = Expr::Num {
                value: v,
                decimal: !v.is_int(),
            };
            if let Some(d) = p.is_exact(value).then(|| p.always(op, value, &bound)).flatten()
                && !float
            {
                return Ok(d);
            }
            Err(vec![if float {
                format!(
                    "{place}`{show}` is not known to be {} {v}. For the results of division and avg, sqpt proves only the bounds 0, 1 and -1, because of rounding errors",
                    op.sql()
                )
            } else {
                format!("{place}the known range of `{show}` is {}", range_text(&r))
            }])
        };
        match target {
            ClaimKind::NotNull(_) => not_null(),
            ClaimKind::IsNull(_) => p
                .always_null(value)
                .ok_or_else(|| vec![format!("{place}`{show}` can have a value that is not NULL")]),
            ClaimKind::NullOr(i, op, v) => p.always_null(value).map_or_else(|| range(*i, *op, *v), Ok),
            ClaimKind::Cmp(i, op, v) => {
                let r = range(*i, *op, *v)?;
                if self.fault == Fault::ComparisonIgnoresNull {
                    return Ok(r);
                }
                let n = not_null().map_err(|mut why| {
                    why.push("NULL (not set) violates a comparison contract. To allow it, write `column is null or column >= 0`".into());
                    why
                })?;
                Ok(&r | &n)
            }
            ClaimKind::OneOf { values, null, .. } => {
                if *null && let Some(d) = p.always_null(value) {
                    return Ok(d);
                }
                let Some((possible, d)) = p.domain(value) else {
                    return Err(vec![format!("{place}the possible values of `{show}` are not known")]);
                };
                let extra: Vec<_> = possible
                    .iter()
                    .filter(|v| !values.iter().any(|w| values::same(v, w)))
                    .map(|v| p.p.show(p.q, v))
                    .collect();
                if !extra.is_empty() {
                    return Err(vec![format!("{place}`{show}` can be {}", extra.join(", "))]);
                }
                if *null || self.fault == Fault::ComparisonIgnoresNull {
                    return Ok(d);
                }
                let n = not_null().map_err(|mut why| {
                    why.push(
                        "NULL (not set) also violates a contract that lists values. To allow it, write `column is null or column in (...)`"
                            .into(),
                    );
                    why
                })?;
                Ok(&d | &n)
            }
            ClaimKind::Row(_) => {
                p.settle();
                p.settle();
                let truth = p.truth(value);
                if truth.certain() {
                    return Ok(truth.deps);
                }
                if let Some(d) = p.either(value) {
                    return Ok(d);
                }
                let compared = match value {
                    Expr::Bin(op, ..) => op.is_comparison(),
                    Expr::Between(..) | Expr::In(..) => true,
                    _ => false,
                };
                let null = value.children().into_iter().find(|x| compared && p.non_null(x).is_none());
                Err(vec![match null {
                    Some(x) if !truth.f => format!("{place}`{}` can be NULL{}", p.p.show(p.q, x), p.null_hint(x)),
                    _ if about_fixed_time(value) => format!("{place}the conditions of the query do not limit it to `{show}`"),
                    _ => format!("{place}`{show}` is not known to be true in every row"),
                }])
            }
            _ => unreachable!("checked in row_claim"),
        }
    }
}
