//! An evaluator that runs queries on small data, for the counterexample search and the random tests.
//! The random tests check that its results match DuckDB.

use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, Frame, JoinKind, SetOp, Type};
use sqpt_syntax::time::{DAY, add_months, date_of, format_timestamp, from_local_time, in_range, local_time, start_of_date, truncate};
use sqpt_syntax::{Dec, Round, valid_date};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, Copy)]
pub struct Float(pub f64);

impl PartialEq for Float {
    fn eq(&self, o: &Float) -> bool {
        self.key() == o.key()
    }
}
impl Eq for Float {}
impl std::hash::Hash for Float {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.key().hash(h)
    }
}
impl Float {
    fn key(self) -> u64 {
        if self.0 == 0.0 { 0 } else { self.0.to_bits() }
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Num(Dec),
    Float(Float),
    Text(String),
    Date(String),
    Timestamp(i64),
    /// In UTC
    TimestampTz(i64),
    Bool(bool),
}

// A floating-point column can contain decimals, as in `coalesce(float, 1.0)`. Equal numbers are treated as equal
impl PartialEq for Value {
    fn eq(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Null, Value::Null) => true,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Num(d), Value::Float(f)) | (Value::Float(f), Value::Num(d)) => Float(d.to_f64()) == *f,
            (Value::Text(a), Value::Text(b)) | (Value::Date(a), Value::Date(b)) => a == b,
            (Value::Timestamp(a), Value::Timestamp(b)) | (Value::TimestampTz(a), Value::TimestampTz(b)) => a == b,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for Value {}
impl std::hash::Hash for Value {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        match self {
            Value::Null => 0u8.hash(h),
            Value::Num(d) => Float(d.to_f64()).hash(h),
            Value::Float(f) => f.hash(h),
            Value::Text(s) | Value::Date(s) => s.hash(h),
            Value::Timestamp(t) | Value::TimestampTz(t) => t.hash(h),
            Value::Bool(b) => b.hash(h),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Null => write!(f, "NULL"),
            Value::Num(d) => write!(f, "{d}"),
            Value::Float(x) => write!(f, "{}", x.0),
            Value::Text(s) => write!(f, "'{s}'"),
            Value::Date(s) => write!(f, "{s}"),
            Value::Timestamp(t) => write!(f, "{}", format_timestamp(*t)),
            Value::TimestampTz(t) => write!(f, "{}+00:00", format_timestamp(*t)),
            Value::Bool(b) => write!(f, "{b}"),
        }
    }
}

/// The most decimal places in a text that can be converted to decimal
pub const CAST_SCALE: usize = 9;

pub type Row = Vec<Value>;
/// The rows of each table. None if it is not calculated yet
pub type Db = Vec<Option<Vec<Row>>>;

/// The limit on rows during joins. Many joins can multiply the rows and take too long
const MAX_ROWS: usize = 2000;

/// The point in time that `today` is calculated from here: 2024-02-29 20:00 in UTC. In Tokyo it is already March, so mistakes with time zones,
/// and `today` in the place of the start of a month, give other results
pub const NOW: i64 = 1_709_236_800_000_000;

/// The value of an expression without columns
pub fn fixed_value(e: &Expr) -> Option<Value> {
    if !e.columns().is_empty() || e.has_agg() || !e.windows().is_empty() {
        return None;
    }
    let env = Env {
        rounding: None,
        row: &[],
        group: None,
        windows: None,
    };
    eval(e, &env).ok()
}

/// Overflow, division by zero, a time zone with unknown rules or too many rows. Gives up on this data
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GiveUp;
type R<T> = Result<T, GiveUp>;

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    let f = |v: &Value| match v {
        Value::Num(d) => d.to_f64(),
        Value::Float(x) => x.0,
        _ => f64::NAN,
    };
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::Num(a), Value::Num(b)) => Some(a.cmp(b)),
        (Value::Float(_), _) | (_, Value::Float(_)) => f(a).partial_cmp(&f(b)),
        (Value::Text(a), Value::Text(b)) | (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
        (Value::Timestamp(a), Value::Timestamp(b)) | (Value::TimestampTz(a), Value::TimestampTz(b)) => Some(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        _ => unreachable!("types are already checked"),
    }
}

fn truth(b: Option<bool>) -> Value {
    b.map_or(Value::Null, Value::Bool)
}

fn as_bool(v: Value) -> Option<bool> {
    if let Value::Bool(b) = v { Some(b) } else { None }
}

fn cmp_op(op: BinOp, a: &Value, b: &Value) -> Option<bool> {
    let o = compare(a, b)?;
    Some(match op {
        BinOp::Eq => o.is_eq(),
        BinOp::Ne => o.is_ne(),
        BinOp::Lt => o.is_lt(),
        BinOp::Le => o.is_le(),
        BinOp::Gt => o.is_gt(),
        BinOp::Ge => o.is_ge(),
        _ => unreachable!(),
    })
}

fn and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

fn or(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    and(a.map(|x| !x), b.map(|x| !x)).map(|x| !x)
}

fn arith(op: BinOp, a: Value, b: Value) -> R<Value> {
    let f = |v: &Value| match v {
        Value::Num(d) => d.to_f64(),
        Value::Float(x) => x.0,
        _ => unreachable!(),
    };
    if a == Value::Null || b == Value::Null {
        return Ok(Value::Null);
    }
    if let (Value::Num(x), Value::Num(y)) = (&a, &b)
        && op != BinOp::Div
    {
        let r = match op {
            BinOp::Add => x.add(*y),
            BinOp::Sub => x.sub(*y),
            _ => x.mul(*y),
        };
        return r.map(Value::Num).ok_or(GiveUp);
    }
    let (x, y) = (f(&a), f(&b));
    if op == BinOp::Div && y == 0.0 {
        return Err(GiveUp);
    }
    Ok(Value::Float(Float(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        _ => x / y,
    })))
}

/// Up to 18 digits before the decimal point, and up to `scale` after it. No spaces, `+`, exponents or separators
fn number(s: &str, scale: usize) -> Option<Dec> {
    let digits = |s: &str, max: usize| (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let rest = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    if !digits(int, 18) || !frac.is_none_or(|f| digits(f, scale)) {
        return None;
    }
    let frac = frac.unwrap_or("");
    let v = Dec::new(format!("{int}{frac}").parse().ok()?, frac.len() as u32)?;
    if rest.len() < s.len() { v.neg() } else { Some(v) }
}

/// The value of a `cast`. NULL if it cannot be converted.
/// Databases accept different texts, so the output SQL checks the form of the text first. See `Dialect::cast`
pub(crate) fn convert(v: Value, to: Type) -> Value {
    let v = match (v, to) {
        (Value::Text(s), Type::Int) => number(&s, 0).map(Value::Num),
        (Value::Text(s), Type::Decimal) => number(&s, CAST_SCALE).map(Value::Num),
        (Value::Text(s), Type::Date) => valid_date(&s).then_some(Value::Date(s)),
        (Value::Num(d), Type::Text) => Some(Value::Text(d.to_string())),
        (Value::Date(s), Type::Text) => Some(Value::Text(s)),
        (Value::Timestamp(t), Type::Date) => Some(Value::Date(date_of(t))),
        (v, _) => Some(v),
    };
    v.unwrap_or(Value::Null)
}

/// The value of a `cast` of a constant. None if it cannot be converted
pub fn convert_constant(e: &Expr, to: Type) -> Option<Expr> {
    written(convert(fixed_value(e)?, to), to)
}

/// The value of an expression with constants only, as a constant of the type `ty`. None if it is NULL
pub fn constant(e: &Expr, ty: Type) -> Option<Expr> {
    written(fixed_value(e)?, ty)
}

fn written(v: Value, ty: Type) -> Option<Expr> {
    Some(match v {
        Value::Num(value) => Expr::Num {
            value,
            decimal: ty == Type::Decimal,
        },
        Value::Text(s) => Expr::Str(s),
        Value::Date(s) => Expr::Date(s),
        Value::Timestamp(t) => Expr::Timestamp(t),
        Value::TimestampTz(t) => Expr::TimestampTz(t),
        Value::Bool(b) => Expr::Bool(b),
        Value::Float(_) | Value::Null => return None,
    })
}

/// Only letters of ASCII are converted, because the databases have different rules for others
fn change_case(s: &str, upper: bool) -> R<Value> {
    if s.chars()
        .any(|c| !c.is_ascii() && (c.is_lowercase() || c.is_uppercase() || !c.to_lowercase().eq([c]) || !c.to_uppercase().eq([c])))
    {
        return Err(GiveUp);
    }
    Ok(Value::Text(if upper { s.to_ascii_uppercase() } else { s.to_ascii_lowercase() }))
}

/// A part of a pattern for `like`
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PatternPart {
    /// `%`
    Any,
    /// `_`
    One,
    Char(char),
}

/// None if the escape character is before something that needs none
pub fn pattern_parts(pattern: &str, escape: Option<char>) -> Option<Vec<PatternPart>> {
    let mut chars = pattern.chars();
    let mut out = vec![];
    while let Some(c) = chars.next() {
        out.push(match c {
            c if Some(c) == escape => PatternPart::Char(chars.next().filter(|x| ['%', '_', c].contains(x))?),
            '%' => PatternPart::Any,
            '_' => PatternPart::One,
            c => PatternPart::Char(c),
        });
    }
    Some(out)
}

fn like(s: &str, parts: &[PatternPart]) -> bool {
    // Whether the parts so far match the first `i` characters
    let s: Vec<char> = s.chars().collect();
    let mut ok = vec![false; s.len() + 1];
    ok[0] = true;
    for p in parts {
        ok = match p {
            PatternPart::Any => ok
                .iter()
                .scan(false, |seen, x| {
                    *seen |= x;
                    Some(*seen)
                })
                .collect(),
            _ => (0..ok.len())
                .map(|i| i > 0 && ok[i - 1] && (*p == PatternPart::One || *p == PatternPart::Char(s[i - 1])))
                .collect(),
        };
    }
    ok[s.len()]
}

fn call(f: &Func, v: Vec<Value>) -> R<Value> {
    if let Func::Greatest | Func::Least = f {
        let want = if *f == Func::Greatest { Ordering::Greater } else { Ordering::Less };
        let set = v.into_iter().filter(|x| *x != Value::Null);
        let best = set.reduce(|a, b| if compare(&b, &a) == Some(want) { b } else { a });
        return Ok(best.unwrap_or(Value::Null));
    }
    if v.contains(&Value::Null) {
        return Ok(Value::Null);
    }
    let days = |v: &Value| match v {
        Value::Date(s) => start_of_date(s).ok_or(GiveUp),
        Value::Timestamp(t) => Ok(*t),
        _ => unreachable!("types are already checked"),
    };
    Ok(match (f, &v[..]) {
        (Func::Lower, [Value::Text(s)]) => change_case(s, false)?,
        (Func::Upper, [Value::Text(s)]) => change_case(s, true)?,
        (Func::Trim, [Value::Text(s)]) => Value::Text(s.trim_matches(' ').into()),
        (Func::Substring(start, len), [Value::Text(s)]) => {
            let rest = s.chars().skip(*start as usize - 1);
            Value::Text(rest.take(len.map_or(usize::MAX, |n| n as usize)).collect())
        }
        (Func::Concat, v) => {
            let mut out = String::new();
            for x in v {
                let Value::Text(s) = x else {
                    unreachable!("types are already checked")
                };
                out += s;
            }
            Value::Text(out)
        }
        (Func::Round(places), [Value::Num(d)]) => Value::Num(d.round_to(*places).ok_or(GiveUp)?),
        (Func::Abs, [Value::Num(d)]) => Value::Num(if d.is_negative() { d.neg().ok_or(GiveUp)? } else { *d }),
        (Func::Abs, [Value::Float(f)]) => Value::Float(Float(f.0.abs())),
        (Func::Remainder(n), [Value::Num(d)]) => Value::Num(d.remainder(*n).ok_or(GiveUp)?),
        (Func::Extract(part), [x]) => Value::Num(Dec::int(part.of(days(x)?))),
        (Func::Like(escape), [Value::Text(s), Value::Text(p)]) => {
            Value::Bool(like(s, &pattern_parts(p, *escape).expect("already checked")))
        }
        (Func::Days, [a, b]) => Value::Num(Dec::int((days(a)? - days(b)?) / DAY)),
        _ => unreachable!("types are already checked"),
    })
}

/// The scale and the mode for rounding products. None means exact
pub type Rounding = Option<(u32, Round)>;

/// A window function and its result for each row
type Calculated<'a> = (&'a Window, Vec<Value>);

/// Where to evaluate. With `group`, aggregates are calculated over those rows
struct Env<'a> {
    rounding: Rounding,
    row: &'a [&'a Row],
    group: Option<&'a [Vec<&'a Row>]>,
    /// The results of the window functions, and the position of the current row in them
    windows: Option<(&'a [Calculated<'a>], usize)>,
}

fn eval(e: &Expr, env: &Env) -> R<Value> {
    let ev = |x: &Expr| eval(x, env);
    let tri = |x: &Expr| eval(x, env).map(as_bool);
    Ok(match e {
        Expr::Col(t, c) => env.row[*t][*c].clone(),
        Expr::Num { value, .. } => Value::Num(*value),
        Expr::Str(s) => Value::Text(s.clone()),
        Expr::Date(s) => Value::Date(s.clone()),
        Expr::Timestamp(t) => Value::Timestamp(*t),
        Expr::TimestampTz(t) => Value::TimestampTz(*t),
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Null => Value::Null,
        Expr::Neg(x) => match ev(x)? {
            Value::Num(d) => Value::Num(d.neg().ok_or(GiveUp)?),
            Value::Float(f) => Value::Float(Float(-f.0)),
            v => v,
        },
        Expr::Not(x) => truth(tri(x)?.map(|b| !b)),
        Expr::Bin(BinOp::And, a, b) => truth(and(tri(a)?, tri(b)?)),
        Expr::Bin(BinOp::Or, a, b) => truth(or(tri(a)?, tri(b)?)),
        Expr::Bin(op, a, b) if op.is_comparison() => truth(cmp_op(*op, &ev(a)?, &ev(b)?)),
        Expr::Bin(op, a, b) => {
            let (a, b) = (ev(a)?, ev(b)?);
            // A product with a whole number needs no more decimal places than the other factor, so nothing is rounded
            let whole = [&a, &b].iter().any(|v| matches!(v, Value::Num(d) if d.is_int()));
            match (arith(*op, a, b)?, env.rounding) {
                (Value::Num(d), Some((scale, mode))) if *op == BinOp::Mul && !whole => Value::Num(d.round(scale, mode)),
                (v, _) => v,
            }
        }
        Expr::IsNull(x, n) => Value::Bool((ev(x)? == Value::Null) != *n),
        Expr::In(x, l, n) => {
            let v = ev(x)?;
            let mut r = Some(false);
            for i in l {
                r = or(r, cmp_op(BinOp::Eq, &v, &ev(i)?));
            }
            truth(r.map(|b| b != *n))
        }
        Expr::Between(x, a, b, n) => {
            let v = ev(x)?;
            let r = and(cmp_op(BinOp::Ge, &v, &ev(a)?), cmp_op(BinOp::Le, &v, &ev(b)?));
            truth(r.map(|b| b != *n))
        }
        Expr::Cast { x, to, .. } => convert(ev(x)?, *to),
        Expr::Today(zone) => Value::Date(date_of(local_time(NOW, zone).ok_or(GiveUp)?)),
        Expr::AddDays(x, n) => match ev(x)? {
            Value::Date(s) => {
                let t = start_of_date(&s).ok_or(GiveUp)? + n * DAY;
                Value::Date(in_range(t).then(|| date_of(t)).ok_or(GiveUp)?)
            }
            v => v,
        },
        Expr::AddMonths(x, n) => match ev(x)? {
            Value::Date(s) => {
                let t = add_months(start_of_date(&s).ok_or(GiveUp)?, *n);
                Value::Date(in_range(t).then(|| date_of(t)).ok_or(GiveUp)?)
            }
            v => v,
        },
        Expr::StartOfDay(x, zone) => match ev(x)? {
            Value::Date(s) => Value::TimestampTz(start_of_date(&s).and_then(|t| from_local_time(t, zone)).ok_or(GiveUp)?),
            v => v,
        },
        Expr::FromUtc(x) => match ev(x)? {
            Value::Timestamp(t) => Value::TimestampTz(t),
            v => v,
        },
        Expr::Trunc(unit, x) => match ev(x)? {
            Value::Timestamp(t) => Value::Timestamp(truncate(t, *unit)),
            Value::Date(s) => Value::Date(date_of(truncate(start_of_date(&s).ok_or(GiveUp)?, *unit))),
            v => v,
        },
        Expr::AtZone(x, zone) => match ev(x)? {
            Value::TimestampTz(t) => Value::Timestamp(local_time(t, zone).ok_or(GiveUp)?),
            v => v,
        },
        Expr::Coalesce(l) => {
            for x in l {
                let v = ev(x)?;
                if v != Value::Null {
                    return Ok(v);
                }
            }
            Value::Null
        }
        Expr::Case(w, els) => {
            for (c, v) in w {
                if tri(c)? == Some(true) {
                    return ev(v);
                }
            }
            els.as_ref().map_or(Ok(Value::Null), |x| ev(x))?
        }
        Expr::Func(f, l) => call(f, l.iter().map(ev).collect::<R<_>>()?)?,
        Expr::Window(w) => {
            let (found, i) = env.windows.expect("window functions appear only in output columns");
            let (_, values) = found.iter().find(|(x, _)| *x == &**w).expect("calculated before");
            values[i].clone()
        }
        Expr::StringAgg(s) => {
            let mut found: Vec<(Row, String)> = vec![];
            for row in env.group.expect("aggregates appear only in aggregate queries") {
                let env = Env {
                    rounding: env.rounding,
                    row,
                    group: None,
                    windows: None,
                };
                let keys = s.order.iter().map(|o| eval(&o.expr, &env)).collect::<R<Row>>()?;
                if let Value::Text(x) = eval(&s.x, &env)?
                    && !(s.distinct && found.iter().any(|(_, y)| *y == x))
                {
                    found.push((keys, x));
                }
            }
            if found.is_empty() {
                return Ok(Value::Null);
            }
            // In a tie, the earlier row comes first
            found.sort_by(|(a, _), (b, _)| by_keys(&s.order, a, b));
            let texts: Vec<_> = found.into_iter().map(|(_, x)| x).collect();
            Value::Text(texts.join(&s.separator))
        }
        Expr::Agg(f, distinct, arg) => {
            let rows = env.group.expect("aggregates appear only in aggregate queries");
            let Some(arg) = arg else {
                return Ok(Value::Num(Dec::int(rows.len() as i64)));
            };
            let mut vals = vec![];
            for r in rows {
                let v = eval(
                    arg,
                    &Env {
                        rounding: env.rounding,
                        row: r,
                        group: None,
                        windows: None,
                    },
                )?;
                if v != Value::Null {
                    vals.push(v);
                }
            }
            if *distinct {
                let mut seen = HashSet::new();
                vals.retain(|v| seen.insert(v.clone()));
            }
            if *f == AggFunc::Count {
                return Ok(Value::Num(Dec::int(vals.len() as i64)));
            }
            let n = vals.len();
            let pick = |want: Ordering| {
                vals.iter()
                    .cloned()
                    .reduce(|a, b| if compare(&b, &a) == Some(want) { b } else { a })
                    .unwrap_or(Value::Null)
            };
            match f {
                AggFunc::Min => pick(Ordering::Less),
                AggFunc::Max => pick(Ordering::Greater),
                _ => {
                    let sum = vals
                        .iter()
                        .cloned()
                        .map(Ok)
                        .reduce(|a, b| arith(BinOp::Add, a?, b?))
                        .unwrap_or(Ok(Value::Null))?;
                    if *f == AggFunc::Avg && n > 0 {
                        arith(BinOp::Div, sum, Value::Num(Dec::int(n as i64)))?
                    } else {
                        sum
                    }
                }
            }
        }
    })
}

/// Compares the values of the keys in `order`
fn by_keys(order: &[Order], a: &Row, b: &Row) -> Ordering {
    let each = order.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) if o.nulls_first => Ordering::Less,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) if o.nulls_first => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        _ => {
            let c = compare(a, b).unwrap_or(Ordering::Equal);
            if o.desc { c.reverse() } else { c }
        }
    });
    each.fold(Ordering::Equal, Ordering::then)
}

/// The result of a window function for each row. In a tie, the earlier row comes first
fn window(w: &Window, rows: &[Vec<&Row>], rounding: Rounding) -> R<Vec<Value>> {
    let env = |row| Env {
        rounding,
        row,
        group: None,
        windows: None,
    };
    let mut groups: HashMap<Row, Vec<(Row, usize)>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let env = env(row);
        let part = w.partition.iter().map(|e| eval(e, &env)).collect::<R<Row>>()?;
        let keys = w.order.iter().map(|o| eval(&o.expr, &env)).collect::<R<Row>>()?;
        groups.entry(part).or_default().push((keys, i));
    }
    let order = |a: &Row, b: &Row| by_keys(&w.order, a, b);
    let mut out = vec![Value::Null; rows.len()];
    for mut g in groups.into_values() {
        g.sort_by(|(a, _), (b, _)| order(a, b));
        let end = g.len() as i64;
        // The position of the first row with the same order, and how many different ones there are so far
        let (mut first, mut different) = (0, 0);
        for n in 0..g.len() {
            if n == 0 || order(&g[n - 1].0, &g[n].0) != Ordering::Equal {
                (first, different) = (n, different + 1);
            }
            let row = g[n].1;
            let here = n as i64;
            out[row] = match &w.func {
                WindowFunc::RowNumber => Value::Num(Dec::int(here + 1)),
                WindowFunc::Rank { dense: true } => Value::Num(Dec::int(different)),
                WindowFunc::Rank { dense: false } => Value::Num(Dec::int(first as i64 + 1)),
                WindowFunc::Shift { x, by, default } => match usize::try_from(here + by).ok().and_then(|n| g.get(n)) {
                    Some((_, other)) => eval(x, &env(&rows[*other]))?,
                    None => default.as_ref().map_or(Ok(Value::Null), |d| eval(d, &env(&rows[row])))?,
                },
                WindowFunc::Agg(f, x) => {
                    let (from, to) = match w.frame {
                        Some(Frame { from, to }) => (from.map_or(0, |n| here + n), to.map_or(end, |n| here + n + 1)),
                        // Up to the last row with the same order
                        None => (
                            0,
                            n as i64 + g[n..].iter().take_while(|o| order(&o.0, &g[n].0) == Ordering::Equal).count() as i64,
                        ),
                    };
                    let (from, to) = (from.clamp(0, end), to.clamp(0, end));
                    let used = &g[from as usize..to.max(from) as usize];
                    let used: Vec<Vec<&Row>> = used.iter().map(|(_, i)| rows[*i].clone()).collect();
                    let group = Env {
                        group: Some(&used),
                        ..env(&[])
                    };
                    eval(&Expr::Agg(*f, false, x.clone().map(Box::new)), &group)?
                }
            };
        }
    }
    Ok(out)
}

/// For `exists` and `in`, whether the row has a match. For `not in`, whether something is equal or could be: NULL can be any value
fn has_match(t: &Table, l: &[&Row], right: &[Row], rounding: Rounding) -> R<bool> {
    for r in right {
        let mut row = l.to_vec();
        row.push(r);
        let env = Env {
            rounding,
            row: &row,
            group: None,
            windows: None,
        };
        let is_true = |e: &Option<Expr>| e.as_ref().map_or(Ok(true), |e| Ok(as_bool(eval(e, &env)?) == Some(true)));
        let found = match &t.not_in {
            None => is_true(&t.on)?,
            Some(n) => is_true(&n.filter)? && cmp_op(BinOp::Eq, &eval(&n.value, &env)?, &eval(&n.of, &env)?) != Some(false),
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Calculates one CTE or model
fn run(p: &Program, db: &Db, q: &Query, rounding: Rounding) -> R<Vec<Row>> {
    let nulls: Vec<Row> = q.tables.iter().map(|t| vec![Value::Null; p.rels[t.rel].cols.len()]).collect();
    let mut rows: Vec<Vec<&Row>> = vec![vec![]];
    for (i, t) in q.tables.iter().enumerate() {
        let right = db[t.rel].as_ref().expect("calculated in dependency order");
        if t.is_test() {
            let mut kept = vec![];
            for mut l in rows {
                let found = has_match(t, &l, right, rounding)?;
                // Only the `on` of this table uses its columns
                l.push(&nulls[i]);
                if found == (t.join == Some(JoinKind::Exists)) {
                    kept.push(l);
                }
            }
            rows = kept;
            continue;
        }
        let mut next = vec![];
        for l in &rows {
            let mut matched = false;
            for r in right {
                let mut row = l.clone();
                row.push(r);
                let ok = match &t.on {
                    None => true,
                    Some(on) => {
                        as_bool(eval(
                            on,
                            &Env {
                                rounding,
                                row: &row,
                                group: None,
                                windows: None,
                            },
                        )?) == Some(true)
                    }
                };
                if ok {
                    matched = true;
                    next.push(row);
                }
            }
            if !matched && t.join == Some(JoinKind::Left) {
                let mut row = l.clone();
                row.push(&nulls[i]);
                next.push(row);
            }
            if next.len() > MAX_ROWS {
                return Err(GiveUp);
            }
        }
        rows = next;
    }
    if let Some(w) = &q.where_ {
        let mut kept = vec![];
        for r in rows {
            if as_bool(eval(
                w,
                &Env {
                    rounding,
                    row: &r,
                    group: None,
                    windows: None,
                },
            )?) == Some(true)
            {
                kept.push(r);
            }
        }
        rows = kept;
    }
    let mut out = vec![];
    if q.is_aggregate() {
        let mut groups: Vec<Vec<Vec<&Row>>> = vec![];
        if q.group_by.is_empty() {
            groups.push(rows);
        } else {
            let mut index: HashMap<Row, usize> = HashMap::new();
            for r in rows {
                let key = q
                    .group_by
                    .iter()
                    .map(|k| {
                        eval(
                            k,
                            &Env {
                                rounding,
                                row: &r,
                                group: None,
                                windows: None,
                            },
                        )
                    })
                    .collect::<R<Row>>()?;
                let g = *index.entry(key).or_insert_with(|| {
                    groups.push(vec![]);
                    groups.len() - 1
                });
                groups[g].push(r);
            }
        }
        for g in &groups {
            let env = Env {
                rounding,
                row: g.first().map_or(&[], |r| &r[..]),
                group: Some(g),
                windows: None,
            };
            if let Some(h) = &q.having
                && as_bool(eval(h, &env)?) != Some(true)
            {
                continue;
            }
            out.push(q.items.iter().map(|e| eval(e, &env)).collect::<R<Row>>()?);
        }
    } else {
        let mut windows: Vec<Calculated> = vec![];
        for w in q.items.iter().chain(&q.qualify).flat_map(Expr::windows) {
            if !windows.iter().any(|(x, _)| *x == w) {
                windows.push((w, window(w, &rows, rounding)?));
            }
        }
        for (i, r) in rows.iter().enumerate() {
            let env = Env {
                rounding,
                row: r,
                group: None,
                windows: Some((&windows, i)),
            };
            if let Some(e) = &q.qualify
                && as_bool(eval(e, &env)?) != Some(true)
            {
                continue;
            }
            out.push(q.items.iter().map(|e| eval(e, &env)).collect::<R<Row>>()?);
        }
    }
    if q.distinct {
        let mut seen = HashSet::new();
        out.retain(|r| seen.insert(r.clone()));
    }
    Ok(out)
}

/// Calculates `rels`, in dependency order, from the data of the sources
pub fn compute(p: &Program, db: &mut Db, rels: &[RelId], rounding: Rounding) -> R<()> {
    for r in rels {
        if let Some(q) = p.rels[*r].query() {
            db[*r] = Some(run(p, db, q, rounding)?);
        } else if let Some((parts, op)) = p.rels[*r].parts() {
            let of = |x: &RelId| db[*x].as_ref().expect("calculated in dependency order");
            let mut rows = match op {
                SetOp::UnionAll | SetOp::Union => parts.iter().flat_map(of).cloned().collect(),
                SetOp::Except | SetOp::Intersect => {
                    let others: Vec<HashSet<&Row>> = parts[1..].iter().map(|x| of(x).iter().collect()).collect();
                    let mut rows = of(&parts[0]).clone();
                    rows.retain(|r| others.iter().all(|o| o.contains(r) == (op == SetOp::Intersect)));
                    rows
                }
            };
            if op != SetOp::UnionAll {
                let mut seen = HashSet::new();
                rows.retain(|r| seen.insert(r.clone()));
            }
            if rows.len() > MAX_ROWS {
                return Err(GiveUp);
            }
            db[*r] = Some(rows);
        }
    }
    Ok(())
}

/// The sum of a column. NULL if it has no value other than NULL
pub fn total(db: &Db, r: RelId, c: usize) -> R<Value> {
    let rows = db[r].as_ref().expect("already calculated");
    rows.iter()
        .map(|r| r[c].clone())
        .filter(|v| *v != Value::Null)
        .map(Ok)
        .reduce(|a, b| arith(BinOp::Add, a?, b?))
        .unwrap_or(Ok(Value::Null))
}

/// Whether no row violates the checks of the source. Like a CHECK constraint, NULL passes
pub fn check_holds(db: &Db, r: RelId, check: &Expr) -> R<bool> {
    for row in db[r].as_ref().expect("already calculated") {
        if as_bool(eval(
            check,
            &Env {
                rounding: None,
                row: &[row],
                group: None,
                windows: None,
            },
        )?) == Some(false)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a row passes a check of its source. None if only the database can tell
pub fn check_row(check: &Expr, row: &Row) -> Option<bool> {
    // The date here is not the real one
    if check.has_today() {
        return None;
    }
    let env = Env {
        rounding: None,
        row: &[row],
        group: None,
        windows: None,
    };
    eval(check, &env).ok().map(|v| as_bool(v) != Some(false))
}

/// The value of a condition that has only constants. The outer None means it cannot be calculated
pub fn constant_truth(e: &Expr) -> Option<Option<bool>> {
    // `today` is constant in one statement, but its value here means nothing
    if e.has_today() {
        return None;
    }
    let env = Env {
        rounding: None,
        row: &[],
        group: None,
        windows: None,
    };
    eval(e, &env).ok().map(as_bool)
}

/// Compares two constants
pub fn compare_constants(op: BinOp, a: &Expr, b: &Expr) -> Option<bool> {
    if a.has_today() || b.has_today() {
        return None;
    }
    let env = Env {
        rounding: None,
        row: &[],
        group: None,
        windows: None,
    };
    cmp_op(op, &eval(a, &env).ok()?, &eval(b, &env).ok()?)
}

/// Whether a contract holds on this data
pub fn holds(p: &Program, db: &Db, r: RelId, kind: &ClaimKind) -> R<bool> {
    let rows = db[r].as_ref().expect("already calculated");
    Ok(match kind {
        ClaimKind::Grain(g) => {
            let mut seen = HashSet::new();
            rows.iter().all(|r| seen.insert(g.iter().map(|c| &r[*c]).collect::<Vec<_>>()))
        }
        ClaimKind::SumEq(c, t, j) => total(db, r, *c)? == total(db, *t, *j)?,
        ClaimKind::All(t, cond) => {
            let q = p.rels[r].query().expect("not a union").used_rows(p.rels[*t].cols.len());
            let mut count: HashMap<Row, i64> = HashMap::new();
            for row in run(p, db, &q, None)? {
                *count.entry(row).or_default() += 1;
            }
            for row in db[*t].as_ref().expect("already calculated") {
                let env = Env {
                    rounding: None,
                    row: &[row],
                    group: None,
                    windows: None,
                };
                if cond.as_ref().map_or(Ok(Some(true)), |c| eval(c, &env).map(as_bool))? == Some(true) {
                    *count.entry(row.clone()).or_default() -= 1;
                }
            }
            count.values().all(|n| *n == 0)
        }
        ClaimKind::References(c, t, j) => {
            let other: HashSet<_> = db[*t].as_ref().expect("already calculated").iter().map(|r| &r[*j]).collect();
            rows.iter().all(|r| r[*c] == Value::Null || other.contains(&r[*c]))
        }
        ClaimKind::Covers(c, t, j) => {
            let own: HashSet<_> = rows.iter().map(|r| &r[*c]).collect();
            let other = db[*t].as_ref().expect("already calculated");
            other.iter().all(|r| r[*j] == Value::Null || own.contains(&r[*j]))
        }
        _ => {
            let cond = kind.row_condition().expect("a contract on single rows");
            for r in rows {
                let is_true = |e: &Expr| {
                    Ok(as_bool(eval(
                        e,
                        &Env {
                            rounding: None,
                            row: &[r],
                            group: None,
                            windows: None,
                        },
                    )?) == Some(true))
                };
                if kind.when().map_or(Ok(true), is_true)? && !is_true(&cond)? {
                    return Ok(false);
                }
            }
            true
        }
    })
}
