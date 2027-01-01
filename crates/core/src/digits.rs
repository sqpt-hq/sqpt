//! How many digits a decimal can have, for databases such as DuckDB in which every decimal has a fixed number of decimal places.
//!
//! DuckDB has room for 38 digits. When it combines decimals in `coalesce`, `case`, `greatest`, `least` or `union`, it keeps the digits
//! before the decimal point of all of them, and drops decimal places without an error if they do not fit. The result of `sum` has room
//! for 38 digits, so this can happen with small numbers too. The output SQL then converts the values to a type with enough
//! decimal places first. A value that does not fit into that type is an error, not a wrong result.
//!
//! Calculations and comparisons of decimals do not have this problem.

use crate::ir::*;
use sqpt_syntax::Dec;
use sqpt_syntax::ast::{AggFunc, BinOp, Type};

/// The most digits of a decimal in DuckDB
const MAX_DIGITS: u32 = 38;

/// The most decimal places of a source column that does not declare them
pub const DEFAULT_PLACES: u32 = 9;

/// The most decimal places for a common type, which leaves 20 digits before the decimal point
const MAX_PLACES: u32 = 18;

/// The number of digits before the decimal point of the result of `round`, enough for every int
pub const ROUNDED: u32 = 20;

/// What is known about the number of decimal places of the type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Places {
    /// An int, which has none
    Int,
    /// Floating point. Everything that is combined with it becomes floating point too
    Float,
    Exactly(u32),
    /// The same as this column of a source
    Of(RelId, usize),
    Unknown,
}

/// Limits for the type of a number in DuckDB
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Digits {
    /// The most digits before the decimal point
    before: u32,
    /// The most decimal places
    places: u32,
    known: Places,
}

/// The common type of several values
struct Common {
    digits: Digits,
    /// The number of decimal places to convert the values to first, if some could be lost
    convert: Option<u32>,
}

impl Places {
    fn with(self, o: Places) -> Places {
        match (self, o) {
            (Places::Float, _) | (_, Places::Float) => Places::Float,
            (Places::Int, k) | (k, Places::Int) => k,
            (a, b) if a == b => a,
            _ => Places::Unknown,
        }
    }
}

impl Digits {
    const FLOAT: Digits = Digits {
        before: 0,
        places: 0,
        known: Places::Float,
    };

    fn int(before: u32) -> Digits {
        Digits {
            before,
            places: 0,
            known: Places::Int,
        }
    }

    fn exactly(before: u32, places: u32) -> Digits {
        Digits {
            before: before.min(MAX_DIGITS),
            places,
            known: Places::Exactly(places),
        }
    }

    fn constant(v: Dec, decimal: bool) -> Digits {
        let text = v.to_string();
        let before = text.trim_start_matches('-').split('.').next().map_or(0, str::len) as u32;
        // A whole number is written as `2.0`
        if decimal {
            Digits::exactly(before, v.scale().max(1))
        } else {
            Digits::int(before)
        }
    }

    fn common(all: impl IntoIterator<Item = Digits>) -> Common {
        let (mut before, mut places, mut known) = (0, 0, Places::Int);
        for d in all {
            (before, places) = (before.max(d.before), places.max(d.places));
            known = known.with(d.known);
        }
        let digits = Digits { before, places, known };
        // Types with the same number of decimal places always have room for them
        if known != Places::Unknown || before + places <= MAX_DIGITS {
            return Common { digits, convert: None };
        }
        Common {
            digits: Digits::exactly(MAX_DIGITS.saturating_sub(places), places),
            convert: Some(places),
        }
    }

    /// Limits for the type of an expression
    pub fn of(e: &Expr, col: &dyn Fn(usize, usize) -> Digits) -> Digits {
        let of = |e: &Expr| Digits::of(e, col);
        match e {
            Expr::Col(t, c) => col(*t, *c),
            Expr::Num { value, decimal } => Digits::constant(*value, *decimal),
            Expr::Neg(x) | Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(x)) => of(x),
            Expr::Agg(AggFunc::Sum, _, Some(x)) => Digits {
                before: MAX_DIGITS,
                ..of(x)
            },
            Expr::Bin(BinOp::Div, ..) | Expr::Agg(AggFunc::Avg, ..) => Digits::FLOAT,
            Expr::Bin(BinOp::Mul, a, b) => {
                let (a, b) = (of(a), of(b));
                Digits {
                    before: (a.before + b.before).min(MAX_DIGITS),
                    places: a.places + b.places,
                    known: match (a.known, b.known) {
                        (Places::Exactly(a), Places::Exactly(b)) => Places::Exactly(a + b),
                        (Places::Of(..), Places::Of(..)) => Places::Unknown,
                        (a, b) => a.with(b),
                    },
                }
            }
            Expr::Bin(BinOp::Add | BinOp::Sub, a, b) => {
                let (a, b) = (of(a), of(b));
                Digits {
                    before: (a.before.max(b.before) + 1).min(MAX_DIGITS),
                    places: a.places.max(b.places),
                    known: a.known.with(b.known),
                }
            }
            Expr::Window(w) => match &w.func {
                WindowFunc::Agg(f, Some(x)) => of(&Expr::Agg(*f, false, Some(Box::new(x.clone())))),
                // The default is an int, or not a number at all
                WindowFunc::Shift { x, .. } => of(x),
                _ => Digits::int(19),
            },
            Expr::Cast { to: Type::Decimal, .. } => Digits::exactly(MAX_DIGITS - DEFAULT_PLACES, DEFAULT_PLACES),
            Expr::Func(Func::Round(places), _) => Digits::exactly(ROUNDED, (*places).max(0) as u32),
            Expr::Func(Func::Abs, l) => of(&l[0]),
            Expr::Func(Func::Extract(_) | Func::Days, _) => Digits::int(10),
            e => match merged(e) {
                Some(l) => Digits::common(l.into_iter().map(of)).digits,
                None if *e == Expr::Null => Digits::int(0),
                // An int, or not a number at all
                None => Digits::int(19),
            },
        }
    }
}

/// The values that an expression combines into one type
fn merged(e: &Expr) -> Option<Vec<&Expr>> {
    match e {
        Expr::Coalesce(l) | Expr::Func(Func::Greatest | Func::Least, l) => Some(l.iter().collect()),
        Expr::Case(whens, els) => Some(whens.iter().map(|(_, v)| v).chain(els.as_deref()).collect()),
        _ => None,
    }
}

/// The number of decimal places to convert the parts of `e` to
pub fn common_places(e: &Expr, col: &dyn Fn(usize, usize) -> Digits) -> Option<u32> {
    Digits::common(merged(e)?.into_iter().map(|x| Digits::of(x, col))).convert
}

/// The same for a column of the SELECTs in a `union`
pub fn union_places(p: &Program, parts: &[RelId], c: usize) -> Option<u32> {
    Digits::common(parts.iter().map(|r| p.digits[*r][c])).convert
}

/// The limits for all columns of all tables
pub fn find(p: &Program) -> Vec<Vec<Digits>> {
    let mut out: Vec<Vec<Digits>> = vec![];
    for (r, rel) in p.rels.iter().enumerate() {
        let digits = (0..rel.cols.len()).map(|c| match (&rel.kind, rel.written(), rel.parts()) {
            _ if rel.cols[c].ty == Type::Float => Digits::FLOAT,
            _ if rel.cols[c].ty != Type::Decimal => Digits::int(MAX_DIGITS),
            (RelKind::Source { digits, .. }, ..) => {
                let (before, places) = digits[c].map_or((MAX_DIGITS, DEFAULT_PLACES), |(all, places)| (all - places, places));
                Digits {
                    before,
                    places,
                    known: Places::Of(r, c),
                }
            }
            (_, Some(q), _) => Digits::of(&q.items[c], &|t, c| out[q.tables[t].rel][c]),
            (_, _, Some((parts, _))) => Digits::common(parts.iter().map(|x| out[*x][c])).digits,
            _ => unreachable!("a SELECT or a union"),
        });
        let digits = digits.collect();
        out.push(digits);
    }
    out
}

/// Whether some decimals in `e` have too many decimal places to be combined
pub fn has_too_many(e: &Expr, col: &dyn Fn(usize, usize) -> Digits) -> bool {
    common_places(e, col).is_some_and(|n| n > MAX_PLACES) || e.children().into_iter().any(|x| has_too_many(x, col))
}

/// The same for the columns of a `union`: the first column with too many
pub fn union_has_too_many(p: &Program, parts: &[RelId]) -> Option<usize> {
    (0..p.digits[parts[0]].len()).find(|c| union_places(p, parts, *c).is_some_and(|n| n > MAX_PLACES))
}
