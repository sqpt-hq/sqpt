//! Ranges of numbers, and calculations with them.

use super::*;

/// The range of a value when it is not NULL. The bool of a bound means "the bound itself is excluded".
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Range {
    pub(super) lo: Option<(Dec, bool)>,
    pub(super) hi: Option<(Dec, bool)>,
    /// Always NULL (there is no value)
    pub(super) empty: bool,
    pub(super) deps: Deps,
}

impl Range {
    pub(super) fn any() -> Range {
        Range {
            lo: None,
            hi: None,
            empty: false,
            deps: Deps::new(),
        }
    }
    pub(super) fn empty() -> Range {
        Range {
            empty: true,
            ..Range::any()
        }
    }
    pub(super) fn point(v: Dec) -> Range {
        Range {
            lo: Some((v, false)),
            hi: Some((v, false)),
            ..Range::any()
        }
    }
    pub(super) fn from_cmp(op: BinOp, v: Dec, int: bool) -> Range {
        // For integers, x > 5 is x >= 6
        let int = int && v.is_int();
        let above = if int {
            v.add(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        let below = if int {
            v.sub(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        match op {
            BinOp::Eq => Range::point(v),
            BinOp::Ge => Range {
                lo: Some((v, false)),
                ..Range::any()
            },
            BinOp::Le => Range {
                hi: Some((v, false)),
                ..Range::any()
            },
            BinOp::Gt => Range { lo: above, ..Range::any() },
            BinOp::Lt => Range { hi: below, ..Range::any() },
            _ => Range::any(),
        }
    }
    pub(super) fn tighter_lo(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b > a, // For the same value, excluding it is narrower
        }
    }
    pub(super) fn tighter_hi(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b.0 < a.0 || (b.0 == a.0 && b.1 && !a.1),
        }
    }
    /// In both ranges. Relies on the assumptions of the other range only if it becomes narrower
    pub(super) fn meet(&mut self, o: &Range) {
        let mut used = false;
        if Range::tighter_lo(self.lo, o.lo) {
            self.lo = o.lo;
            used = true;
        }
        if Range::tighter_hi(self.hi, o.hi) {
            self.hi = o.hi;
            used = true;
        }
        if used {
            self.deps.extend(o.deps.iter().copied());
        }
    }
    /// In at least one of the ranges
    pub(super) fn hull(self, o: Range) -> Range {
        let deps = &self.deps | &o.deps;
        if self.empty {
            return Range { deps, ..o };
        }
        if o.empty {
            return Range { deps, ..self };
        }
        let lo = if self.lo.is_none() || o.lo.is_none() || Range::tighter_lo(self.lo, o.lo) {
            self.lo.and(o.lo).and(self.lo)
        } else {
            o.lo
        };
        let hi = if self.hi.is_none() || o.hi.is_none() || Range::tighter_hi(self.hi, o.hi) {
            self.hi.and(o.hi).and(self.hi)
        } else {
            o.hi
        };
        Range {
            lo,
            hi,
            empty: false,
            deps,
        }
    }
    pub(super) fn neg(self) -> Range {
        let f = |b: Option<(Dec, bool)>| b.and_then(|(v, s)| Some((v.neg()?, s)));
        Range {
            lo: f(self.hi),
            hi: f(self.lo),
            ..self
        }
    }
    pub(super) fn add(self, o: Range) -> Range {
        let f = |a: Option<(Dec, bool)>, b: Option<(Dec, bool)>| Some((a?.0.add(b?.0)?, a?.1 || b?.1));
        Range {
            lo: f(self.lo, o.lo),
            hi: f(self.hi, o.hi),
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
        }
    }
    pub(super) fn mul(self, o: Range) -> Range {
        // The minimum and maximum of the products of the bounds. Infinity is represented by its sign (0 × infinity is 0)
        #[derive(PartialEq, PartialOrd, Clone, Copy)]
        enum X {
            NegInf,
            Fin(Dec),
            PosInf,
        }
        let sign = |x: X| match x {
            X::NegInf => -1,
            X::PosInf => 1,
            X::Fin(d) => (d > Dec::ZERO) as i32 - (d < Dec::ZERO) as i32,
        };
        let times = |a: X, b: X| match (a, b) {
            (X::Fin(a), X::Fin(b)) => a.mul(b).map(X::Fin),
            _ => Some(match sign(a) * sign(b) {
                0 => X::Fin(Dec::ZERO),
                1 => X::PosInf,
                _ => X::NegInf,
            }),
        };
        let ends = |r: &Range| (r.lo.map_or(X::NegInf, |b| X::Fin(b.0)), r.hi.map_or(X::PosInf, |b| X::Fin(b.0)));
        let ((a, b), (c, d)) = (ends(&self), ends(&o));
        let mut out = Range {
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
            ..Range::any()
        };
        let products: Option<Vec<X>> = [times(a, c), times(a, d), times(b, c), times(b, d)].into_iter().collect();
        if let Some(p) = products {
            let min = p.iter().copied().fold(X::PosInf, |m, x| if x < m { x } else { m });
            let max = p.iter().copied().fold(X::NegInf, |m, x| if x > m { x } else { m });
            if let X::Fin(v) = min {
                out.lo = Some((v, false));
            }
            if let X::Fin(v) = max {
                out.hi = Some((v, false));
            }
        }
        out
    }
    /// The range of a sum of at least one such value
    pub(super) fn of_sum(mut self, fault: Fault) -> Range {
        if fault != Fault::SumKeepsNegativeBound {
            self.lo = self.lo.filter(|(v, _)| *v >= Dec::ZERO);
        }
        self.hi = self.hi.filter(|(v, _)| *v <= Dec::ZERO);
        self
    }

    /// The range after rounding to `scale` decimal places. No rounding mode changes the order of values,
    /// and values with that many places stay the same. So it is enough to move the bounds outward to such values
    pub(super) fn rounded(mut self, scale: u32) -> Range {
        let widen = |b: (Dec, bool), mode| {
            let v = b.0.round(scale, mode);
            // Even if a bound is excluded, rounding can reach it
            (v, false)
        };
        self.lo = self.lo.map(|b| widen(b, Round::Floor));
        self.hi = self.hi.map(|b| widen(b, Round::Ceil));
        self
    }
    /// The range after conversion to floating point, which can round a value onto a bound
    pub(super) fn in_float(mut self) -> Range {
        let keep = |b: Option<(Dec, bool)>| b.filter(|(v, _)| linear::safe_in_float(*v)).map(|(v, _)| (v, false));
        self.lo = keep(self.lo);
        self.hi = keep(self.hi);
        self
    }
    /// Lists all integers in the range. None if there are more than `max` or no limit
    pub(super) fn integers(&self, max: usize) -> Option<Vec<Expr>> {
        let ((lo, a), (hi, b)) = (self.lo?, self.hi?);
        let mut out = vec![];
        let mut x = lo.round(0, Round::Ceil);
        while x < hi || (x == hi && !b) {
            if !(a && x == lo) {
                out.push(Expr::Num { value: x, decimal: false });
            }
            x = x.add(Dec::ONE)?;
            if out.len() > max {
                return None;
            }
        }
        Some(out)
    }
    pub(super) fn implies(&self, op: BinOp, v: Dec) -> bool {
        let ge = self.lo.is_some_and(|(x, _)| x >= v);
        let gt = self.lo.is_some_and(|(x, s)| x > v || (x == v && s));
        let le = self.hi.is_some_and(|(x, _)| x <= v);
        let lt = self.hi.is_some_and(|(x, s)| x < v || (x == v && s));
        self.empty
            || match op {
                BinOp::Ge => ge,
                BinOp::Gt => gt,
                BinOp::Le => le,
                BinOp::Lt => lt,
                BinOp::Eq => ge && le,
                _ => false,
            }
    }
}

pub(super) fn range_text(r: &Range) -> String {
    let mut v = vec![];
    if let Some((x, s)) = r.lo {
        v.push(format!("{} {x}", if s { ">" } else { ">=" }));
    }
    if let Some((x, s)) = r.hi {
        v.push(format!("{} {x}", if s { "<" } else { "<=" }));
    }
    if v.is_empty() {
        "unlimited".into()
    } else {
        format!("`{}`", v.join(" and "))
    }
}
