use std::cmp::Ordering;
use std::fmt;

/// 誤差のない10進数。末尾の0を除いた形に揃えるので、値が等しければ `==` になる。
/// 桁あふれする演算は `None` を返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dec {
    m: i128,
    s: u32,
}

const MAX_SCALE: u32 = 18;

/// 丸め方
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    Floor,
    Ceil,
    Truncate,
    HalfUp,
}

// 桁あふれを None で返すので、標準の演算子トレイトは使わない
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

    /// 小数の桁数
    pub fn scale(self) -> u32 {
        self.s
    }

    /// 小数 `scale` 桁に丸める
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
            // ちょうど半分なら0から遠い方
            Round::HalfUp => 2 * rest > p || (2 * rest == p && self.m > 0),
        };
        Dec::new(floor + up as i128, scale).expect("the scale only gets smaller")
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

    pub fn to_f64(self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }

    /// `12` や `3.50` を読む。整数部と小数部を合わせて18桁まで。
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
        // 整数部と小数部に分けて比べるので桁あふれしない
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
