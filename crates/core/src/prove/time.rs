//! Ranges of dates and times, and contracts that a query uses exactly the rows of a period.
//!
//! A comparison of a date or time with a fixed one becomes a half-open range `lo <= x < hi`. Conditions that are written in different
//! ways, such as `cast(t at time zone 'Asia/Tokyo' as date) = date '2026-01-05'` and a range of `t`, become the same range of `t`.

use super::*;
use sqpt_syntax::time::{
    DAY, Unit, add_months, clear_days_since, date_of, from_local_time, is_month_start, local_time, round_up, start_of_date, truncate,
};

/// `today` is never before this date. Rules about time zones that hold from an earlier year also hold for `today`
const TODAY_IS_AFTER: &str = "2026-01-01";

/// A fixed date or time. Two of them can be compared if they start from the same calendar and are in the same time zone
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Point {
    /// Counts from the start of the period in which today is in this time zone, instead of from 1970-01-01.
    /// `Unit::Day` is today itself
    base: Option<(String, Unit)>,
    /// Added first. Only if the base is a month, quarter or year
    months: i64,
    micros: i64,
    /// The point in time at which a clock in this time zone shows the time above
    zone: Option<String>,
    /// The first moment after the time above
    after: bool,
}

/// The two ends of a range. The start is in the range, the end is not. None if there is no limit
type Ends = (Option<Point>, Option<Point>);

/// The number of months in a period. None for weeks and shorter
fn months_in(unit: Unit) -> Option<i64> {
    match unit {
        Unit::Year => Some(12),
        Unit::Quarter => Some(3),
        Unit::Month => Some(1),
        _ => None,
    }
}

/// The least and the most days in a number of months in a row
fn days_in(months: i64) -> (i64, i64) {
    let (a, b) = (28 * months, 31 * months);
    (a.min(b), a.max(b))
}

impl Point {
    fn fixed(micros: i64) -> Point {
        Point {
            base: None,
            months: 0,
            micros,
            zone: None,
            after: false,
        }
    }

    /// None if `e` is not fixed, or if this module cannot say when it is
    fn of(e: &Expr, fault: Fault) -> Option<Point> {
        let of = |e| Point::of(e, fault);
        match e {
            Expr::Date(s) => Some(Point::fixed(start_of_date(s)?)),
            Expr::Timestamp(t) | Expr::TimestampTz(t) => Some(Point::fixed(*t)),
            Expr::Today(zone) => Some(Point {
                base: Some((zone.clone(), Unit::Day)),
                ..Point::fixed(0)
            }),
            Expr::AddDays(x, n) => Some(of(x)?.plus(n * DAY)),
            Expr::AddMonths(x, _) if fault == Fault::IgnoresMonths => of(x),
            Expr::AddMonths(x, n) => of(x)?.plus_months(*n),
            Expr::Trunc(_, x) if fault == Fault::TruncKeepsToday && matches!(**x, Expr::Today(_)) => of(x),
            Expr::Trunc(unit, x) => of(x)?.truncated(*unit),
            Expr::StartOfDay(x, zone) => of(x)?.at_clock(zone),
            _ => None,
        }
    }

    fn plus(self, micros: i64) -> Point {
        Point {
            micros: self.micros + micros,
            ..self
        }
    }

    /// Only for the start of a month
    fn plus_months(self, n: i64) -> Option<Point> {
        if self.is_plain() {
            return is_month_start(self.micros).then(|| Point::fixed(add_months(self.micros, n)));
        }
        let of_months = self.base.as_ref().is_some_and(|(_, u)| months_in(*u).is_some());
        (of_months && self.micros == 0 && self.zone.is_none() && !self.after).then(|| Point {
            months: self.months + n,
            ..self
        })
    }

    fn is_plain(&self) -> bool {
        self.base.is_none() && self.zone.is_none() && !self.after
    }

    /// The start of the period that this is in. None if it depends on what day today is
    fn truncated(&self, unit: Unit) -> Option<Point> {
        if self.is_plain() {
            return Some(Point::fixed(truncate(self.micros, unit)));
        }
        let (zone, base) = self.base.as_ref()?;
        if self.zone.is_some() || self.after || self.micros % DAY != 0 {
            return None;
        }
        // The order of units is from the largest to the smallest
        if unit >= Unit::Day {
            return Some(self.clone());
        }
        let days = self.micros / DAY;
        let start = |unit, months, days: i64| {
            Some(Point {
                base: Some((zone.clone(), unit)),
                months,
                ..Point::fixed(days * DAY)
            })
        };
        let Some(size) = months_in(unit) else {
            return match base {
                Unit::Day if days % 7 == 0 => start(Unit::Week, 0, days),
                Unit::Week => start(Unit::Week, 0, days.div_euclid(7) * 7),
                _ => None,
            };
        };
        if *base == Unit::Day && days == 0 {
            return start(unit, 0, 0);
        }
        let base_size = months_in(*base)?;
        // Every month has 28 days or more
        let months = match days {
            0..28 => self.months,
            -28..0 => self.months - 1,
            _ => return None,
        };
        if size <= base_size {
            start(*base, months.div_euclid(size) * size, 0)
        } else {
            // The first months of a quarter and a year are not known, but this month is in this year
            (months == 0).then(|| start(unit, 0, 0))?
        }
    }

    /// The first start of a period that is not before this
    fn rounded_up(&self, unit: Unit) -> Option<Point> {
        if self.is_plain() {
            return Some(Point::fixed(round_up(self.micros, unit)));
        }
        let start = self.truncated(unit)?;
        if start == *self {
            return Some(start);
        }
        if !start.before(self) {
            return None;
        }
        Some(match months_in(unit) {
            Some(n) => Point {
                months: start.months + n,
                ..start
            },
            None => start.plus(7 * DAY),
        })
    }

    /// The first point in time at which a clock in the time zone shows this time or a later one. In some zones and years, some days do not
    /// start at one clear point in time. The time of a clock then does not say whether a point in time is on that day or before it
    fn at_clock(self, zone: &str) -> Option<Point> {
        let first = match &self.base {
            // The earliest week starts before the earliest day
            Some((_, unit)) => {
                let week = if *unit == Unit::Week { 6 * DAY } else { 0 };
                add_months(start_of_date(TODAY_IS_AFTER)?, self.months) - week + self.micros
            }
            None => self.micros,
        };
        if first < clear_days_since(zone)? {
            return None;
        }
        // If the offset is known, use it, so that it can be compared with constants
        if self.base.is_none()
            && let Some(t) = from_local_time(self.micros, zone)
        {
            return Some(Point::fixed(t));
        }
        // Clocks can be set back during a day, so only the start of the day is clear
        if self.micros % DAY != 0 || self.after || self.zone.is_some() {
            return None;
        }
        Some(Point {
            zone: Some(zone.into()),
            ..self
        })
    }

    /// The least and the most days from today to the start of the period, with the months. Only if there is a base
    fn days_from_today(&self) -> Option<(i64, i64)> {
        let (_, unit) = self.base.as_ref()?;
        let longest = match unit {
            Unit::Year => 366,
            Unit::Quarter => 92,
            Unit::Month => 31,
            Unit::Week => 7,
            _ => 1,
        };
        Some(match months_in(*unit) {
            // The next period starts after today
            Some(n) if self.months >= n => {
                let (least, most) = days_in(self.months - n);
                (1 + least, longest + most)
            }
            _ => {
                let (least, most) = days_in(self.months);
                (1 - longest + least, most)
            }
        })
    }

    /// The least time from this to `o`
    fn least_until(&self, o: &Point) -> Option<i64> {
        if self.zone != o.zone {
            return None;
        }
        let days = match (&self.base, &o.base) {
            (None, None) => 0,
            (Some((x, a)), Some((y, b))) if x == y => match (months_in(*a), months_in(*b)) {
                // The start of the month is in the same quarter and year, so it is 0 to 2 months after the start of the quarter
                (Some(n), Some(m)) => days_in((n - m).min(0) + o.months - self.months).0,
                _ if a == b => 0,
                _ => o.days_from_today()?.0 - self.days_from_today()?.1,
            },
            _ => return None,
        };
        Some(days * DAY + o.micros - self.micros)
    }

    /// Whether it is certainly not later than `o`
    fn up_to(&self, o: &Point) -> bool {
        self.least_until(o).is_some_and(|t| t > 0 || t == 0 && self.after <= o.after)
    }

    /// Whether it is certainly earlier than `o`
    fn before(&self, o: &Point) -> bool {
        self.least_until(o).is_some_and(|t| t > 0 || t == 0 && !self.after && o.after)
    }
}

/// The range of values of a type that satisfy a comparison
fn ends(op: BinOp, p: Point, ty: Type) -> Option<Ends> {
    // The first value after `p`
    let next = match ty {
        Type::Date => p.clone().plus(DAY),
        _ if p.is_plain() => p.clone().plus(1),
        _ => Point { after: true, ..p.clone() },
    };
    Some(match op {
        BinOp::Eq => (Some(p), Some(next)),
        BinOp::Ge => (Some(p), None),
        BinOp::Gt => (Some(next), None),
        BinOp::Lt => (None, Some(p)),
        BinOp::Le => (None, Some(next)),
        _ => return None,
    })
}

/// Applies `f` to both ends. None if it does not work for one of them
fn each(ends: &Ends, f: impl Fn(&Point) -> Option<Point>) -> Option<Ends> {
    let one = |p: &Option<Point>| match p {
        Some(p) => f(p).map(Some),
        None => Some(None),
    };
    Some((one(&ends.0)?, one(&ends.1)?))
}

/// Turns a range of a calculated value into a range of the value that it is calculated from, as far as possible
fn inside(e: &Expr, ends: Ends, fault: Fault) -> (&Expr, Ends) {
    let (x, next) = match e {
        Expr::AddDays(x, n) => (&**x, each(&ends, |p| Some(p.clone().plus(-n * DAY)))),
        // `x` is the start of a month
        Expr::AddMonths(x, n) => (&**x, each(&ends, |p| p.rounded_up(Unit::Month)?.plus_months(-n))),
        // `date_trunc(x) >= p` if `x` is not before the first period that starts at `p` or later
        Expr::Trunc(unit, x) => (&**x, each(&ends, |p| p.rounded_up(*unit))),
        Expr::Cast {
            x,
            from: Type::Timestamp,
            to: Type::Date,
            ..
        } => (&**x, Some(ends.clone())),
        Expr::AtZone(x, zone) => {
            let zone = if fault == Fault::DayIgnoresZone { "UTC" } else { zone };
            (&**x, each(&ends, |p| p.clone().at_clock(zone)))
        }
        Expr::FromUtc(x) => (&**x, each(&ends, |p| p.is_plain().then(|| p.clone()))),
        _ => return (e, ends),
    };
    match next {
        Some(next) => inside(x, next, fault),
        None => (e, ends),
    }
}

impl<'a> Prover<'a> {
    fn is_time(&self, e: &Expr) -> bool {
        matches!(self.ty(e), Some(Type::Date | Type::Timestamp | Type::TimestampTz))
    }

    /// The expression that a comparison with a fixed date or time is about, and the range in which it is true
    fn period<'e>(&self, op: BinOp, a: &'e Expr, b: &'e Expr) -> Option<(&'e Expr, Ends)> {
        let (op, x, p) = match (Point::of(a, self.fault), Point::of(b, self.fault)) {
            (None, Some(p)) => (op, a, p),
            (Some(p), None) => (op.flip(), b, p),
            _ => return None,
        };
        let op = if self.fault == Fault::PeriodIncludesEnd && op == BinOp::Le {
            BinOp::Lt
        } else {
            op
        };
        Some(inside(x, ends(op, p, self.ty(x)?)?, self.fault))
    }

    /// The known limits of `x`: (starts, ends)
    #[allow(clippy::type_complexity)] // Two lists of the same form
    fn limits(&self, x: &Expr) -> (Vec<(Point, Deps)>, Vec<(Point, Deps)>) {
        let (mut los, mut his) = (vec![], vec![]);
        for (e, is_true, deps) in &self.truths {
            if let Expr::Bin(op, a, b) = e
                && *is_true
                && op.is_comparison()
                && let Some((y, (lo, hi))) = self.period(*op, a, b)
                && x == y
            {
                los.extend(lo.map(|p| (p, deps.clone())));
                his.extend(hi.map(|p| (p, deps.clone())));
            }
        }
        if let Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) = x {
            let (more_los, more_his) = self.limits(a);
            los.extend(more_los);
            his.extend(more_his);
        }
        (los, his)
    }

    /// What is known about a comparison of dates or times: (always true if not NULL, never true)
    pub(super) fn compare_times(&self, op: BinOp, a: &Expr, b: &Expr) -> (Option<Deps>, Option<Deps>) {
        if !self.is_time(a) {
            return (None, None);
        }
        if op == BinOp::Ne {
            let (always, never) = self.compare_times(BinOp::Eq, a, b);
            return (never, always);
        }
        if let (Some(p), Some(q)) = (Point::of(a, self.fault), Point::of(b, self.fault)) {
            // The starts of two different days could be the same point in time only if a day was skipped, which `at_clock` rules out
            let known = |x: bool| x.then(Deps::new);
            let (le, ge, lt, gt) = (p.up_to(&q), q.up_to(&p), p.before(&q), q.before(&p));
            return match op {
                BinOp::Eq => (known(le && ge), known(lt || gt)),
                BinOp::Le => (known(le), known(gt)),
                BinOp::Ge => (known(ge), known(lt)),
                BinOp::Lt => (known(lt), known(ge)),
                _ => (known(gt), known(le)),
            };
        }
        let Some((x, (lo, hi))) = self.period(op, a, b) else {
            return (None, None);
        };
        let (los, his) = self.limits(x);
        let least = |v: &[(Point, Deps)], ok: &dyn Fn(&Point) -> bool| {
            v.iter().filter(|(p, _)| ok(p)).map(|(_, d)| d.clone()).min_by_key(Deps::len)
        };
        let above = lo.as_ref().map_or(Some(Deps::new()), |lo| least(&los, &|p| lo.up_to(p)));
        let below = hi.as_ref().map_or(Some(Deps::new()), |hi| least(&his, &|p| p.up_to(hi)));
        let always = above.zip(below).map(|(a, b)| &a | &b);
        let too_late = hi.as_ref().and_then(|hi| least(&los, &|p| hi.up_to(p)));
        let too_early = lo.as_ref().and_then(|lo| least(&his, &|p| p.up_to(lo)));
        (always, better(too_late, too_early))
    }

    /// The possible dates, if both ends of the range are known and there are at most `max`
    pub(super) fn dates(&self, e: &Expr, max: i64) -> Option<Domain> {
        let (x, zone) = match e {
            Expr::Cast {
                x,
                from: Type::Timestamp,
                to: Type::Date,
                ..
            } => match &**x {
                Expr::AtZone(y, zone) => (&**y, Some(zone)),
                y => (y, None),
            },
            e => (e, None),
        };
        // The date on which a clock in the time zone shows this point in time
        let local = |p: &Point| match (zone, &p.zone) {
            _ if p.base.is_some() || p.after => None,
            (None, None) => Some(p.micros),
            (Some(z), None) => local_time(p.micros, z),
            (Some(z), Some(y)) if z == y => Some(p.micros),
            _ => None,
        };
        let (los, his) = self.limits(x);
        let find = |v: Vec<(Point, Deps)>| v.into_iter().filter_map(|(p, d)| Some((local(&p)?, d)));
        let (lo, d) = find(los).max_by_key(|(t, d)| (*t, std::cmp::Reverse(d.len())))?;
        let (hi, f) = find(his).min_by_key(|(t, d)| (*t, d.len()))?;
        let (first, end) = (lo.div_euclid(DAY), (hi - 1).div_euclid(DAY) + 1);
        if end - first > max {
            return None;
        }
        Some(((first..end).map(|n| Expr::Date(date_of(n * DAY))).collect(), &d | &f))
    }

    /// A contract that compares dates or times
    pub(super) fn time_claim(&self, when: Option<&Expr>, e: &Expr) -> Outcome {
        let item = |e: &Expr| {
            e.replace(&|x| {
                if let Expr::Col(_, c) = x {
                    Some(self.q.items[*c].clone())
                } else {
                    None
                }
            })
        };
        let mut p = self.clone();
        if let Some(a) = when {
            p.assume(&item(a), &Deps::new());
        }
        p.settle();
        p.settle();
        let e = item(e);
        let truth = p.truth(&e);
        if truth.certain() {
            return Outcome::Proven(truth.deps);
        }
        let null = e.children().into_iter().find(|x| p.non_null(x).is_none());
        Outcome::Unproven(vec![match null {
            Some(x) if !truth.f => format!("`{}` can be NULL{}", p.p.show(p.q, x), p.null_hint(x)),
            _ => format!("the conditions of the query do not limit it to `{}`", p.p.show(p.q, &e)),
        }])
    }

    /// Whether the query uses each row of the first table where `cond` is true exactly once, and no others
    pub(super) fn uses_all(&self, cond: Option<&Expr>) -> Outcome {
        let head = self.label(0);
        let (mut deps, mut why) = self.keeps_rows("so it is used more than once");
        let wanted: Vec<&Expr> = cond.iter().flat_map(|c| c.conjuncts()).collect();
        let filters: Vec<&Expr> = self.q.where_.iter().flat_map(Expr::conjuncts).collect();

        // No row is missing: where `cond` is true, all conditions of the query are true.
        // Starts from the rows before WHERE, because a removed row is just what this looks for
        let mut p = Prover {
            product_scale: self.product_scale,
            fault: self.fault,
            ..Prover::unfiltered(self.p, self.q, self.all)
        };
        wanted.iter().for_each(|c| p.assume(c, &Deps::new()));
        p.apply_upstream();
        p.settle();
        p.settle();
        for f in filters.iter().filter(|_| self.fault != Fault::AllIgnoresMissing) {
            let truth = p.truth(f);
            if truth.certain() {
                deps.extend(truth.deps);
            } else {
                why.push(format!(
                    "`{}` can remove rows of {head} that should be used",
                    self.p.show(self.q, f)
                ));
            }
        }

        // No other row is used: in the rows of the query, `cond` is true
        let mut p = self.clone();
        p.settle();
        p.settle();
        for c in wanted.iter().filter(|_| self.fault != Fault::AllIgnoresExtra) {
            let truth = p.truth(c);
            if truth.certain() {
                deps.extend(truth.deps);
            } else {
                why.push(format!("rows of {head} where `{}` is not true can be used", self.p.show(self.q, c)));
            }
        }
        if why.is_empty() {
            Outcome::Proven(deps)
        } else {
            Outcome::Unproven(why)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::{Value, fixed_value};

    /// What is known about two dates must be true whatever day today is. The random tests only know one day
    #[test]
    fn order_on_every_day() {
        let units = [Unit::Year, Unit::Quarter, Unit::Month, Unit::Week];
        let today = || Box::new(Expr::Today("UTC".into()));
        let mut dates = vec![*today()];
        for unit in units {
            let start = Expr::Trunc(unit, today());
            if unit <= Unit::Month {
                dates.extend([-13, -12, -4, -3, -2, -1, 1, 2, 3, 4, 12].map(|n| Expr::AddMonths(Box::new(start.clone()), n)));
            }
            dates.push(start);
        }
        for n in [-31, -28, -7, -6, -1, 1, 7, 27, 28, 31] {
            dates.extend(dates.clone().into_iter().take(41).map(|e| Expr::AddDays(Box::new(e), n)));
        }
        for unit in units {
            dates.extend(dates.clone().into_iter().step_by(5).map(|e| Expr::Trunc(unit, Box::new(e))));
        }
        let points: Vec<(&Expr, Point)> = dates.iter().filter_map(|e| Some((e, Point::of(e, Fault::None)?))).collect();
        assert!(points.len() > 400, "{}", points.len());
        let ups: Vec<_> = units
            .iter()
            .flat_map(|u| points.iter().map(move |(_, p)| p.rounded_up(*u)))
            .collect();
        assert!(ups.iter().flatten().count() > 400);

        // Compare on a sample of days only what is known, so collect it first
        let mut known = vec![];
        for (i, (_, p)) in points.iter().enumerate() {
            for (j, (_, q)) in points.iter().enumerate() {
                if p.before(q) {
                    known.push((i, j, false));
                } else if p.up_to(q) {
                    known.push((i, j, true));
                }
            }
        }
        assert!(known.len() > points.len() * points.len() / 3, "{}", known.len());
        let first = start_of_date("2026-01-01").unwrap() / DAY;
        // 2028 is a leap year
        for day in first..first + 7 * 365 {
            let now = Expr::Date(date_of(day * DAY));
            let value = |e: &Expr| match fixed_value(&e.replace(&|x| matches!(x, Expr::Today(_)).then(|| now.clone()))) {
                Some(Value::Date(s)) => start_of_date(&s).unwrap(),
                v => panic!("{e:?}: {v:?}"),
            };
            let values: Vec<i64> = points.iter().map(|(e, _)| value(e)).collect();
            for &(i, j, equal) in &known {
                assert!(
                    values[i] < values[j] || equal && values[i] == values[j],
                    "{now:?}: {:?} and {:?}",
                    points[i].0,
                    points[j].0
                );
            }
            for (k, up) in ups.iter().enumerate() {
                let Some(up) = up else { continue };
                let (unit, i) = (units[k / points.len()], k % points.len());
                assert_eq!(
                    actual(up, day * DAY),
                    round_up(values[i], unit),
                    "{now:?}: {unit:?} {:?}",
                    points[i].0
                );
            }
        }
    }

    fn actual(p: &Point, today: i64) -> i64 {
        let start = truncate(today, p.base.as_ref().unwrap().1);
        (if p.months == 0 { start } else { add_months(start, p.months) }) + p.micros
    }
}
