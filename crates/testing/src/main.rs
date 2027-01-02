//! Random tests and fault tests.
//!
//! - `random [count] [seed]`: runs proven contracts on data that satisfies the assumptions, and checks that none is violated
//! - `export [count] [seed]`: writes SQL and expected results to compare on PostgreSQL (read by postgres/check.mjs)
//! - `faults [--save]`: puts errors into the prover on purpose, and checks that the random tests find them. It first tries the programs in
//!   `faults.txt` that found them before, and searches again for the others. `--save` updates that file

mod duck;
mod export;
mod generate;
mod sql;

use sqpt_core::eval::{Db, Rounding, Value, compute, holds};
use sqpt_core::ir::*;
use sqpt_core::prove::{BadCast, Explanation, Fault, Fix, Outcome, Proof, explain, missing_contracts, prove, prove_for, prove_with};
use sqpt_core::search::{Pool, Rng, random_sources};
use sqpt_syntax::ast::BinOp;
use sqpt_syntax::{Dec, Round, Span};
use std::cell::Cell;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The number of data sets for each program. DUCK of them also run on DuckDB
const DATASETS: usize = 60;
const DUCK: usize = 2;
/// A proof that takes longer is a problem. Usually this means that the time multiplies with each level of nesting
const SLOW: Duration = Duration::from_secs(60);
/// The tests of dialects that round products use 1 decimal place, to make rounding frequent
const ROUND_SCALE: u32 = 1;
const MODES: [Round; 4] = [Round::Floor, Round::Ceil, Round::Truncate, Round::HalfUp];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u64| args.get(i).map_or(d, |s| s.parse().expect("expected a number"));
    let ok = match args.first().map(String::as_str) {
        Some("random") => random(num(1, 10_000), num(2, 1)),
        // Prints one program of `random`, by its number and the seed
        Some("show") => {
            println!("{}", case(num(2, 1).wrapping_mul(1_000_000_007).wrapping_add(num(1, 1) - 1)).0);
            true
        }
        Some("faults") => faults(args.get(1).is_some_and(|a| a == "--save")),
        Some("export") => export::postgres(num(1, 1_000), num(2, 1)),
        _ => {
            eprintln!("usage: random [count] [seed] | show [program] [seed] | faults [--save] | export [count] [seed]");
            false
        }
    };
    ExitCode::from(!ok as u8)
}

fn case(seed: u64) -> (String, Program, Rng) {
    let mut rng = Rng::new(seed.wrapping_mul(0x2545f4914f6cdd1d));
    let (text, p) = generate::program(&mut rng);
    (text, p, rng)
}

/// Creates a data set that satisfies the assumptions and calculates all models. None if it gives up
fn dataset(p: &Program, pool: &Pool, rng: &mut Rng, rounding: Rounding) -> Option<Db> {
    let all: Vec<RelId> = (0..p.rels.len()).collect();
    let mut db = random_sources(p, &all, pool, 5, rng);
    compute(p, &mut db, &all, rounding).ok()?;
    Some(db)
}

/// The proven contracts that this data violates, except those that rely on a violated `tested` contract
fn violations(p: &Program, db: &Db, proven: &[(RelId, usize, &Outcome)]) -> Vec<(RelId, usize)> {
    let ok = |r: RelId, n: usize| holds(p, db, r, &p.rels[r].claims[n].kind).unwrap_or(true);
    proven
        .iter()
        .filter(|(r, n, o)| {
            let Outcome::Proven(deps) = o else { return false };
            deps.iter().all(|(t, m)| ok(*t, *m)) && !ok(*r, *n)
        })
        .map(|(r, n, _)| (*r, *n))
        .collect()
}

/// The proven contracts, and the `tested` ones that could be proven instead
fn proven_or_provable(proof: &Proof) -> Vec<(RelId, usize, &Outcome)> {
    let provable = proof.provable.iter().map(|(r, n, o)| (*r, *n, o));
    proven(&proof.outcomes).into_iter().chain(provable).collect()
}

fn proven(outcomes: &[Vec<Outcome>]) -> Vec<(RelId, usize, &Outcome)> {
    let all = outcomes
        .iter()
        .enumerate()
        .flat_map(|(r, v)| v.iter().enumerate().map(move |(n, o)| (r, n, o)));
    all.filter(|(_, _, o)| matches!(o, Outcome::Proven(_))).collect()
}

/// A mark that appears in rows that fall into a gap
const MARK: &str = "<gap>";

/// Adds an else with the mark to each `case` without else in an output column: (table, column, whether a gap was reported, program)
fn marked(p: &Program, proof: &Proof) -> Vec<(RelId, usize, bool, Program)> {
    let mut out = vec![];
    for (r, rel) in p.rels.iter().enumerate() {
        let Some(q) = rel.query() else { continue };
        for (c, case) in q.items.iter().enumerate() {
            let Expr::Case(whens, None) = case else { continue };
            // The same `case` is reported only once
            let same = |g: &sqpt_core::prove::Gap| g.rel == r && g.column.is_some_and(|i| q.items[i] == *case);
            let warned = proof.gaps.iter().any(same);
            let mark = Expr::Case(whens.clone(), Some(Box::new(Expr::Str(MARK.into()))));
            let put = |e: &Expr| e.replace(&|x| (x == case).then(|| mark.clone()));
            let mut q = q.clone();
            q.items[c] = mark.clone();
            q.group_by = q.group_by.iter().map(put).collect();
            q.items = q.items.iter().map(put).collect();
            let mut p = p.clone();
            *p.rels[r].written_mut().expect("SELECT") = q;
            out.push((r, c, warned, p));
        }
    }
    out
}

/// For each query, the program where a `cast` that was reported to be safe gives an error if it fails after all
fn poisoned(p: &Program, proof: &Proof) -> Vec<(RelId, Program)> {
    let mut out = vec![];
    for (r, rel) in p.rels.iter().enumerate() {
        let Some(q) = rel.query() else { continue };
        let reported = |s: &Span| proof.casts.iter().any(|c| c.rel == r && c.span == *s);
        let mut q = q.clone();
        let n = Cell::new(0);
        for e in q.exprs_mut() {
            *e = poison(e, &reported, &n);
        }
        if n.get() > 0 {
            let mut p = p.clone();
            *p.rels[r].written_mut().expect("SELECT") = q;
            out.push((r, p));
        }
    }
    out
}

/// The right side of `and` / `or` is calculated only if the left side does not decide the result
fn poison(e: &Expr, reported: &dyn Fn(&Span) -> bool, n: &Cell<usize>) -> Expr {
    if e.strict_cast().is_none() {
        return e.clone();
    }
    let b = Box::new;
    match e {
        Expr::Cast { x, from, to, strict } => {
            let cast = Expr::Cast {
                x: b(poison(x, reported, n)),
                from: *from,
                to: *to,
                strict: *strict,
            };
            if strict.0.is_none_or(|s| reported(&s)) {
                return cast;
            }
            n.set(n.get() + 1);
            let ok = Expr::Bin(BinOp::Or, b(Expr::IsNull(x.clone(), false)), b(Expr::IsNull(b(e.clone()), true)));
            let one = |value| Expr::Num { value, decimal: false };
            let error = Expr::Bin(BinOp::Div, b(one(Dec::ONE)), b(one(Dec::ZERO)));
            Expr::Case(vec![(ok, cast)], Some(b(error)))
        }
        Expr::Bin(BinOp::And, l, r) => Expr::Case(vec![(poison(l, reported, n), poison(r, reported, n))], Some(b(e.clone()))),
        Expr::Bin(BinOp::Or, l, r) => {
            let rest = Expr::Bin(BinOp::Or, l.clone(), b(poison(r, reported, n)));
            Expr::Case(vec![(poison(l, reported, n), Expr::Bool(true))], Some(b(rest)))
        }
        _ => e.replace(&|x| (x != e).then(|| poison(x, reported, n))),
    }
}

/// The query with a `cast` that fails although it was reported to be safe
fn failed_cast(poisoned: &[(RelId, Program)], db: &Db) -> Option<RelId> {
    let fails = |(r, p): &&(RelId, Program)| compute(p, &mut db.clone(), &[*r], None).is_err();
    poisoned.iter().find(fails).map(|(r, _)| *r)
}

/// The program up to `r` with all fixes applied. The fixed table comes last
fn apply_fixes(p: &Program, r: RelId, e: &Explanation) -> Option<Program> {
    let mut p2 = p.clone();
    p2.rels.truncate(r);
    let mut fixed = p.rels[r].clone();
    let query = fixed.written_mut()?;
    let mut dropped = vec![];
    for f in &e.fanouts {
        let t = f.table;
        match f.fix.as_ref()? {
            Fix::DropJoin => dropped.push(t),
            Fix::Aggregate { keys, filters, others } => {
                let old = query.tables[t].rel;
                let here = |e: &Expr| e.replace(&|x| if let Expr::Col(_, c) = x { Some(Expr::Col(0, *c)) } else { None });
                let col = |c: &usize| Expr::Col(0, *c);
                let max = |c: &usize| Expr::Agg(sqpt_syntax::ast::AggFunc::Max, false, Some(Box::new(col(c))));
                let and = |a: Expr, b: Expr| Expr::Bin(sqpt_syntax::ast::BinOp::And, Box::new(a), Box::new(b));
                let mut rel = p.rels[old].clone();
                rel.name = format!("fix{t}");
                let all: Vec<usize> = keys.iter().chain(others).copied().collect();
                rel.cols = all.iter().map(|c| p.rels[old].cols[*c].clone()).collect();
                rel.claims = vec![Claim {
                    kind: ClaimKind::Grain((0..keys.len()).collect()),
                    tested: None,
                    span: rel.span,
                }];
                let mut from = query.tables[t].clone();
                (from.join, from.on) = (None, None);
                rel.kind = RelKind::Cte {
                    body: Body::Select(Box::new(Query {
                        distinct: false,
                        items: keys.iter().map(col).chain(others.iter().map(max)).collect(),
                        tables: vec![from],
                        where_: filters.iter().map(here).reduce(and),
                        group_by: keys.iter().map(col).collect(),
                        having: None,
                        qualify: None,
                    })),
                };
                let table = &mut query.tables[t];
                table.rel = p2.rels.len();
                let on = table.on.as_ref()?;
                table.on = on.conjuncts().into_iter().filter(|c| !filters.contains(c)).cloned().reduce(and);
                p2.rels.push(rel);
                map(query, &|u, c| Some((u, if u == t { all.iter().position(|x| *x == c)? } else { c })))?;
            }
        }
    }
    for t in dropped.into_iter().rev() {
        query.tables.remove(t);
        map(query, &|u, c| (u != t).then_some((u - (u > t) as usize, c)))?;
    }
    p2.rels.push(fixed);
    Some(p2)
}

/// Redirects column references. None if a column cannot be redirected
fn map(q: &mut Query, f: &dyn Fn(usize, usize) -> Option<(usize, usize)>) -> Option<()> {
    for e in q.exprs_mut() {
        if e.columns().into_iter().any(|(t, c)| f(t, c).is_none()) {
            return None;
        }
        *e = e.replace(&|x| match x {
            Expr::Col(t, c) => f(*t, *c).map(|(t, c)| Expr::Col(t, c)),
            _ => None,
        });
    }
    Some(())
}

/// Applies the suggested fixes for unproven grains and totals, and checks that they work. Returns the number of fixes
fn check_fixes(p: &Program, proof: &Proof) -> Result<u64, String> {
    let mut n = 0;
    for (r, rel) in p.rels.iter().enumerate() {
        for (c, claim) in rel.claims.iter().enumerate() {
            if !matches!(proof.outcomes[r][c], Outcome::Unproven(_)) {
                continue;
            }
            let Some(e) = explain(p, proof, r, &claim.kind) else { continue };
            if e.fanouts.is_empty() || e.fanouts.iter().any(|f| f.fix.is_none()) {
                continue;
            }
            n += 1;
            let what = format!("{}: {}: {:?}", rel.name, p.claim_text(r, claim), e.fanouts);
            let fixed = apply_fixes(p, r, &e).ok_or_else(|| format!("cannot apply the fix: {what}"))?;
            let last = fixed.rels.len() - 1;
            let after = prove(&fixed);
            if !(r..last).all(|i| matches!(after.outcomes[i][0], Outcome::Proven(_))) {
                return Err(format!("cannot prove the grain of the grouped table: {what}"));
            }
            let ok = match claim.kind {
                ClaimKind::Grain(_) => matches!(after.outcomes[last][c], Outcome::Proven(_)),
                _ => explain(&fixed, &after, last, &claim.kind).is_some_and(|e| e.fanouts.is_empty()),
            };
            if !ok {
                return Err(format!("the fix does not work: {what}"));
            }
        }
    }
    Ok(n)
}

/// How many unproven contracts of a program to look at in `check_missing`
const MISSING: usize = 12;

/// Adds the suggested contracts to the tables upstream, and checks that the whole proof agrees. Returns the number of suggestions
fn check_missing(p: &Program, proof: &Proof, rng: &mut Rng) -> Result<u64, String> {
    let of_a_query = p.rels.iter().enumerate().filter(|(_, rel)| rel.query().is_some() && !rel.is_part());
    let mut unproven: Vec<_> = of_a_query
        .flat_map(|(r, rel)| (0..rel.claims.len()).map(move |n| (r, n)))
        .filter(|(r, n)| matches!(proof.outcomes[*r][*n], Outcome::Unproven(_)))
        .collect();
    let mut found = 0;
    for _ in 0..MISSING.min(unproven.len()) {
        let (r, n) = unproven.swap_remove(rng.below(unproven.len()));
        let Some(added) = missing_contracts(p, proof, r, n, None) else {
            continue;
        };
        found += 1;
        let mut with = p.clone();
        for (t, c) in &added {
            with.rels[*t].claims.push(c.clone());
        }
        let after = prove(&with);
        let proven = |o: Option<&Outcome>| matches!(o, Some(Outcome::Proven(_)));
        if !proven(after.outcomes[r].get(n)) || !added.iter().all(|(t, _)| proven(after.outcomes[*t].last())) {
            let text = p.claim_text(r, &p.rels[r].claims[n]);
            return Err(format!("the suggested contracts do not prove {}: {text}", p.rels[r].name));
        }
    }
    Ok(found)
}

/// Writes the `tested` contracts that could be proven as normal contracts, one at a time, and checks that the whole proof agrees
fn check_provable(p: &Program, proof: &Proof) -> Result<u64, String> {
    for (r, n, o) in &proof.provable {
        let mut with = p.clone();
        with.rels[*r].claims[*n].tested = None;
        if prove(&with).outcomes[*r][*n] != *o {
            let text = p.claim_text(*r, &p.rels[*r].claims[*n]);
            return Err(format!("the contract is not proven without `tested`: {}: {text}", p.rels[*r].name));
        }
    }
    Ok(proof.provable.len() as u64)
}

/// Checks the proven contracts of functions on various arguments. Returns the number of proven contracts
fn check_functions(p: &Program, rng: &mut Rng) -> Result<u64, String> {
    let mut n = 0;
    for f in &p.functions {
        let p = &f.program;
        for (scale, modes) in [(None, &MODES[..1]), (Some(ROUND_SCALE), &MODES[..])] {
            let proof = prove_for(p, scale);
            let proven = proven(&proof.outcomes);
            n += if scale.is_none() { proven.len() as u64 } else { 0 };
            let pool = Pool::new(p, &[0, 1]);
            for i in 0..20 {
                let rounding = scale.map(|s| (s, modes[i % modes.len()]));
                let Some(db) = dataset(p, &pool, rng, rounding) else { continue };
                if let Some((r, n)) = violations(p, &db, &proven).first() {
                    return Err(describe(&f.name, p, &db, *r, *n));
                }
            }
        }
    }
    Ok(n)
}

/// Floating-point results differ by rounding errors when the order of additions changes
fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => (x.0 - y.0).abs() <= 1e-9 * x.0.abs().max(1.0),
        _ => a == b,
    }
}

/// Whether a table reported without ties gives the same result with its source rows reversed. Returns the number of checks, or the table that differs
fn check_stable(p: &Program, db: &Db, proof: &Proof) -> Result<u64, RelId> {
    if !p.rels.iter().filter_map(Rel::query).any(|q| {
        let mut all = q.items.iter().chain(&q.qualify).chain(&q.having);
        all.any(|e| !e.windows().is_empty() || !e.string_aggs().is_empty())
    }) {
        return Ok(0);
    }
    let mut other: Db = vec![None; db.len()];
    for r in (0..p.rels.len()).filter(|r| p.rels[*r].is_source()) {
        other[r] = db[r].clone().map(|v| v.into_iter().rev().collect());
    }
    if compute(p, &mut other, &(0..p.rels.len()).collect::<Vec<_>>(), None).is_err() {
        return Ok(0);
    }
    let mut n = 0;
    for r in (0..p.rels.len()).filter(|r| !p.rels[*r].is_source() && proof.stable(*r)) {
        let mut rest = other[r].clone().unwrap();
        for row in db[r].iter().flatten() {
            let Some(i) = rest.iter().position(|x| x.iter().zip(row).all(|(a, b)| close(a, b))) else {
                return Err(r);
            };
            rest.swap_remove(i);
        }
        if !rest.is_empty() {
            return Err(r);
        }
        n += 1;
    }
    Ok(n)
}

/// Whether all `tested` contracts hold
fn tested_hold(p: &Program, db: &Db) -> bool {
    p.rels.iter().enumerate().all(|(r, rel)| {
        let mut tested = rel.claims.iter().filter(|c| c.tested.is_some());
        tested.all(|c| holds(p, db, r, &c.kind).unwrap_or(false))
    })
}

/// Whether the output SQL means the same as the program. The evaluator follows the meaning of `not in`, but the output has `not exists`,
/// so for a `not in` this is only the case if sqpt has proven that no NULL is involved
fn comparable(p: &Program, proof: &Proof, db: &Db) -> bool {
    let mut tables = p.rels.iter().filter_map(Rel::query).flat_map(|q| &q.tables);
    !tables.any(|t| t.not_in.is_some()) || (proof.not_in.is_empty() && tested_hold(p, db))
}

fn describe(text: &str, p: &Program, db: &Db, r: RelId, n: usize) -> String {
    // One SELECT in a union has no contracts
    let claim = p.rels[r].claims.get(n).map_or(String::new(), |c| p.claim_text(r, c));
    let mut s = format!("{text}\nviolated contract: {}: {claim}\n", p.rels[r].name);
    for (i, rel) in p.rels.iter().enumerate() {
        s += &format!(
            "{}: {:?}\n",
            rel.name,
            db[i].as_ref().map(|v| v
                .iter()
                .map(|r| r.iter().map(|x| x.to_string()).collect::<Vec<_>>())
                .collect::<Vec<_>>())
        );
    }
    s
}

fn parallel(f: impl Fn() + Sync) {
    // Leaves two processors for other programs, but not on small machines such as those that run the tests on GitHub
    let n = std::thread::available_parallelism().map_or(4, |n| if n.get() > 4 { n.get() - 2 } else { n.get() });
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(&f);
        }
    });
}

fn random(count: u64, seed: u64) -> bool {
    let next = AtomicU64::new(0);
    let kinds: [AtomicU64; 10] = Default::default();
    let conditional = AtomicU64::new(0);
    let (executed, skipped, compared) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let (rounded, overflowed, crashed) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let refused = AtomicU64::new(0);
    // case expressions reported complete, those warned about, and how many of those really had a gap
    let (complete, warned, leaked) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let (fixes, missing, functions) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let provable = AtomicU64::new(0);
    // Row numbers reported without ties, those warned about, and tables calculated again in another row order
    let (unique, tied, repeated) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let (safe_casts, bad_casts) = (AtomicU64::new(0), AtomicU64::new(0));
    let slowest = Mutex::new((Duration::ZERO, 0));
    let failures = Mutex::new(vec![]);
    parallel(|| {
        let mut duck = duck::Duck::new(true);
        loop {
            let i = next.fetch_add(1, Relaxed);
            if i >= count || failures.lock().unwrap().len() >= 5 {
                return;
            }
            let (text, p, mut rng) = case(seed.wrapping_mul(1_000_000_007).wrapping_add(i));
            match check_functions(&p, &mut rng) {
                Ok(n) => {
                    functions.fetch_add(n, Relaxed);
                }
                Err(e) => failures
                    .lock()
                    .unwrap()
                    .push(format!("[counterexample to a function contract]\n{e}\n{text}")),
            }
            let start = Instant::now();
            let exact = prove(&p);
            let time = start.elapsed();
            {
                let mut slowest = slowest.lock().unwrap();
                *slowest = (*slowest).max((time, i + 1));
            }
            if time > SLOW {
                let e = format!("[the proof takes too long: {} seconds]\n{text}", time.as_secs());
                failures.lock().unwrap().push(e);
            }
            let proof = &exact;
            match check_fixes(&p, proof) {
                Ok(n) => {
                    fixes.fetch_add(n, Relaxed);
                }
                Err(e) => failures.lock().unwrap().push(format!("[wrong suggested fix]\n{e}\n{text}")),
            }
            match check_missing(&p, proof, &mut rng.clone()) {
                Ok(n) => {
                    missing.fetch_add(n, Relaxed);
                }
                Err(e) => failures.lock().unwrap().push(format!("[wrong suggested contract]\n{e}\n{text}")),
            }
            match check_provable(&p, proof) {
                Ok(n) => {
                    provable.fetch_add(n, Relaxed);
                }
                Err(e) => failures.lock().unwrap().push(format!("[wrong suggestion to prove]\n{e}\n{text}")),
            }
            let proven = proven_or_provable(proof);
            for (r, n, o) in &proven {
                let k = match p.rels[*r].claims[*n].kind {
                    ClaimKind::Grain(_) => 0,
                    ClaimKind::NotNull(_) => 1,
                    ClaimKind::Cmp(..) | ClaimKind::NullOr(..) => 2,
                    ClaimKind::Implies(..) => 4,
                    ClaimKind::OneOf { .. } => 5,
                    ClaimKind::IsNull(_) => 6,
                    ClaimKind::References(..) | ClaimKind::Covers(..) => 7,
                    ClaimKind::All(..) => 8,
                    ClaimKind::Row(_) => 9,
                    _ => 3,
                };
                kinds[k].fetch_add(1, Relaxed);
                conditional.fetch_add(matches!(o, Outcome::Proven(d) if !d.is_empty()) as u64, Relaxed);
            }
            let pool = Pool::new(&p, &(0..p.rels.len()).collect::<Vec<_>>());
            let mut marked = marked(&p, proof);
            for (_, _, w, _) in &marked {
                if *w { &warned } else { &complete }.fetch_add(1, Relaxed);
            }
            let poisoned = poisoned(&p, proof);
            bad_casts.fetch_add(proof.casts.len() as u64, Relaxed);
            safe_casts.fetch_add(poisoned.len() as u64, Relaxed);
            let numbers = p.rels.iter().filter_map(Rel::query).flat_map(|q| &q.items);
            let ordered = |e: &Expr| e.windows().iter().filter(|w| w.needs_order()).count() + e.string_aggs().len();
            let numbers: usize = numbers.map(ordered).sum();
            tied.fetch_add(proof.ties.len() as u64, Relaxed);
            let ties = proof.ties.iter().filter(|t| t.column.is_some()).count();
            unique.fetch_add((numbers - ties) as u64, Relaxed);
            let mut in_duck = 0;
            for _ in 0..DATASETS {
                let Some(db) = dataset(&p, &pool, &mut rng, None) else {
                    skipped.fetch_add(1, Relaxed);
                    continue;
                };
                executed.fetch_add(1, Relaxed);
                if let Some((r, n)) = violations(&p, &db, &proven).first() {
                    failures
                        .lock()
                        .unwrap()
                        .push(format!("[counterexample]\n{}", describe(&text, &p, &db, *r, *n)));
                    break;
                }
                match check_stable(&p, &db, &exact) {
                    Ok(n) => {
                        repeated.fetch_add(n, Relaxed);
                    }
                    Err(r) => {
                        let what = format!("[no ties reported, but the row order changes the result] {}", p.rels[r].name);
                        failures.lock().unwrap().push(format!("{what}\n{}", describe(&text, &p, &db, r, 0)));
                        break;
                    }
                }
                if !poisoned.is_empty()
                    && tested_hold(&p, &db)
                    && let Some(r) = failed_cast(&poisoned, &db)
                {
                    let what = format!("[a cast fails without a report] {}", p.rels[r].name);
                    failures.lock().unwrap().push(format!("{what}\n{}", describe(&text, &p, &db, r, 0)));
                    break;
                }
                if !marked.is_empty() && tested_hold(&p, &db) {
                    marked.retain(|(r, c, w, m)| {
                        let mut db = db.clone();
                        if compute(m, &mut db, &[*r], None).is_err() {
                            return true;
                        }
                        let leak = db[*r].iter().flatten().any(|row| matches!(&row[*c], Value::Text(s) if s == MARK));
                        if leak && *w {
                            leaked.fetch_add(1, Relaxed);
                        } else if leak {
                            let what = format!("[gap in a case without a warning] {} column {c}", p.rels[*r].name);
                            failures
                                .lock()
                                .unwrap()
                                .push(format!("{what}\n{}", describe(&text, &p, &db, *r, 0)));
                        }
                        !leak
                    });
                }
                if in_duck < DUCK && comparable(&p, &exact, &db) {
                    if in_duck == 0 && !duck.setup(&p) {
                        refused.fetch_add(1, Relaxed);
                        in_duck = DUCK;
                        continue;
                    }
                    in_duck += 1;
                    let mut result = duck.compare(&p, &db, &exact, 5, &mut rng);
                    if result.as_ref().is_err_and(|e| duck::is_internal_error(e)) {
                        // Compare everything again without optimizers. If that fails too, treat it as a problem
                        crashed.fetch_add(1, Relaxed);
                        let mut plain = duck::Duck::new(false);
                        plain.setup(&p);
                        result = plain.compare(&p, &db, &exact, 100, &mut rng);
                        // The connection cannot be used after an internal error
                        duck = duck::Duck::new(true);
                        duck.setup(&p);
                    }
                    match result {
                        Ok(n) => compared.fetch_add(n, Relaxed),
                        // An overflow is a runtime error, not a silently wrong value
                        Err(e) if duck::is_overflow(&e) => overflowed.fetch_add(1, Relaxed),
                        Err(e) if duck::is_refusal(&e) => {
                            in_duck = DUCK;
                            refused.fetch_add(1, Relaxed)
                        }
                        Err(e) => {
                            failures.lock().unwrap().push(format!(
                                "[DuckDB and the evaluator disagree]\n{e}\n{}",
                                describe(&text, &p, &db, p.rels.len() - 1, 0)
                            ));
                            break;
                        }
                    };
                }
            }
            // The proof for a dialect that rounds products. No rounding mode may violate it
            let proof = prove_for(&p, Some(ROUND_SCALE));
            let proven = proven_or_provable(&proof);
            for i in 0..DATASETS / 2 {
                let mode = MODES[i % MODES.len()];
                let Some(db) = dataset(&p, &pool, &mut rng, Some((ROUND_SCALE, mode))) else {
                    continue;
                };
                rounded.fetch_add(1, Relaxed);
                if let Some((r, n)) = violations(&p, &db, &proven).first() {
                    failures.lock().unwrap().push(format!(
                        "[counterexample when products use {mode:?}]\n{}",
                        describe(&text, &p, &db, *r, *n)
                    ));
                    break;
                }
            }
        }
    });
    let failures = failures.into_inner().unwrap();
    failures.iter().for_each(|f| println!("{f}\n"));
    let [g, nn, c, s, i, v, null, refs, all, other] = kinds.map(|k| k.into_inner());
    println!("generated programs: {count} (seed {seed})");
    println!(
        "proven contracts: {} (grain {g} / NOT NULL {nn} / NULL {null} / range {c} / total {s} / implies {i} / values {v} / references {refs} / all rows {all} / other conditions {other}; conditional: {})",
        g + nn + c + s + i + v + null + refs + all + other,
        conditional.into_inner()
    );
    println!("data sets run: {}, given up: {}", executed.into_inner(), skipped.into_inner());
    println!(
        "case without else: {} reported complete, {} warned about ({} had a real gap)",
        complete.into_inner(),
        warned.into_inner(),
        leaked.into_inner()
    );
    println!(
        "functions with `over` and `string_agg`: {} reported without ties, {} warned about, {} tables recalculated with another row order",
        unique.into_inner(),
        tied.into_inner(),
        repeated.into_inner()
    );
    println!(
        "cast: {} queries with casts reported safe, {} casts reported",
        safe_casts.into_inner(),
        bad_casts.into_inner()
    );
    println!("proven function contracts: {}", functions.into_inner());
    println!("suggested fixes applied and checked: {}", fixes.into_inner());
    println!("suggested contracts added and checked: {}", missing.into_inner());
    println!("`tested` contracts that could be proven: {}", provable.into_inner());
    println!("data sets run with rounded products: {}", rounded.into_inner());
    println!(
        "tables and contracts compared with DuckDB: {}, data sets with a runtime overflow: {}",
        compared.into_inner(),
        overflowed.into_inner()
    );
    println!(
        "data sets compared again without optimizers after an internal error in DuckDB: {}",
        crashed.into_inner()
    );
    println!(
        "programs refused by sqpt or DuckDB because of too many decimal places: {}",
        refused.into_inner()
    );
    let (time, i) = slowest.into_inner().unwrap();
    println!("slowest proof of a program: {} milliseconds (program {i})", time.as_millis());
    println!("problems: {}", failures.len());
    failures.is_empty()
}

/// The first mistake that this fault makes in the program and the data shows, such as a proven contract that the data breaks
fn mistake(text: &str, p: &Program, mut rng: Rng, good: &Proof, fault: Fault) -> Option<String> {
    let rounding = (fault == Fault::IgnoresRounding).then(|| (ROUND_SCALE, *rng.pick(&MODES)));
    let bad = prove_with(p, rounding.map(|r| r.0), fault);
    // Only look at contracts that the correct prover did not prove
    let wrong: Vec<_> = proven(&bad.outcomes)
        .into_iter()
        .filter(|(r, n, _)| !matches!(good.outcomes[*r][*n], Outcome::Proven(_)))
        .collect();
    let missing = |c: &&BadCast| !bad.casts.iter().any(|b| b.rel == c.rel && b.span == c.span);
    let poisoned = if good.casts.iter().any(|c| missing(&c)) {
        poisoned(p, &bad)
    } else {
        vec![]
    };
    let unstable = (0..p.rels.len()).any(|r| bad.stable(r) && !good.stable(r));
    if wrong.is_empty() && poisoned.is_empty() && !unstable {
        return None;
    }
    let pool = Pool::new(p, &(0..p.rels.len()).collect::<Vec<_>>());
    for _ in 0..DATASETS {
        let Some(db) = dataset(p, &pool, &mut rng, rounding) else {
            continue;
        };
        if tested_hold(p, &db)
            && let Some(r) = failed_cast(&poisoned, &db)
        {
            return Some(format!("{}: a cast fails", p.rels[r].name));
        }
        if unstable && let Err(r) = check_stable(p, &db, &bad) {
            return Some(format!("{}: the row order changes the result", p.rels[r].name));
        }
        if let Some((r, n)) = violations(p, &db, &wrong).first() {
            // Products in DuckDB are exact, so the rounding tests cannot be compared
            if rounding.is_none() && comparable(p, good, &db) {
                let mut duck = duck::Duck::new(true);
                if duck.setup(p) {
                    let result = duck.compare(p, &db, good, 100, &mut rng);
                    if let Err(e) = result.as_ref().map_err(|e| e.as_str())
                        && !duck::is_refusal(e)
                        && !duck::is_overflow(e)
                    {
                        panic!("{e}\n{text}");
                    }
                }
            }
            return Some(format!("{}: {}", p.rels[*r].name, p.claim_text(*r, &p.rels[*r].claims[*n])));
        }
    }
    None
}

/// For each fault, the number of a program that found it, as printed by `faults`. A wrong number only takes time, because the fault is
/// then searched for in all programs
const KNOWN: &str = include_str!("faults.txt");

/// The index of the program in `KNOWN`
fn known(fault: Fault) -> Option<u64> {
    let name = format!("{fault:?}");
    let number = KNOWN.lines().find_map(|l| l.strip_prefix(&name)?.strip_prefix(' '))?;
    number.parse::<u64>().ok()?.checked_sub(1)
}

type Found = OnceLock<(u64, String)>;

/// Tries these faults on one program, except those that are already found
fn try_faults(i: u64, faults: &[(Fault, &Found)]) {
    let (text, p, rng) = case(i);
    // The correct proof is needed only once
    let exact = prove(&p);
    for (fault, found) in faults {
        if found.get().is_some() {
            continue;
        }
        let what = if *fault == Fault::IgnoresRounding {
            mistake(&text, &p, rng.clone(), &prove_for(&p, Some(ROUND_SCALE)), *fault)
        } else {
            mistake(&text, &p, rng.clone(), &exact, *fault)
        };
        if let Some(what) = what {
            // Another thread may have found it at the same time
            let _ = found.set((i, what));
        }
    }
}

fn faults(save: bool) -> bool {
    let found: Vec<Found> = Fault::ALL.iter().map(|_| OnceLock::new()).collect();
    let all: Vec<(Fault, &Found)> = Fault::ALL.iter().copied().zip(&found).collect();
    let next = AtomicU64::new(0);
    parallel(|| {
        while let Some(x) = all.get(next.fetch_add(1, Relaxed) as usize) {
            if let Some(i) = known(x.0) {
                try_faults(i, &[*x]);
            }
        }
    });
    let searched = found.iter().filter(|f| f.get().is_none()).count();
    let next = AtomicU64::new(0);
    parallel(|| {
        loop {
            let i = next.fetch_add(1, Relaxed);
            let left: Vec<_> = all.iter().filter(|(_, f)| f.get().is_none()).copied().collect();
            if i >= 100_000 || left.is_empty() {
                return;
            }
            try_faults(i, &left);
        }
    });
    for (fault, found) in Fault::ALL.iter().zip(&found) {
        match found.get() {
            Some((i, claim)) => println!("found   {fault:?} (program {}, {claim})", i + 1),
            None => println!("missed  {fault:?}"),
        }
    }
    if save {
        let line = |(fault, f): &(Fault, &Found)| f.get().map(|(i, _)| format!("{fault:?} {}\n", i + 1));
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/faults.txt");
        std::fs::write(path, all.iter().filter_map(line).collect::<String>()).expect("write faults.txt");
    } else if searched > 0 {
        println!("faults that the programs in faults.txt did not find: {searched}. To make the next run faster, run this with `--save`");
    }
    found.iter().all(|f| f.get().is_some())
}
