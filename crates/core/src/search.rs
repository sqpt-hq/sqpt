//! 反例探索。前提を満たす小さなデータを作り、契約が破れるものを探す。

use crate::eval::{Db, GiveUp, Row, Value, compute, holds, total};
use crate::ir::*;
use ensuresql_syntax::Dec;
use ensuresql_syntax::ast::Type;

/// 再現できる乱数（splitmix64）
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

/// 型ごとの値の候補。クエリや契約に出てくる定数と、その前後を含む
pub struct Pool {
    ints: Vec<Value>,
    decimals: Vec<Value>,
    texts: Vec<Value>,
    dates: Vec<Value>,
}

impl Pool {
    pub fn new(p: &Program, rels: &[RelId]) -> Pool {
        let mut nums: Vec<Dec> = [1, 2, 0, -1, 3].map(Dec::int).to_vec();
        nums.push(Dec::new(5, 1).unwrap());
        let mut texts = vec!["a".to_string(), "b".into()];
        let mut dates = vec!["2024-01-01".to_string(), "2024-01-02".into()];
        fn walk(e: &Expr, f: &mut impl FnMut(&Expr)) {
            f(e);
            e.children().into_iter().for_each(|c| walk(c, f));
        }
        let mut add = |e: &Expr| match e {
            Expr::Num { value, .. } => {
                nums.extend([Some(*value), value.add(Dec::ONE), value.sub(Dec::ONE)].into_iter().flatten());
            }
            Expr::Str(s) => texts.push(s.clone()),
            Expr::Date(s) => dates.push(s.clone()),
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
                match &c.kind {
                    ClaimKind::Cmp(_, _, v) => add(&Expr::Num { value: *v, decimal: false }),
                    ClaimKind::Row(e) => walk(e, &mut add),
                    _ => {}
                }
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
        Pool {
            ints: nums.iter().filter(|d| d.is_int()).map(|d| Value::Num(*d)).collect(),
            decimals: nums.iter().map(|d| Value::Num(*d)).collect(),
            texts: uniq(texts).into_iter().map(Value::Text).collect(),
            dates: uniq(dates).into_iter().map(Value::Date).collect(),
        }
    }

    fn value(&self, ty: Type, rng: &mut Rng) -> Value {
        let v = match ty {
            Type::Int => &self.ints,
            Type::Decimal | Type::Float => &self.decimals,
            Type::Text => &self.texts,
            Type::Date => &self.dates,
            Type::Bool => return Value::Bool(rng.chance(50)),
        };
        // 結合が当たりやすいように、先頭の少数の値を多めに使う
        if rng.chance(60) {
            v[rng.below(v.len().min(2))].clone()
        } else {
            rng.pick(v).clone()
        }
    }
}

/// source の宣言を満たすか
fn valid_source(db: &Db, p: &Program, r: RelId) -> Result<bool, GiveUp> {
    let RelKind::Source {
        grain, not_null, checks, ..
    } = &p.rels[r].kind
    else {
        return Ok(true);
    };
    for (c, n) in not_null.iter().enumerate() {
        if *n && !holds(db, r, &ClaimKind::NotNull(c))? {
            return Ok(false);
        }
    }
    for e in checks {
        if !holds(db, r, &ClaimKind::Row(e.clone()))? {
            return Ok(false);
        }
    }
    grain.as_ref().map_or(Ok(true), |g| holds(db, r, &ClaimKind::Grain(g.clone())))
}

/// 宣言を満たす source のデータをランダムに作る
pub fn random_sources(p: &Program, rels: &[RelId], pool: &Pool, max_rows: usize, rng: &mut Rng) -> Db {
    let mut db: Db = vec![None; p.rels.len()];
    for &r in rels {
        let rel = &p.rels[r];
        let RelKind::Source { not_null, .. } = &rel.kind else { continue };
        db[r] = Some(vec![]);
        for _ in 0..rng.below(max_rows + 1) {
            for _ in 0..8 {
                let row: Row = rel
                    .cols
                    .iter()
                    .zip(not_null)
                    .map(|(c, n)| if !n && rng.chance(20) { Value::Null } else { pool.value(c.ty, rng) })
                    .collect();
                db[r].as_mut().unwrap().push(row);
                if valid_source(&db, p, r) == Ok(true) {
                    break;
                }
                db[r].as_mut().unwrap().pop();
            }
        }
    }
    db
}

/// 上流の `tested` の契約が、このデータですべて成り立つか
pub fn assumptions_hold(p: &Program, db: &Db, rels: &[RelId], target: RelId) -> Result<bool, GiveUp> {
    for &r in rels.iter().filter(|r| **r != target) {
        for c in p.rels[r].claims.iter().filter(|c| c.tested.is_some()) {
            if !holds(db, r, &c.kind)? {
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
    /// 合計の契約なら、(出力の合計, 参照元の合計)
    pub sums: Option<(Value, Value)>,
}

/// 契約 `kind` を破る小さなデータを探す
pub fn counterexample(p: &Program, r: RelId, kind: &ClaimKind) -> Option<Counterexample> {
    let mut rels = p.upstream(r);
    if let ClaimKind::SumEq(_, t, _) = kind {
        rels.extend(p.upstream(*t));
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
        (assumptions_hold(p, &db, &rels, r) == Ok(true) && holds(&db, r, kind) == Ok(false)).then_some(db)
    };
    for i in 0..4000 {
        let src = random_sources(p, &rels, &pool, 1 + i / 500, &mut rng);
        if breaks(&src).is_none() {
            continue;
        }
        let src = shrink(src, &pool, p, &breaks);
        let db = breaks(&src).expect("縮めた後も破れている");
        let is_source = |r: &&RelId| p.rels[**r].query().is_none();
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

/// 行を減らし、値を単純にして、読みやすい反例にする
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
