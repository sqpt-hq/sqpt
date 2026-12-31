//! What is known about the results of the built-in functions in `Func`.

use super::*;
use crate::eval::constant;

impl Prover<'_> {
    pub(super) fn func_not_null(&self, f: &Func, args: &[Expr]) -> Option<Deps> {
        match f {
            // They leave out NULL
            Func::Greatest | Func::Least => args.iter().fold(None, |d, x| better(d, self.non_null(x))),
            _ => args.iter().try_fold(Deps::new(), |d, x| Some(&d | &self.non_null(x)?)),
        }
    }

    pub(super) fn func_range(&self, f: &Func, args: &[Expr], float: bool) -> Range {
        let of = |x: &Expr| {
            let r = self.range(x);
            if float && self.ty(x) != Some(Type::Float) {
                r.in_float()
            } else {
                r
            }
        };
        let between = |lo: i64, hi: i64| Range {
            lo: Some((Dec::int(lo), false)),
            hi: Some((Dec::int(hi), false)),
            ..Range::any()
        };
        match f {
            Func::Abs => {
                let r = of(&args[0]);
                if self.fault == Fault::AbsKeepsRange || r.implies(BinOp::Ge, Dec::ZERO) {
                    return r;
                }
                if r.implies(BinOp::Le, Dec::ZERO) {
                    return r.neg();
                }
                let mut r = r.clone().hull(r.neg());
                // Never negative, whatever else is known
                r.lo = Some((Dec::ZERO, false));
                r
            }
            Func::Round(places) => {
                let mut r = self.range(&args[0]);
                if self.fault != Fault::RoundKeepsBounds {
                    // Rounding does not change the order of values, but it can reach a bound that is excluded
                    let move_ = |b: Option<(Dec, bool)>| b.and_then(|(v, _)| Some((v.round_to(*places)?, false)));
                    (r.lo, r.hi) = (move_(r.lo), move_(r.hi));
                }
                r
            }
            Func::Greatest | Func::Least => {
                let greatest = *f == Func::Greatest;
                let mut out = args.iter().map(of).reduce(Range::hull).expect("two or more");
                for x in args {
                    // At least as large as any of them that is not NULL
                    let set = if self.fault == Fault::GreatestCountsNull {
                        Some(Deps::new())
                    } else {
                        self.non_null(x)
                    };
                    let Some(d) = set else { continue };
                    let r = of(x);
                    let deps = &r.deps | &d;
                    let (lo, hi) = if greatest { (r.lo, None) } else { (None, r.hi) };
                    out.meet(&Range {
                        lo,
                        hi,
                        deps,
                        ..Range::any()
                    });
                }
                out
            }
            // The result has the sign of the number that is divided
            Func::Remainder(n) => {
                let most = n.unsigned_abs().min(i64::MAX as u64) as i64 - 1;
                let r = self.range(&args[0]);
                let mut out = between(-most, most);
                if r.implies(BinOp::Ge, Dec::ZERO) || self.fault == Fault::RemainderIsPositive {
                    out.lo = Some((Dec::ZERO, false));
                    out.deps = r.deps;
                } else if r.implies(BinOp::Le, Dec::ZERO) {
                    out.hi = Some((Dec::ZERO, false));
                    out.deps = r.deps;
                }
                out
            }
            Func::Extract(part) => {
                let (lo, hi) = part.range();
                between(lo, hi)
            }
            Func::Days => self.days_range(&args[0], &args[1]),
            Func::Lower | Func::Upper | Func::Trim | Func::Concat | Func::Substring(..) | Func::Like(_) => Range::any(),
        }
    }

    /// The number of days from `b` to `a`
    fn days_range(&self, a: &Expr, b: &Expr) -> Range {
        fn split(e: &Expr) -> (&Expr, i64) {
            if let Expr::AddDays(x, n) = e { (x, *n) } else { (e, 0) }
        }
        let ((x, n), (y, m)) = (split(a), split(b));
        if x == y {
            return Range::point(Dec::int(n - m));
        }
        let mut r = Range::any();
        if self.fault == Fault::DaysArePositive {
            return Range::from_cmp(BinOp::Ge, Dec::ZERO, true);
        }
        for op in [BinOp::Ge, BinOp::Gt, BinOp::Le, BinOp::Lt] {
            let truth = self.truth(&Expr::Bin(op, Box::new(a.clone()), Box::new(b.clone())));
            if !truth.f {
                r.meet(&Range {
                    deps: truth.deps,
                    ..Range::from_cmp(op, Dec::ZERO, true)
                });
            }
        }
        r
    }

    /// `x <= greatest(x, y)` and so on, for `<=` and `<`
    pub(super) fn greatest_or_least(&self, op: BinOp, a: &Expr, b: &Expr) -> Option<Deps> {
        // It is enough that one argument is on the right side, if it is not NULL
        if let Expr::Func(Func::Greatest, l) = b {
            let found = l
                .iter()
                .filter_map(|x| Some(&self.always(op, a, x)? | &if x == a { Deps::new() } else { self.non_null(x)? }));
            if let Some(d) = found.map(Some).fold(None, better) {
                return Some(d);
            }
        }
        if let Expr::Func(Func::Least, l) = a {
            let found = l
                .iter()
                .filter_map(|x| Some(&self.always(op, x, b)? | &if x == b { Deps::new() } else { self.non_null(x)? }));
            if let Some(d) = found.map(Some).fold(None, better) {
                return Some(d);
            }
        }
        // Otherwise all of them have to be
        let every = |l: &[Expr], f: &dyn Fn(&Expr) -> Option<Deps>| l.iter().try_fold(Deps::new(), |d, x| Some(&d | &f(x)?));
        match (a, b) {
            (Expr::Func(Func::Greatest, l), _) => every(l, &|x| self.always(op, x, b)),
            (_, Expr::Func(Func::Least, l)) => every(l, &|x| self.always(op, a, x)),
            _ => None,
        }
    }

    /// The possible results, if only one argument is not a constant and its values are known
    pub(super) fn func_domain(&self, f: &Func, args: &[Expr]) -> Option<Domain> {
        let ty = self.ty(&Expr::Func(*f, args.to_vec()))?;
        let mut open = args.iter().enumerate().filter(|(_, x)| !x.is_const());
        let (Some((i, x)), None) = (open.next(), open.next()) else {
            return None;
        };
        // With the constants, the result has a value even if this argument is NULL
        if matches!(f, Func::Greatest | Func::Least) {
            return None;
        }
        let (values, deps) = self.domain(x)?;
        if self.fault == Fault::TextsStayTheSame && ty == Type::Text {
            return Some((values, deps));
        }
        let mut out: Vec<Expr> = vec![];
        for v in values {
            let mut args = args.to_vec();
            args[i] = v;
            let v = constant(&Expr::Func(*f, args), ty)?;
            if !out.iter().any(|w| values::same(&v, w)) {
                out.push(v);
            }
        }
        Some((out, deps))
    }
}
