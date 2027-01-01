//! Proofs that compare columns with each other, such as `paid <= total` and `paid + other = total`.
//!
//! The difference of the two sides is a sum of terms, and the comparison holds if that sum is at least 0.
//! In an aggregate query, sums and counts of the same rows are one sum of what each row adds to them,
//! so it is enough that no single row adds something negative.

use super::*;

/// Numbers times expressions, to be added up
type Terms = Vec<(Dec, Expr)>;

/// The limit on the number of cases for one row
const MAX_ROW_CASES: usize = 64;

/// How many known comparisons can be combined
const MAX_STEPS: usize = 3;

/// The limit on the number of combinations to try for one comparison
const MAX_TRIES: usize = 100;

/// The limit on the number of terms after multiplying out
const MAX_PRODUCTS: usize = 32;

/// The largest integer below which every integer is a floating-point value
const MAX_FLOAT_INT: i64 = 1 << 53;

/// Terms in which no expression appears twice, plus a constant
#[derive(Debug, Clone)]
struct Linear {
    atoms: Vec<(Expr, Dec)>,
    constant: Dec,
}

impl Linear {
    fn add(&mut self, times: Dec, e: &Expr) -> Option<()> {
        match self.atoms.iter().position(|(x, _)| x == e) {
            Some(i) => {
                self.atoms[i].1 = self.atoms[i].1.add(times)?;
                if self.atoms[i].1 == Dec::ZERO {
                    self.atoms.remove(i);
                }
            }
            None if times == Dec::ZERO => {}
            None => self.atoms.push((e.clone(), times)),
        }
        Some(())
    }

    fn plus(&self, times: Dec, o: &Linear) -> Option<Linear> {
        let mut out = self.clone();
        out.constant = out.constant.add(times.mul(o.constant)?)?;
        for (e, n) in &o.atoms {
            out.add(times.mul(*n)?, e)?;
        }
        Some(out)
    }
}

/// A sum that is known to be at least 0, or more than 0
struct Known {
    sum: Linear,
    strict: bool,
    deps: Deps,
}

/// The same order for the same factors. Which one does not matter
fn in_order(mut factors: Vec<Expr>) -> Vec<Expr> {
    if factors.len() > 1 {
        factors.sort_by_cached_key(|e| format!("{e:?}"));
    }
    factors
}

/// The factors multiplied with each other. None if there are none
fn product(factors: Vec<Expr>) -> Option<Expr> {
    factors.into_iter().reduce(|a, b| Expr::Bin(BinOp::Mul, Box::new(a), Box::new(b)))
}

/// Whether finding its range, or whether it is NULL, needs a comparison: for the conditions of a `case`, and whether a divisor is 0
fn needs_comparison(e: &Expr) -> bool {
    matches!(e, Expr::Case(..) | Expr::Bin(BinOp::Div, ..)) || e.children().into_iter().any(needs_comparison)
}

/// Whether comparing a floating-point value with this number has no surprises from rounding
pub(super) fn safe_in_float(v: Dec) -> bool {
    v.is_int() && v <= Dec::int(MAX_FLOAT_INT) && v >= Dec::int(-MAX_FLOAT_INT)
}

/// Whether `x known y` being true means that `x op y` is true
fn follows(known: BinOp, op: BinOp) -> bool {
    known == op
        || matches!(
            (known, op),
            (BinOp::Eq, BinOp::Le | BinOp::Ge) | (BinOp::Lt, BinOp::Le | BinOp::Ne) | (BinOp::Gt, BinOp::Ge | BinOp::Ne)
        )
}

impl<'a> Prover<'a> {
    pub(super) fn is_exact(&self, e: &Expr) -> bool {
        matches!(self.ty(e), Some(Type::Int | Type::Decimal))
    }

    /// Whether `a op b` is always true when neither side is NULL
    pub(super) fn always(&self, op: BinOp, a: &Expr, b: &Expr) -> Option<Deps> {
        let float = [a, b].iter().any(|x| self.ty(x) == Some(Type::Float));
        if a == b && !float && matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge) {
            return Some(Deps::new());
        }
        let said = self
            .said(&[a, b])
            .into_iter()
            .filter(|(known, x, y, _)| (*x == a && *y == b && follows(*known, op)) || (*x == b && *y == a && follows(known.flip(), op)));
        if let Some(d) = said.map(|(.., d)| d).min_by_key(Deps::len) {
            return Some(d);
        }
        match op {
            BinOp::Eq => Some(&self.always(BinOp::Le, a, b)? | &self.always(BinOp::Le, b, a)?),
            BinOp::Ne => better(self.always(BinOp::Lt, a, b), self.always(BinOp::Lt, b, a)),
            BinOp::Ge | BinOp::Gt => self.always(op.flip(), b, a),
            BinOp::Le | BinOp::Lt if self.is_exact(a) && self.is_exact(b) => self
                .at_least_zero(&[(Dec::ONE, b.clone()), (Dec::int(-1), a.clone())], op == BinOp::Lt)
                .or_else(|| self.min_and_max(op, a, b))
                .or_else(|| self.greatest_or_least(op, a, b)),
            BinOp::Le | BinOp::Lt if !float => self.min_and_max(op, a, b).or_else(|| self.greatest_or_least(op, a, b)),
            _ => None,
        }
    }

    /// The comparisons that are known to be true in rows where the expressions in `set` are not NULL.
    /// In such a row, `x is null or x >= y` says the same as `x >= y`
    fn said(&self, set: &[&Expr]) -> Vec<(BinOp, &Expr, &Expr, Deps)> {
        let mut out = vec![];
        for (mut e, _, deps) in self.truths.iter().map(|(e, is, d)| (e, is, d)).filter(|(_, is, _)| **is) {
            let mut deps = deps.clone();
            while let Expr::Bin(BinOp::Or, l, r) = e {
                let (column, rest) = match (&**l, &**r) {
                    (Expr::IsNull(x, false), rest) | (rest, Expr::IsNull(x, false)) => (&**x, rest),
                    _ => break,
                };
                if !set.iter().any(|x| strict(x).contains(column)) {
                    let known = matches!(column, Expr::Col(..)).then(|| self.non_null(column)).flatten();
                    let Some(d) = known else { break };
                    deps.extend(d);
                }
                e = rest;
            }
            if let Expr::Bin(op, a, b) = e
                && op.is_comparison()
            {
                out.push((*op, &**a, &**b, deps));
            }
        }
        out
    }

    /// `min(x) <= max(y)` and so on, from what holds in each row
    fn min_and_max(&self, op: BinOp, a: &Expr, b: &Expr) -> Option<Deps> {
        let (Expr::Agg(f, _, Some(x)), Expr::Agg(g, _, Some(y))) = (a, b) else {
            return None;
        };
        let ordered = match (f, g) {
            (AggFunc::Max, AggFunc::Min) => self.fault == Fault::MaxBelowMin,
            (AggFunc::Min | AggFunc::Max, AggFunc::Min | AggFunc::Max) => true,
            _ => false,
        };
        if !ordered || self.one_row {
            return None;
        }
        if x == y {
            return (op == BinOp::Le).then(Deps::new);
        }
        // Must be true and not NULL in every row, so the row with the smallest `y`, or the largest `x`, has the other value too
        let truth = self.for_one_row().truth(&Expr::Bin(op, x.clone(), y.clone()));
        truth.certain().then_some(truth.deps)
    }

    /// In an aggregate query, what is known about each row of the group
    fn for_one_row(&self) -> Prover<'a> {
        Prover {
            one_row: true,
            ..self.clone()
        }
    }

    /// Whether the sum is always at least 0 (`strict`: more than 0) when no part of it is NULL
    fn at_least_zero(&self, terms: &[(Dec, Expr)], strict: bool) -> Option<Deps> {
        let strict = strict && self.fault != Fault::LessMeansAtMost;
        let sum = self.linear(terms)?;
        self.at_least_zero_by_comparisons(&sum, strict)
            .or_else(|| self.by_row(&sum, strict))
    }

    fn linear(&self, terms: &[(Dec, Expr)]) -> Option<Linear> {
        let mut out = Linear {
            atoms: vec![],
            constant: Dec::ZERO,
        };
        for (n, e) in terms {
            self.collect(*n, e, &mut out)?;
        }
        Some(out)
    }

    fn collect(&self, times: Dec, e: &Expr, out: &mut Linear) -> Option<()> {
        match e {
            Expr::Num { value, .. } => out.constant = out.constant.add(times.mul(*value)?)?,
            Expr::Neg(x) => self.collect(times.neg()?, x, out)?,
            Expr::Bin(BinOp::Add, a, b) => {
                self.collect(times, a, out)?;
                self.collect(times, b, out)?;
            }
            Expr::Bin(BinOp::Sub, a, b) => {
                self.collect(times, a, out)?;
                self.collect(times.neg()?, b, out)?;
            }
            Expr::Bin(BinOp::Mul, a, b) if self.multiplies_exactly(a, b) => match (&**a, &**b) {
                (Expr::Num { value, .. }, x) | (x, Expr::Num { value, .. }) => self.collect(times.mul(*value)?, x, out)?,
                _ => out.add(times, e)?,
            },
            Expr::Cast { x, from: Type::Int, .. } if self.is_exact(e) => self.collect(times, x, out)?,
            e => out.add(times, e)?,
        }
        Some(())
    }

    /// The database may round the product of two decimals
    fn multiplies_exactly(&self, a: &Expr, b: &Expr) -> bool {
        self.product_scale.is_none() || self.ty(a) != Some(Type::Decimal) || self.ty(b) != Some(Type::Decimal)
    }

    /// The factors of a product, in an order that does not depend on how it is written
    fn factors(&self, e: &Expr) -> Vec<Expr> {
        match e {
            Expr::Bin(BinOp::Mul, a, b) if self.multiplies_exactly(a, b) => {
                let mut all = self.factors(a);
                all.extend(self.factors(b));
                in_order(all)
            }
            e => vec![e.clone()],
        }
    }

    /// Multiplies out, so that `a * (1 - b)` becomes `a - a * b`. None if there are too many terms
    fn multiply_out(&self, sum: &Linear) -> Option<Linear> {
        let mut out = Linear {
            atoms: vec![],
            constant: sum.constant,
        };
        for (e, n) in &sum.atoms {
            for (times, factors) in self.products(e)? {
                let times = times.mul(*n)?;
                match product(factors) {
                    Some(e) => out.add(times, &e)?,
                    None => out.constant = out.constant.add(times)?,
                }
            }
        }
        Some(out)
    }

    /// Numbers times factors, to be added up
    fn products(&self, e: &Expr) -> Option<Vec<(Dec, Vec<Expr>)>> {
        let negate = |l: Vec<(Dec, Vec<Expr>)>| l.into_iter().map(|(n, f)| Some((n.neg()?, f))).collect::<Option<Vec<_>>>();
        let out = match e {
            Expr::Num { value, .. } => vec![(*value, vec![])],
            Expr::Neg(x) => negate(self.products(x)?)?,
            Expr::Bin(op @ (BinOp::Add | BinOp::Sub), a, b) => {
                let mut all = self.products(a)?;
                let more = self.products(b)?;
                all.extend(if *op == BinOp::Sub { negate(more)? } else { more });
                all
            }
            Expr::Bin(BinOp::Mul, a, b) if self.multiplies_exactly(a, b) => {
                let (left, right) = (self.products(a)?, self.products(b)?);
                if left.len() * right.len() > MAX_PRODUCTS {
                    return None;
                }
                let mut all = vec![];
                for (n, f) in &left {
                    for (m, g) in &right {
                        all.push((n.mul(*m)?, in_order([&f[..], &g[..]].concat())));
                    }
                }
                all
            }
            Expr::Cast { x, from: Type::Int, .. } if self.is_exact(e) => self.products(x)?,
            e => vec![(Dec::ONE, vec![e.clone()])],
        };
        (out.len() <= MAX_PRODUCTS).then_some(out)
    }

    /// What the ranges of the factors say about the products in the sum.
    /// If `x >= a` and `y <= b`, then `(x - a) * (b - y)` is at least 0, and so on for the other bounds
    fn about_products(&self, sum: &Linear) -> Vec<Known> {
        let mut out = vec![];
        for (e, _) in &sum.atoms {
            let factors = self.factors(e);
            if factors.len() < 2 {
                continue;
            }
            // With two factors, both ways to split it are the same
            for i in 0..if factors.len() == 2 { 1 } else { factors.len() } {
                let mut others = factors.clone();
                let x = others.remove(i);
                let Some(y) = product(others) else { continue };
                let (r, s) = (self.range(&x), self.range(&y));
                let deps = &r.deps | &s.deps;
                let (one, minus) = (Dec::ONE, Dec::int(-1));
                // Without a lower bound, the sign is not known
                let lowest = (self.fault == Fault::ProductIgnoresSign).then_some((Dec::ZERO, false));
                for (side, a) in [(one, r.lo.or(lowest)), (minus, r.hi)] {
                    for (other, b) in [(one, s.lo.or(lowest)), (minus, s.hi)] {
                        let (Some((a, a_open)), Some((b, b_open))) = (a, b) else { continue };
                        let sign = if side == other { one } else { minus };
                        let known = || {
                            let mut sum = Linear {
                                atoms: vec![],
                                constant: sign.mul(a.mul(b)?)?,
                            };
                            sum.add(sign, e)?;
                            sum.add(sign.mul(a)?.neg()?, &y)?;
                            sum.add(sign.mul(b)?.neg()?, &x)?;
                            Some(Known {
                                sum,
                                strict: a_open && b_open,
                                deps: deps.clone(),
                            })
                        };
                        out.extend(known());
                    }
                }
            }
        }
        out
    }

    /// The comparisons that are known to be true when no part of `sum` is NULL. Not those with a `case` or a division:
    /// finding the range would compare again, which would never end
    fn comparisons(&self, sum: &Linear) -> Vec<Known> {
        let mut out: Vec<Known> = vec![];
        let set: Vec<&Expr> = sum.atoms.iter().map(|(e, _)| e).collect();
        let mut said = self.said(&set);
        let beyond = set.iter().filter_map(|e| {
            let (x, more, deps) = self.beyond_current(e)?;
            let (x, d) = self.taken(x)?;
            Some((*e, x, more, &deps | &d))
        });
        let beyond: Vec<_> = beyond.collect();
        for (e, x, more, deps) in &beyond {
            // Where the value of the current row is NULL, nothing is known
            let known = match self.non_null(x) {
                Some(d) => d,
                None if set.iter().any(|y| strict(y).contains(x)) => Deps::new(),
                None => continue,
            };
            said.push((if *more { BinOp::Ge } else { BinOp::Le }, e, x, deps | &known));
        }
        for (op, a, b, deps) in said {
            // Already in the ranges
            if matches!((a, b), (Expr::Col(..) | Expr::Agg(..), Expr::Num { .. })) {
                continue;
            }
            // The argument of a function with `over` has no such function in it, so finding its range comes to an end
            let total = beyond.iter().any(|(e, ..)| *e == a);
            if !self.is_exact(a) || !self.is_exact(b) || (!total && needs_comparison(a)) || needs_comparison(b) {
                continue;
            }
            let mut push = |large: &Expr, small: &Expr, mut strict: bool| {
                let Some(mut sum) = self.linear(&[(Dec::ONE, large.clone()), (Dec::int(-1), small.clone())]) else {
                    return;
                };
                // For integers, more than 0 is at least 1
                let whole = sum.constant.is_int() && sum.atoms.iter().all(|(x, n)| n.is_int() && self.ty(x) == Some(Type::Int));
                if strict
                    && whole
                    && let Some(less) = sum.constant.sub(Dec::ONE)
                {
                    sum.constant = less;
                    strict = false;
                }
                if out
                    .iter()
                    .any(|k| k.sum.atoms == sum.atoms && k.sum.constant == sum.constant && k.strict == strict)
                {
                    return;
                }
                out.push(Known {
                    sum,
                    strict,
                    deps: deps.clone(),
                });
            };
            match op {
                BinOp::Eq => {
                    push(a, b, false);
                    push(b, a, false);
                }
                BinOp::Le | BinOp::Lt => push(b, a, op == BinOp::Lt),
                BinOp::Ge | BinOp::Gt => push(a, b, op == BinOp::Gt),
                _ => {}
            }
        }
        out
    }

    /// The smallest possible value of the sum, from the range of each part. True means that it is not reached
    fn least(&self, sum: &Linear) -> Option<(Dec, bool, Deps)> {
        let (mut least, mut open, mut deps) = (sum.constant, false, Deps::new());
        for (e, n) in &sum.atoms {
            let r = self.range(e);
            let (v, excluded) = if *n > Dec::ZERO { r.lo } else { r.hi }?;
            least = least.add(v.mul(*n)?)?;
            open |= excluded;
            deps.extend(r.deps);
        }
        Some((least, open, deps))
    }

    fn at_least_zero_by_comparisons(&self, sum: &Linear, strict: bool) -> Option<Deps> {
        // Short combinations first
        let combine = |sum: &Linear, known: &[Known]| {
            let mut tries = MAX_TRIES;
            (1..=MAX_STEPS).find_map(|steps| self.combine(sum, strict, known, steps, &mut tries))
        };
        if let Some(d) = self.enough(sum, strict) {
            return Some(d);
        }
        let known = self.comparisons(sum);
        if let Some(d) = combine(sum, &known) {
            return Some(d);
        }
        if !sum.atoms.iter().any(|(e, _)| matches!(e, Expr::Bin(BinOp::Mul, ..))) {
            return None;
        }
        let sum = self.multiply_out(sum)?;
        self.enough(&sum, strict).or_else(|| {
            let mut all = self.about_products(&sum);
            all.extend(known.into_iter().filter_map(|k| {
                let sum = self.multiply_out(&k.sum)?;
                Some(Known { sum, ..k })
            }));
            combine(&sum, &all)
        })
    }

    /// Whether the ranges of the parts are enough
    fn enough(&self, sum: &Linear, strict: bool) -> Option<Deps> {
        let (least, open, deps) = self.least(sum)?;
        (least > Dec::ZERO || (least == Dec::ZERO && (open || !strict))).then_some(deps)
    }

    /// Subtracts sums that are known to be at least 0, until the rest is at least 0 by its range
    fn combine(&self, sum: &Linear, strict: bool, known: &[Known], steps: usize, tries: &mut usize) -> Option<Deps> {
        *tries = tries.checked_sub(1)?;
        if !self.work.step() {
            return None;
        }
        if steps == 0 {
            return self.enough(sum, strict);
        }
        // A part without a limit has to disappear, so start with the first of them
        let endless = sum.atoms.iter().find(|(e, n)| {
            let r = self.range(e);
            if *n > Dec::ZERO { r.lo } else { r.hi }.is_none()
        });
        for k in known {
            // How often to subtract it, so that one part disappears
            let mut times: Vec<Dec> = vec![];
            for (e, n) in &k.sum.atoms {
                if endless.is_some_and(|(x, _)| x != e) {
                    continue;
                }
                let Some((_, m)) = sum.atoms.iter().find(|(x, _)| x == e) else {
                    continue;
                };
                if (*m > Dec::ZERO) != (*n > Dec::ZERO) {
                    continue;
                }
                let t = m.divide(*n);
                times.extend(t.filter(|t| !times.contains(t)));
            }
            for t in times {
                if let Some(rest) = t.neg().and_then(|t| sum.plus(t, &k.sum))
                    && let Some(d) = self.combine(&rest, strict && !k.strict, known, steps - 1, tries)
                {
                    return Some(&d | &k.deps);
                }
            }
        }
        None
    }

    /// Sums and counts of a group: what each row adds to the sum must be at least 0
    fn by_row(&self, sum: &Linear, strict: bool) -> Option<Deps> {
        if self.one_row || !self.q.is_aggregate() {
            return None;
        }
        let num = |v| Expr::Num { value: v, decimal: false };
        // Counts the rows where the value is not NULL
        let set = |x: &Expr| {
            let is_set = Expr::IsNull(Box::new(x.clone()), true);
            Expr::Case(vec![(is_set, num(Dec::ONE))], Some(Box::new(num(Dec::ZERO))))
        };
        let mut row: Terms = vec![];
        let mut rest = Linear {
            atoms: vec![],
            constant: sum.constant,
        };
        for (e, n) in &sum.atoms {
            match e {
                Expr::Agg(AggFunc::Sum, false, Some(x)) if self.fault == Fault::SumsForgetNull => row.push((*n, (**x).clone())),
                // `sum` leaves out NULL
                Expr::Agg(AggFunc::Sum, false, Some(x)) => row.push((*n, Expr::Coalesce(vec![(**x).clone(), num(Dec::ZERO)]))),
                Expr::Agg(AggFunc::Count, _, None) => row.push((*n, num(Dec::ONE))),
                Expr::Agg(AggFunc::Count, false, Some(x)) => row.push((*n, set(x))),
                // At most as many as without `distinct`
                Expr::Agg(AggFunc::Count, true, Some(x)) if *n < Dec::ZERO || self.fault == Fault::DistinctCountsAll => {
                    row.push((*n, set(x)))
                }
                _ => rest.atoms.push((e.clone(), *n)),
            }
        }
        if row.is_empty() {
            return None;
        }
        let (least, open, deps) = self.least(&rest)?;
        if least < Dec::ZERO {
            return None;
        }
        let strict = strict && least == Dec::ZERO && !open;
        // Without GROUP BY, there may be no row
        if strict && self.q.group_by.is_empty() {
            return None;
        }
        let d = self.for_one_row().each_case(&row, strict, &mut MAX_ROW_CASES.clone())?;
        Some(&d | &deps)
    }

    /// Follows the branches of `case` and `coalesce` in one row
    fn each_case(&self, terms: &[(Dec, Expr)], strict: bool, budget: &mut usize) -> Option<Deps> {
        let Some(branch) = terms.iter().find_map(|(_, e)| self.innermost(e)) else {
            *budget = budget.checked_sub(1)?;
            return self.at_least_zero_by_comparisons(&self.linear(terms)?, strict);
        };
        let mut deps = Deps::new();
        for case in rows::cases(&branch) {
            match self.enter(&case) {
                Err(d) => deps.extend(d),
                Ok(p) => {
                    let put = |e: &Expr| e.replace_here(&|x| (*x == branch).then(|| case.result.clone()));
                    let terms: Terms = terms.iter().map(|(n, e)| (*n, put(e))).collect();
                    deps.extend(p.each_case(&terms, strict, budget)?);
                }
            }
        }
        Some(deps)
    }

    /// A branching expression to split first. Its conditions have no branches themselves
    fn innermost(&self, e: &Expr) -> Option<Expr> {
        let itself = || (self.ty(e) != Some(Type::Float)).then(|| e.clone());
        match e {
            Expr::Agg(..) | Expr::StringAgg(_) | Expr::Window(_) => None,
            Expr::Case(whens, _) => whens.iter().find_map(|(c, _)| self.innermost(c)).or_else(itself),
            Expr::Coalesce(l) => l.iter().find_map(|x| self.innermost(x)).or_else(itself),
            e => e.children().into_iter().find_map(|x| self.innermost(x)),
        }
    }

    /// The range of a floating-point value that is calculated from exact numbers: only 0, 1 and -1 as bounds.
    ///
    /// Rounding does not change the order of values. So if `a <= b`, this also holds after converting both to floating point,
    /// and as 1 is a floating-point value, `a / b` is rounded to at most 1. Other bounds could be exceeded by a rounding error
    pub(super) fn ratio(&self, a: &Expr, b: &Expr) -> Range {
        // Always NULL, such as in the branch of `x / nullif(y, 0)` where `y` is 0
        if let Some(null) = [a, b].map(|x| self.range(x)).into_iter().find(|r| r.empty) {
            return Range {
                deps: null.deps,
                ..Range::empty()
            };
        }
        if !self.is_exact(a) || !self.is_exact(b) {
            return Range::any();
        }
        let one = Dec::ONE;
        let minus = Dec::int(-1);
        let positive = |s: Dec| self.at_least_zero(&[(s, b.clone())], true).map(|d| (s, d));
        let sign = positive(one).or_else(|| positive(minus));
        let sign = sign.or_else(|| (self.fault == Fault::RatioIgnoresSign).then(|| (one, Deps::new())));
        let Some((s, sign)) = sign else { return Range::any() };
        let opposite = if s == one { minus } else { one };
        let holds = |x: Dec, y: Dec, strict| self.at_least_zero(&[(x, a.clone()), (y, b.clone())], strict);
        let mut r = Range::any();
        let mut found = |low: bool, v: Dec, open: bool, d: Option<Deps>| {
            let Some(d) = d else { return };
            let bound = Some((v, open));
            let (lo, hi) = if low { (bound, None) } else { (None, bound) };
            let deps = &d | &sign;
            r.meet(&Range {
                lo,
                hi,
                deps,
                ..Range::any()
            });
        };
        // Each bound is only used if it is narrower than the ones before
        found(true, one, false, holds(s, opposite, false));
        found(true, Dec::ZERO, true, holds(s, Dec::ZERO, true));
        found(true, Dec::ZERO, false, holds(s, Dec::ZERO, false));
        found(true, minus, false, holds(s, s, false));
        found(false, Dec::ZERO, true, holds(opposite, Dec::ZERO, true));
        found(false, Dec::ZERO, false, holds(opposite, Dec::ZERO, false));
        found(false, one, false, holds(opposite, s, false));
        r
    }

    /// The range of `avg(x)`, which is a sum divided by a count
    pub(super) fn average(&self, x: &Expr) -> Range {
        if !self.is_exact(x) {
            return Range::any();
        }
        let r = self.range(x);
        let bounds = [Dec::int(-1), Dec::ZERO, Dec::ONE];
        let open = |v: Dec, op| v == Dec::ZERO && r.implies(op, v);
        let lo = bounds.iter().rev().find(|v| r.implies(BinOp::Ge, **v));
        let hi = bounds.iter().find(|v| r.implies(BinOp::Le, **v));
        Range {
            lo: lo.map(|v| (*v, open(*v, BinOp::Gt))),
            hi: hi.map(|v| (*v, open(*v, BinOp::Lt))),
            empty: r.empty,
            deps: r.deps.clone(),
        }
    }
}
