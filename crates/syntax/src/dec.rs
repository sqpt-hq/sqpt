use std::cmp::Ordering;
use std::fmt;

/// An exact decimal number. Trailing zeros are removed, so equal values are equal with `==`.
/// Operations return `None` on overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dec {
    m: i128,
    s: u32,
}

const MAX_SCALE: u32 = 18;

/// How to round
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    Floor,
    Ceil,
    Truncate,
    HalfUp,
}

// The standard operator traits are not used, because overflow returns None
#[allow(clippy::should_implement_trait)]
impl Dec {
    pub const ZERO: Dec = Dec { m: 0, s: 0 };
    pub const ONE: Dec = Dec { m: 1, s: 0 };

    pub fn int(v: i64) -> Dec {
        Dec { m: v as i128, s: 0 }
    }

    pub fn new(mut m: i128, mut s: u32) -> Option<Dec> {
        while s > 0 && m % 10 == 0 {
            m /= 10;
            s -= 1;
        }
        (s <= MAX_SCALE).then_some(Dec { m, s })
    }

    /// The number of decimal places
    pub fn scale(self) -> u32 {
        self.s
    }

    /// Rounds to `scale` decimal places
    pub fn round(self, scale: u32, mode: Round) -> Dec {
        if self.s <= scale {
            return self;
        }
        let p = 10i128.pow(self.s - scale);
        let (floor, rest) = (self.m.div_euclid(p), self.m.rem_euclid(p));
        let up = match mode {
            Round::Floor => false,
            Round::Ceil => rest > 0,
            Round::Truncate => self.m < 0 && rest > 0,
            // Exactly half rounds away from zero
            Round::HalfUp => 2 * rest > p || (2 * rest == p && self.m > 0),
        };
        Dec::new(floor + up as i128, scale).expect("the scale only gets smaller")
    }

    /// Rounds half away from zero. A negative number of places rounds to tens, hundreds and so on
    pub fn round_to(self, places: i64) -> Option<Dec> {
        if places >= 0 {
            return Some(self.round(places as u32, Round::HalfUp));
        }
        let unit = 10i128.checked_pow(places.unsigned_abs() as u32)?;
        let small = Dec::new(self.m, self.s.checked_add(places.unsigned_abs() as u32)?)?;
        Dec::new(small.round(0, Round::HalfUp).m.checked_mul(unit)?, 0)
    }

    /// The remainder of whole numbers, with the sign of `self`
    pub fn remainder(self, n: i64) -> Option<Dec> {
        (self.s == 0).then(|| Dec::new(self.m.checked_rem(n as i128)?, 0)).flatten()
    }

    pub fn is_int(self) -> bool {
        self.s == 0
    }

    pub fn is_negative(self) -> bool {
        self.m < 0
    }

    fn aligned(self, o: Dec) -> Option<(i128, i128, u32)> {
        let s = self.s.max(o.s);
        Some((
            self.m.checked_mul(10i128.pow(s - self.s))?,
            o.m.checked_mul(10i128.pow(s - o.s))?,
            s,
        ))
    }

    pub fn add(self, o: Dec) -> Option<Dec> {
        let (a, b, s) = self.aligned(o)?;
        Dec::new(a.checked_add(b)?, s)
    }

    pub fn neg(self) -> Option<Dec> {
        Some(Dec {
            m: self.m.checked_neg()?,
            s: self.s,
        })
    }

    pub fn sub(self, o: Dec) -> Option<Dec> {
        self.add(o.neg()?)
    }

    pub fn mul(self, o: Dec) -> Option<Dec> {
        Dec::new(self.m.checked_mul(o.m)?, self.s + o.s)
    }

    /// None if the result has many decimal places
    pub fn divide(self, o: Dec) -> Option<Dec> {
        (0..=6u32).find_map(|places| {
            let n = self.m.checked_mul(10i128.checked_pow(o.s + places)?)?;
            let by = o.m.checked_mul(10i128.checked_pow(self.s)?)?;
            (n.checked_rem(by)? == 0).then(|| Dec::new(n / by, places)).flatten()
        })
    }

    pub fn to_f64(self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }

    /// Reads `12` or `3.50`. At most 18 digits in total.
    pub fn parse(text: &str) -> Option<Dec> {
        let (i, f) = text.split_once('.').unwrap_or((text, ""));
        if i.len() + f.len() > 18 {
            return None;
        }
        Dec::new(format!("{i}{f}").parse().ok()?, f.len() as u32)
    }
}

impl Ord for Dec {
    fn cmp(&self, o: &Dec) -> Ordering {
        // Compares the integer part and the fraction separately, so it cannot overflow
        let split = |d: &Dec| {
            let p = 10i128.pow(d.s);
            (d.m.div_euclid(p), d.m.rem_euclid(p) * 10i128.pow(MAX_SCALE - d.s))
        };
        split(self).cmp(&split(o))
    }
}

impl PartialOrd for Dec {
    fn partial_cmp(&self, o: &Dec) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl fmt::Display for Dec {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.s == 0 {
            return write!(f, "{}", self.m);
        }
        let p = 10u128.pow(self.s);
        let a = self.m.unsigned_abs();
        let sign = if self.m < 0 { "-" } else { "" };
        write!(f, "{sign}{}.{:0w$}", a / p, a % p, w = self.s as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Dec {
        match s.strip_prefix('-') {
            Some(r) => Dec::parse(r).unwrap().neg().unwrap(),
            None => Dec::parse(s).unwrap(),
        }
    }

    #[test]
    fn arithmetic_and_order() {
        assert_eq!(d("1.50"), d("1.5"));
        assert_eq!(d("0.1").add(d("0.2")), Some(d("0.3")));
        assert_eq!(d("-0.5").mul(d("4")), Some(d("-2")));
        assert!(d("-1.5") < d("-1.4"));
        assert!(d("-1.5") < d("-1"));
        assert_eq!(d("-0.05").to_string(), "-0.05");
        for (v, floor, ceil, trunc, half) in [
            ("0.25", "0.2", "0.3", "0.2", "0.3"),
            ("-0.25", "-0.3", "-0.2", "-0.2", "-0.3"),
            ("-0.24", "-0.3", "-0.2", "-0.2", "-0.2"),
            ("0.2", "0.2", "0.2", "0.2", "0.2"),
        ] {
            let modes = [Round::Floor, Round::Ceil, Round::Truncate, Round::HalfUp];
            assert_eq!(modes.map(|m| d(v).round(1, m)), [floor, ceil, trunc, half].map(d), "{v}");
        }
        assert!(Dec::new(i128::MAX, 0).unwrap().add(Dec::ONE).is_none());
    }
}
