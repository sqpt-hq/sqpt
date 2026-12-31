//! Ranges of dates and times, and contracts that a query uses exactly the rows of a period.
//!
//! A comparison of a date or time with a fixed one becomes a half-open range `lo <= x < hi`. Conditions that are written in different
//! ways, such as `cast(t at time zone 'Asia/Tokyo' as date) = date '2026-01-05'` and a range of `t`, become the same range of `t`.

use super::*;
use sqpt_syntax::time::*;

/// `today` is never before this date. Rules about time zones that hold from an earlier year also hold for `today`
const TODAY_IS_AFTER: &str = "2026-01-01";

/// A fixed date or time. Two of them can be compared only if they differ in nothing but `micros` and `after`
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Point {
    /// Counts from the date today in this time zone, instead of from 1970-01-01
    today: Option<String>,
    micros: i64,
    /// The point in time at which a clock in this time zone shows the time above
    zone: Option<String>,
    /// The first moment after the time above
    after: bool,
}

/// The two ends of a range. The start is in the range, the end is not. None if there is no limit
type Ends = (Option<Point>, Option<Point>);

impl Point {
    fn fixed(micros: i64) -> Point {
        Point {
            today: None,
            micros,
            zone: None,
            after: false,
        }
    }

    /// None if `e` is not fixed, or if this module cannot say when it is
    fn of(e: &Expr) -> Option<Point> {
        match e {
            Expr::Date(s) => Some(Point::fixed(start_of_date(s)?)),
            Expr::Timestamp(t) | Expr::TimestampTz(t) => Some(Point::fixed(*t)),
            Expr::Today(zone) => Some(Point {
                today: Some(zone.clone()),
                ..Point::fixed(0)
            }),
            Expr::AddDays(x, n) => Some(Point::of(x)?.plus(n * DAY)),
            Expr::StartOfDay(x, zone) => Point::of(x)?.at_clock(zone),
            _ => None,
        }
    }

    fn plus(self, micros: i64) -> Point {
        Point {
            micros: self.micros + micros,
            ..self
        }
    }

    fn is_plain(&self) -> bool {
        self.today.is_none() && self.zone.is_none() && !self.after
    }

    /// The first point in time at which a clock in the time zone shows this time or a later one. In some zones and years, some days do not
    /// start at one clear point in time. The time of a clock then does not say whether a point in time is on that day or before it
    fn at_clock(self, zone: &str) -> Option<Point> {
        let first = match self.today {
            Some(_) => start_of_date(TODAY_IS_AFTER)? + self.micros,
            None => self.micros,
        };
        if first < clear_days_since(zone)? {
            return None;
        }
        // If the offset is known, use it, so that it can be compared with constants
        if self.today.is_none()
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

    /// Whether it is certainly not later than `o`. Not the same as `o < self` being false
    fn up_to(&self, o: &Point) -> bool {
        self.today == o.today && self.zone == o.zone && (self.micros, self.after) <= (o.micros, o.after)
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
        // `date_trunc(x) >= p` if `x` is not before the first period that starts at `p` or later
        Expr::Trunc(unit, x) => (&**x, each(&ends, |p| p.is_plain().then(|| Point::fixed(round_up(p.micros, *unit))))),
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
        let (op, x, p) = match (Point::of(a), Point::of(b)) {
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
        if let (Some(p), Some(q)) = (Point::of(a), Point::of(b)) {
            // The starts of two different days could be the same point in time only if a day was skipped, which `at_clock` rules out
            let (le, ge) = (p.up_to(&q), q.up_to(&p));
            let known = |x: bool| x.then(Deps::new);
            return match op {
                _ if !le && !ge => (None, None),
                BinOp::Eq => (known(le && ge), known(!(le && ge))),
                BinOp::Le => (known(le), known(!le)),
                BinOp::Ge => (known(ge), known(!ge)),
                BinOp::Lt => (known(!ge), known(ge)),
                _ => (known(!le), known(le)),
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
            _ if p.today.is_some() || p.after => None,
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
