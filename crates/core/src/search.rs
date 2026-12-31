//! The counterexample search. Creates small data that satisfies the assumptions and looks for a violated contract.

use crate::eval::{Db, GiveUp, NOW, PatternPart, Row, Value, check_holds, compute, fixed_value, holds, pattern_parts, total};
use crate::ir::*;
use sqpt_syntax::Dec;
use sqpt_syntax::ast::Type;
use sqpt_syntax::time::{DAY, HOUR, Unit, date_of, format_timestamp, parse_timestamp, start_of_date, truncate};

/// Reproducible random numbers (splitmix64)
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

/// Candidate values for each type, including the constants in the queries and contracts and the values next to them
pub struct Pool {
    ints: Vec<Value>,
    decimals: Vec<Value>,
    texts: Vec<Value>,
    dates: Vec<Value>,
    timestamps: Vec<Value>,
    /// The values of timestamptz
    points: Vec<Value>,
}

impl Pool {
    pub fn new(p: &Program, rels: &[RelId]) -> Pool {
        let mut nums: Vec<Dec> = [1, 2, 0, -1, 3].map(Dec::int).to_vec();
        nums.push(Dec::new(5, 1).unwrap());
        let mut texts = vec!["a".to_string(), "b".into()];
        let mut dates = vec!["2024-01-01".to_string(), "2024-01-02".into()];
        // Times on the same day in UTC but on different days in Tokyo, so that a wrong time zone is found
        let start = start_of_date("2024-01-01").expect("a date");
        let mut times = vec![start, start + 15 * HOUR, start + 24 * HOUR];
        // Texts that can be converted come first, so that data that satisfies a `check` on a conversion is found
        let mut converted: Vec<&str> = vec![];
        let mut numeric = false;
        fn walk(e: &Expr, f: &mut impl FnMut(&Expr)) {
            f(e);
            e.children().into_iter().for_each(|c| walk(c, f));
        }
        let mut add = |e: &Expr| match e {
            // Such as the start of last month, and the days next to it
            Expr::Trunc(..) | Expr::AddMonths(..) | Expr::AddDays(..)
                if e.has_today()
                    && let Some(Value::Date(s)) = fixed_value(e)
                    && let Some(t) = start_of_date(&s) =>
            {
                dates.extend([0, 1, -1].map(|n| date_of(t + n * DAY)));
                times.extend([0, -1].map(|n| t - 9 * HOUR + n));
                times.extend([t, t - 1]);
            }
            Expr::Num { value, .. } => {
                nums.extend([Some(*value), value.add(Dec::ONE), value.sub(Dec::ONE)].into_iter().flatten());
            }
            Expr::Str(s) => texts.push(s.clone()),
            Expr::Func(Func::Lower | Func::Upper, _) => texts.push("A".into()),
            Expr::Func(Func::Trim, _) => texts.push(" a".into()),
            Expr::Func(Func::Substring(..), _) => texts.push("ab".into()),
            // Texts that match, and nearly match
            Expr::Func(Func::Like(escape), l) if let Expr::Str(p) = &l[1] => {
                let parts = pattern_parts(p, *escape).expect("already checked");
                let text = |any: &str| {
                    let part = |p: &PatternPart| match p {
                        PatternPart::Any => any.to_string(),
                        PatternPart::One => "b".into(),
                        PatternPart::Char(c) => c.to_string(),
                    };
                    parts.iter().map(part).collect::<String>()
                };
                texts.extend([text(""), text("x"), text("").to_uppercase(), text("") + "x"]);
            }
            // Rounded down to 0, and up to the next number
            Expr::Func(Func::Round(_), _) => nums.extend([Dec::new(4, 1), Dec::new(-5, 1), Dec::new(25, 1)].into_iter().flatten()),
            Expr::Func(Func::Remainder(n), _) => nums.extend([n - 1, *n, n + 1, 1 - n].map(Dec::int)),
            // The second one is a Sunday
            Expr::Func(Func::Extract(_), _) => dates.extend(["2024-05-31", "2023-12-31"].map(String::from)),
            Expr::Date(s) => {
                dates.push(s.clone());
                times.extend(
                    start_of_date(s)
                        .iter()
                        .flat_map(|t| [*t, t - 9 * HOUR, t + DAY, t + DAY - 9 * HOUR]),
                );
            }
            // Days around today, and the moments around the start of each. The last one is a common mistake: after 23:59:59
            Expr::Today(_) => {
                let today = truncate(NOW, Unit::Day);
                dates.extend((-1..3).map(|n| date_of(today + n * DAY)));
                times.extend((0..3).flat_map(|n| [0, 1, -1, -500_000].map(|m| today + n * DAY - 9 * HOUR + m)));
            }
            // In the same year, but in another month
            Expr::Trunc(..) => {
                dates.push("2024-02-01".into());
                times.extend(start_of_date("2024-02-01"));
            }
            Expr::Timestamp(t) => times.extend([*t, t - 9 * HOUR, t + 1, t - 9 * HOUR + 500_000]),
            Expr::TimestampTz(t) => times.extend([*t, t + 1, t - 1, t + 500_000]),
            Expr::Cast { from: Type::Text, to, .. } => {
                numeric |= *to != Type::Date;
                converted.extend(match to {
                    Type::Date => ["2024-01-01", "2024-01-02", "2024-02-30", "20240101"],
                    Type::Int => ["1", "01", "-2", " 1"],
                    _ => ["1", "1.0", "-0.5", "1e3"],
                });
            }
            _ => {}
        };
        for r in rels {
            let rel = &p.rels[*r];
            if let RelKind::Source { checks, .. } = &rel.kind {
                checks.iter().for_each(|e| walk(e, &mut add));
            }
            if let Some(q) = rel.query() {
                let on = q.tables.iter().filter_map(|t| t.on.as_ref());
                q.items
                    .iter()
                    .chain(on)
                    .chain(&q.where_)
                    .chain(&q.group_by)
                    .chain(&q.having)
                    .for_each(|e| walk(e, &mut add));
            }
            for c in &rel.claims {
                c.kind.conditions().iter().for_each(|e| walk(e, &mut add));
            }
        }
        fn uniq<T: PartialEq>(v: Vec<T>) -> Vec<T> {
            v.into_iter().fold(vec![], |mut o, x| {
                if !o.contains(&x) {
                    o.push(x);
                }
                o
            })
        }
        let nums = uniq(nums);
        // Not the times before year 1 or after 9999 that the hours above can lead to
        let times: Vec<i64> = uniq(times)
            .into_iter()
            .filter(|t| parse_timestamp(&format_timestamp(*t)) == Some(*t))
            .collect();
        // The numbers in the queries and contracts can be written as text too
        let written = nums.iter().filter(|_| numeric).map(Dec::to_string);
        // The last one is a text that the query does not mention
        let texts = converted.into_iter().map(String::from).chain(texts).chain(written);
        let texts = texts.chain(["c".to_string()]).collect();
        Pool {
            ints: nums.iter().filter(|d| d.is_int()).map(|d| Value::Num(*d)).collect(),
            decimals: nums.iter().map(|d| Value::Num(*d)).collect(),
            texts: uniq(texts).into_iter().map(Value::Text).collect(),
            dates: uniq(dates).into_iter().map(Value::Date).collect(),
            timestamps: times.iter().map(|t| Value::Timestamp(*t)).collect(),
            points: times.iter().map(|t| Value::TimestampTz(*t)).collect(),
        }
    }

    fn value(&self, ty: Type, rng: &mut Rng) -> Value {
        let v = match ty {
            Type::Int => &self.ints,
            Type::Decimal | Type::Float => &self.decimals,
            Type::Text => &self.texts,
            Type::Date => &self.dates,
            Type::Timestamp => &self.timestamps,
            Type::TimestampTz => &self.points,
            Type::Bool => return Value::Bool(rng.chance(50)),
        };
        // Use the first few values more often, so that joins find matches
        if rng.chance(60) {
            v[rng.below(v.len().min(2))].clone()
        } else {
            rng.pick(v).clone()
        }
    }
}

/// Whether the data satisfies the declarations of the source
fn valid_source(db: &Db, p: &Program, r: RelId) -> Result<bool, GiveUp> {
    let RelKind::Source {
        grain,
        not_null,
        checks,
        references,
        ..
    } = &p.rels[r].kind
    else {
        return Ok(true);
    };
    for (c, n) in not_null.iter().enumerate() {
        if *n && !holds(p, db, r, &ClaimKind::NotNull(c))? {
            return Ok(false);
        }
    }
    for e in checks {
        if !check_holds(db, r, e)? {
            return Ok(false);
        }
    }
    for (c, x) in references.iter().enumerate() {
        // While the data is being created, the other table may not exist yet
        if let Some((t, j)) = x
            && db[*t].is_some()
            && !holds(p, db, r, &ClaimKind::References(c, *t, *j))?
        {
            return Ok(false);
        }
    }
    grain.as_ref().map_or(Ok(true), |g| holds(p, db, r, &ClaimKind::Grain(g.clone())))
}

/// Creates random source data that satisfies the declarations
pub fn random_sources(p: &Program, rels: &[RelId], pool: &Pool, max_rows: usize, rng: &mut Rng) -> Db {
    let mut db: Db = vec![None; p.rels.len()];
    for &r in rels {
        let rel = &p.rels[r];
        let RelKind::Source { not_null, references, .. } = &rel.kind else {
            continue;
        };
        db[r] = Some(vec![]);
        for _ in 0..rng.below(max_rows + 1) {
            for _ in 0..8 {
                let row: Row = rel
                    .cols
                    .iter()
                    .zip(not_null.iter().zip(references))
                    .map(|(c, (n, x))| {
                        let other = x.and_then(|(t, j)| db[t].as_ref().filter(|v| !v.is_empty()).map(|v| &v[rng.below(v.len())][j]));
                        match other {
                            _ if !n && rng.chance(20) => Value::Null,
                            Some(v) => v.clone(),
                            None => pool.value(c.ty, rng),
                        }
                    })
                    .collect();
                db[r].as_mut().unwrap().push(row);
                if valid_source(&db, p, r) == Ok(true) {
                    break;
                }
                db[r].as_mut().unwrap().pop();
            }
        }
    }
    // Remove rows that refer to nothing, until nothing changes. A removed row may have been referred to
    loop {
        let mut changed = false;
        for &r in rels {
            let RelKind::Source { references, .. } = &p.rels[r].kind else {
                continue;
            };
            for (c, x) in references.iter().enumerate() {
                let Some((t, j)) = x else { continue };
                let Some(other) = &db[*t] else { continue };
                let keys: Vec<Value> = other.iter().map(|row| row[*j].clone()).collect();
                let rows = db[r].as_mut().expect("created above");
                let before = rows.len();
                rows.retain(|row| row[c] == Value::Null || keys.contains(&row[c]));
                changed |= rows.len() < before;
            }
        }
        if !changed {
            return db;
        }
    }
}

/// Whether all upstream `tested` contracts hold on this data
pub fn assumptions_hold(p: &Program, db: &Db, rels: &[RelId], target: RelId) -> Result<bool, GiveUp> {
    for &r in rels.iter().filter(|r| **r != target) {
        for c in p.rels[r].claims.iter().filter(|c| c.tested.is_some()) {
            if !holds(p, db, r, &c.kind)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[derive(Debug, Clone)]
pub struct Counterexample {
    pub sources: Vec<(RelId, Vec<Row>)>,
    pub output: Vec<Row>,
    /// For a contract on totals, (total of the output, total of the source)
    pub sums: Option<(Value, Value)>,
}

/// Looks for small data that violates the contract `kind`
pub fn counterexample(p: &Program, r: RelId, kind: &ClaimKind) -> Option<Counterexample> {
    let mut rels = p.upstream(r);
    if let Some(t) = kind.other() {
        rels.extend(p.upstream(t));
        rels.sort();
        rels.dedup();
    }
    let pool = Pool::new(p, &rels);
    let mut rng = Rng::new(1);
    let breaks = |sources: &Db| -> Option<Db> {
        let mut db = sources.clone();
        for &s in &rels {
            if valid_source(&db, p, s) != Ok(true) {
                return None;
            }
        }
        compute(p, &mut db, &rels, None).ok()?;
        (assumptions_hold(p, &db, &rels, r) == Ok(true) && holds(p, &db, r, kind) == Ok(false)).then_some(db)
    };
    for i in 0..4000 {
        let src = random_sources(p, &rels, &pool, 1 + i / 500, &mut rng);
        if breaks(&src).is_none() {
            continue;
        }
        let src = shrink(src, &pool, p, &breaks);
        let db = breaks(&src).expect("still violated after shrinking");
        let is_source = |r: &&RelId| p.rels[**r].is_source();
        return Some(Counterexample {
            sources: rels.iter().filter(is_source).map(|r| (*r, src[*r].clone().unwrap())).collect(),
            output: db[r].clone().unwrap(),
            sums: match kind {
                ClaimKind::SumEq(i, t, j) => total(&db, r, *i).ok().zip(total(&db, *t, *j).ok()),
                _ => None,
            },
        });
    }
    None
}

/// Removes rows and simplifies values to get a readable counterexample
fn shrink(mut src: Db, pool: &Pool, p: &Program, breaks: &dyn Fn(&Db) -> Option<Db>) -> Db {
    loop {
        let mut changed = false;
        for r in 0..src.len() {
            let mut i = 0;
            while i < src[r].as_ref().map_or(0, Vec::len) {
                let mut t = src.clone();
                t[r].as_mut().unwrap().remove(i);
                if breaks(&t).is_some() {
                    src = t;
                    changed = true;
                } else {
                    i += 1;
                }
            }
            for i in 0..src[r].as_ref().map_or(0, Vec::len) {
                for c in 0..p.rels[r].cols.len() {
                    let simple = match p.rels[r].cols[c].ty {
                        Type::Int | Type::Decimal | Type::Float => &pool.ints[..2],
                        Type::Text => &pool.texts[..2],
                        Type::Date => &pool.dates[..2],
                        Type::Timestamp => &pool.timestamps[..2],
                        Type::TimestampTz => &pool.points[..2],
                        Type::Bool => &[],
                    };
                    let now = &src[r].as_ref().unwrap()[i][c];
                    let rank = simple.iter().position(|v| v == now).unwrap_or(simple.len());
                    for v in &simple[..rank] {
                        let mut t = src.clone();
                        t[r].as_mut().unwrap()[i][c] = v.clone();
                        if breaks(&t).is_some() {
                            src = t;
                            changed = true;
                            break;
                        }
                    }
                }
            }
        }
        if !changed {
            return src;
        }
    }
}
