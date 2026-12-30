//! ランダム試験と壊す試験。
//!
//! - `random [件数] [種]`: 「証明済み」の契約を、前提を満たすデータで実行して破れないか確かめる
//! - `export [件数] [種]`: PostgreSQL で照合するための SQL と期待値を出力する（postgres/check.mjs が読む）
//! - `faults`: 証明器にわざと誤りを入れ、ランダム試験で見つかるか確かめる

mod duck;
mod export;
mod generate;
mod sql;

use ensuresql_core::eval::{Db, compute, holds};
use ensuresql_core::ir::*;
use ensuresql_core::prove::{Fault, Outcome, prove, prove_with};
use ensuresql_core::search::{Pool, Rng, random_sources};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// 1つのプログラムで試すデータの数。このうち DUCK 個は DuckDB でも実行する
const DATASETS: usize = 60;
const DUCK: usize = 2;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u64| args.get(i).map_or(d, |s| s.parse().expect("数値を指定してください"));
    let ok = match args.first().map(String::as_str) {
        Some("random") => random(num(1, 10_000), num(2, 1)),
        Some("faults") => faults(),
        Some("export") => export::postgres(num(1, 1_000), num(2, 1)),
        _ => {
            eprintln!("使い方: random [件数] [種] | faults | export [件数] [種]");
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

/// 前提を満たすデータを1つ作り、全モデルを計算する。計算をあきらめたら None
fn dataset(p: &Program, pool: &Pool, rng: &mut Rng) -> Option<Db> {
    let all: Vec<RelId> = (0..p.rels.len()).collect();
    let mut db = random_sources(p, &all, pool, 5, rng);
    compute(p, &mut db, &all).ok()?;
    Some(db)
}

/// 証明済みの契約のうち、このデータで破れているもの。頼っている `tested` が破れているものは除く
fn violations(p: &Program, db: &Db, proven: &[(RelId, usize, &Outcome)]) -> Vec<(RelId, usize)> {
    let ok = |r: RelId, n: usize| holds(db, r, &p.rels[r].claims[n].kind).unwrap_or(true);
    proven
        .iter()
        .filter(|(r, n, o)| {
            let Outcome::Proven(deps) = o else { return false };
            deps.iter().all(|(t, m)| ok(*t, *m)) && !ok(*r, *n)
        })
        .map(|(r, n, _)| (*r, *n))
        .collect()
}

fn proven(outcomes: &[Vec<Outcome>]) -> Vec<(RelId, usize, &Outcome)> {
    let all = outcomes
        .iter()
        .enumerate()
        .flat_map(|(r, v)| v.iter().enumerate().map(move |(n, o)| (r, n, o)));
    all.filter(|(_, _, o)| matches!(o, Outcome::Proven(_))).collect()
}

fn describe(text: &str, p: &Program, db: &Db, r: RelId, n: usize) -> String {
    let mut s = format!(
        "{text}\n破れた契約: {}: {}\n",
        p.rels[r].name,
        p.claim_text(r, &p.rels[r].claims[n])
    );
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
    let n = std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(2).max(1));
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(&f);
        }
    });
}

fn random(count: u64, seed: u64) -> bool {
    let next = AtomicU64::new(0);
    let kinds: [AtomicU64; 4] = Default::default();
    let conditional = AtomicU64::new(0);
    let (executed, skipped, compared) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let failures = Mutex::new(vec![]);
    parallel(|| {
        let mut duck = duck::Duck::new();
        loop {
            let i = next.fetch_add(1, Relaxed);
            if i >= count || failures.lock().unwrap().len() >= 5 {
                return;
            }
            let (text, p, mut rng) = case(seed.wrapping_mul(1_000_000_007).wrapping_add(i));
            let proof = prove(&p);
            let proven = proven(&proof.outcomes);
            for (r, n, o) in &proven {
                let k = match p.rels[*r].claims[*n].kind {
                    ClaimKind::Grain(_) => 0,
                    ClaimKind::NotNull(_) => 1,
                    ClaimKind::Cmp(..) => 2,
                    _ => 3,
                };
                kinds[k].fetch_add(1, Relaxed);
                conditional.fetch_add(matches!(o, Outcome::Proven(d) if !d.is_empty()) as u64, Relaxed);
            }
            let pool = Pool::new(&p, &(0..p.rels.len()).collect::<Vec<_>>());
            let mut in_duck = 0;
            for _ in 0..DATASETS {
                let Some(db) = dataset(&p, &pool, &mut rng) else {
                    skipped.fetch_add(1, Relaxed);
                    continue;
                };
                executed.fetch_add(1, Relaxed);
                if let Some((r, n)) = violations(&p, &db, &proven).first() {
                    failures
                        .lock()
                        .unwrap()
                        .push(format!("【反例】\n{}", describe(&text, &p, &db, *r, *n)));
                    break;
                }
                if in_duck < DUCK {
                    if in_duck == 0 {
                        duck.setup(&p);
                    }
                    in_duck += 1;
                    match duck.compare(&p, &db, 5, &mut rng) {
                        Ok(n) => compared.fetch_add(n, Relaxed),
                        Err(e) => {
                            failures.lock().unwrap().push(format!(
                                "【DuckDB と評価器の不一致】\n{e}\n{}",
                                describe(&text, &p, &db, p.rels.len() - 1, 0)
                            ));
                            break;
                        }
                    };
                }
            }
        }
    });
    let failures = failures.into_inner().unwrap();
    failures.iter().for_each(|f| println!("{f}\n"));
    let [g, nn, c, s] = kinds.map(|k| k.into_inner());
    println!("生成 {count} 件（種 {seed}）");
    println!(
        "証明された契約 {} 件（grain {g} / NOT NULL {nn} / 範囲 {c} / 合計 {s}、うち条件付き {}）",
        g + nn + c + s,
        conditional.into_inner()
    );
    println!(
        "実行したデータ {} 組、計算をあきらめたデータ {} 組",
        executed.into_inner(),
        skipped.into_inner()
    );
    println!("DuckDB と照合した表と契約 {} 件", compared.into_inner());
    println!("問題 {} 件", failures.len());
    failures.is_empty()
}

fn faults() -> bool {
    let mut all = true;
    for &fault in Fault::ALL {
        let next = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        let found: Mutex<Option<(u64, String)>> = Mutex::new(None);
        parallel(|| {
            while !done.load(Relaxed) {
                let i = next.fetch_add(1, Relaxed);
                if i >= 100_000 {
                    return;
                }
                let (text, p, mut rng) = case(i);
                let (good, bad) = (prove(&p), prove_with(&p, fault));
                // 正しい証明器が証明しなかった契約だけを見る
                let wrong: Vec<_> = proven(&bad.outcomes)
                    .into_iter()
                    .filter(|(r, n, _)| !matches!(good.outcomes[*r][*n], Outcome::Proven(_)))
                    .collect();
                if wrong.is_empty() {
                    continue;
                }
                let pool = Pool::new(&p, &(0..p.rels.len()).collect::<Vec<_>>());
                for _ in 0..DATASETS {
                    let Some(db) = dataset(&p, &pool, &mut rng) else { continue };
                    if let Some((r, n)) = violations(&p, &db, &wrong).first() {
                        let mut duck = duck::Duck::new();
                        duck.setup(&p);
                        duck.compare(&p, &db, 100, &mut rng).unwrap_or_else(|e| panic!("{e}\n{text}"));
                        done.store(true, Relaxed);
                        found
                            .lock()
                            .unwrap()
                            .get_or_insert((i, format!("{}: {}", p.rels[*r].name, p.claim_text(*r, &p.rels[*r].claims[*n]))));
                        return;
                    }
                }
            }
        });
        match found.into_inner().unwrap() {
            Some((i, claim)) => println!("検出   {fault:?}（{} 件目、{claim}）", i + 1),
            None => {
                all = false;
                println!("見逃し {fault:?}");
            }
        }
    }
    all
}
