//! `random`: runs programs on random data, and looks for anything that contradicts what sqpt says about them.

use crate::duck::{self, Duck};
use crate::*;
use sqpt_core::prove::Verdict;

/// What `random` did, to see that it tests enough of everything
#[derive(Default)]
struct Counts {
    grain: AtomicU64,
    not_null: AtomicU64,
    null: AtomicU64,
    range: AtomicU64,
    total: AtomicU64,
    implies: AtomicU64,
    values: AtomicU64,
    references: AtomicU64,
    all_rows: AtomicU64,
    other: AtomicU64,
    conditional: AtomicU64,
    executed: AtomicU64,
    skipped: AtomicU64,
    /// `case` expressions reported complete, those warned about, and how many of those really had a gap
    complete: AtomicU64,
    warned: AtomicU64,
    leaked: AtomicU64,
    /// Row numbers reported without ties, those warned about, and tables calculated again in another row order
    unique: AtomicU64,
    tied: AtomicU64,
    repeated: AtomicU64,
    safe_casts: AtomicU64,
    bad_casts: AtomicU64,
    functions: AtomicU64,
    fixes: AtomicU64,
    missing: AtomicU64,
    provable: AtomicU64,
    rounded: AtomicU64,
    compared: AtomicU64,
    overflowed: AtomicU64,
    crashed: AtomicU64,
    refused: AtomicU64,
}

fn add(to: &AtomicU64, n: usize) {
    to.fetch_add(n as u64, Relaxed);
}

/// One run of `random`, shared by all threads
#[derive(Default)]
struct Run {
    counts: Counts,
    /// The time and the number of the program
    slowest: Mutex<(Duration, u64)>,
    failures: Mutex<Vec<String>>,
}

/// A program and what sqpt says about it
struct Subject<'a> {
    text: &'a str,
    p: &'a Program,
    proof: &'a Proof,
    proven: Vec<(RelId, usize, &'a Outcome)>,
    /// See `marked`
    marked: Vec<(RelId, usize, bool, Program)>,
    /// See `poisoned`
    poisoned: Vec<(RelId, Program)>,
}

impl Subject<'_> {
    fn describe(&self, db: &Db, r: RelId, n: usize) -> String {
        describe(self.text, self.p, db, r, n)
    }
}

pub fn random(count: u64, seed: u64) -> bool {
    let next = AtomicU64::new(0);
    let run = Run::default();
    parallel(|| {
        let mut duck = Duck::new(true);
        loop {
            let i = next.fetch_add(1, Relaxed);
            if i >= count || run.failures.lock().unwrap().len() >= 5 {
                return;
            }
            let (text, p, rng) = case(seed.wrapping_mul(1_000_000_007).wrapping_add(i));
            run.program(i, &text, &p, rng, &mut duck);
        }
    });
    run.report(count, seed)
}

impl Run {
    fn fail(&self, what: String) {
        self.failures.lock().unwrap().push(what);
    }

    /// Counts what a check looked at, or reports what it found
    fn check(&self, count: &AtomicU64, result: Result<u64, String>, problem: &str, text: &str) {
        match result {
            Ok(n) => add(count, n as usize),
            Err(e) => self.fail(format!("[{problem}]\n{e}\n{text}")),
        }
    }

    fn program(&self, i: u64, text: &str, p: &Program, mut rng: Rng, duck: &mut Duck) {
        let n = &self.counts;
        self.check(
            &n.functions,
            check_functions(p, &mut rng),
            "counterexample to a function contract",
            text,
        );
        let proof = &self.timed_proof(i, text, p);
        self.check(&n.fixes, check_fixes(p, proof), "wrong suggested fix", text);
        self.check(
            &n.missing,
            check_missing(p, proof, &mut rng.clone()),
            "wrong suggested contract",
            text,
        );
        self.check(&n.provable, check_provable(p, proof), "wrong suggestion to prove", text);
        let mut subject = Subject {
            text,
            p,
            proof,
            proven: proven_or_provable(proof),
            marked: marked(p, proof),
            poisoned: poisoned(p, proof),
        };
        self.count(&subject);
        let pool = pool(p);
        // How many data sets were compared on DuckDB. DUCK if no more should be
        let mut in_duck = 0;
        for _ in 0..DATASETS {
            let Some(db) = dataset(p, &pool, &mut rng, None) else {
                add(&n.skipped, 1);
                continue;
            };
            add(&n.executed, 1);
            let fine = self.data_set(&mut subject, &db) && self.on_duckdb(&subject, &db, duck, &mut in_duck, &mut rng);
            if !fine {
                break;
            }
        }
        // The proof for a dialect that rounds products. No rounding mode may violate it
        let proof = prove_for(p, Some(ROUND_SCALE));
        let proven = proven_or_provable(&proof);
        for i in 0..DATASETS / 2 {
            let mode = MODES[i % MODES.len()];
            let Some(db) = dataset(p, &pool, &mut rng, Some((ROUND_SCALE, mode))) else {
                continue;
            };
            add(&n.rounded, 1);
            if let Some((r, n)) = violations(p, &db, &proven).first() {
                self.fail(format!(
                    "[counterexample when products use {mode:?}]\n{}",
                    subject.describe(&db, *r, *n)
                ));
                break;
            }
        }
    }

    fn timed_proof(&self, i: u64, text: &str, p: &Program) -> Proof {
        let start = Instant::now();
        let proof = prove(p);
        let time = start.elapsed();
        {
            let mut slowest = self.slowest.lock().unwrap();
            *slowest = (*slowest).max((time, i + 1));
        }
        if time > SLOW {
            self.fail(format!("[the proof takes too long: {} seconds]\n{text}", time.as_secs()));
        }
        proof
    }

    /// Counts what sqpt says about a program
    fn count(&self, s: &Subject) {
        let n = &self.counts;
        for (r, c, o) in &s.proven {
            let kind = match s.p.rels[*r].claims[*c].kind {
                ClaimKind::Grain(_) => &n.grain,
                ClaimKind::NotNull(_) => &n.not_null,
                ClaimKind::IsNull(_) => &n.null,
                ClaimKind::Cmp(..) | ClaimKind::NullOr(..) => &n.range,
                ClaimKind::SumEq(..) => &n.total,
                ClaimKind::Implies(..) => &n.implies,
                ClaimKind::OneOf { .. } => &n.values,
                ClaimKind::References(..) | ClaimKind::Covers(..) => &n.references,
                ClaimKind::All(..) => &n.all_rows,
                ClaimKind::Row(_) => &n.other,
            };
            add(kind, 1);
            add(&n.conditional, (o.verdict() == Verdict::Conditional) as usize);
        }
        for (_, _, warned, _) in &s.marked {
            add(if *warned { &n.warned } else { &n.complete }, 1);
        }
        add(&n.bad_casts, s.proof.casts.len());
        add(&n.safe_casts, s.poisoned.len());
        let items = s.p.rels.iter().filter_map(Rel::query).flat_map(|q| &q.items);
        let ordered = |e: &Expr| e.windows().iter().filter(|w| w.needs_order()).count() + e.string_aggs().len();
        let ties = s.proof.ties.iter().filter(|t| t.column.is_some()).count();
        add(&n.tied, s.proof.ties.len());
        add(&n.unique, items.map(ordered).sum::<usize>() - ties);
    }

    /// Checks everything that sqpt says about the program on one data set. Returns false to go on with the next program
    fn data_set(&self, s: &mut Subject, db: &Db) -> bool {
        let p = s.p;
        if let Some((r, n)) = violations(p, db, &s.proven).first() {
            self.fail(format!("[counterexample]\n{}", s.describe(db, *r, *n)));
            return false;
        }
        match check_stable(p, db, s.proof) {
            Ok(n) => add(&self.counts.repeated, n as usize),
            Err(r) => {
                let what = format!("[no ties reported, but the row order changes the result] {}", p.rels[r].name);
                self.fail(format!("{what}\n{}", s.describe(db, r, 0)));
                return false;
            }
        }
        if !s.poisoned.is_empty()
            && tested_hold(p, db)
            && let Some(r) = failed_cast(&s.poisoned, db)
        {
            let what = format!("[a cast fails without a report] {}", p.rels[r].name);
            self.fail(format!("{what}\n{}", s.describe(db, r, 0)));
            return false;
        }
        if !s.marked.is_empty() && tested_hold(p, db) {
            let mut marked = std::mem::take(&mut s.marked);
            marked.retain(|gap| !self.leaks(s, gap, db));
            s.marked = marked;
        }
        true
    }

    /// Whether a row falls into the gap of a `case`. That is a problem if sqpt did not warn about it
    fn leaks(&self, s: &Subject, (r, c, warned, with_mark): &(RelId, usize, bool, Program), db: &Db) -> bool {
        let mut result = db.clone();
        if compute(with_mark, &mut result, &[*r], None).is_err() {
            return false;
        }
        let is_mark = |row: &Vec<Value>| matches!(&row[*c], Value::Text(s) if s == MARK);
        let leak = result[*r].iter().flatten().any(is_mark);
        if leak && *warned {
            add(&self.counts.leaked, 1);
        } else if leak {
            let what = format!("[gap in a case without a warning] {} column {c}", s.p.rels[*r].name);
            self.fail(format!("{what}\n{}", s.describe(&result, *r, 0)));
        }
        leak
    }

    /// Compares some of the data sets with DuckDB. Returns false to go on with the next program
    fn on_duckdb(&self, s: &Subject, db: &Db, duck: &mut Duck, in_duck: &mut usize, rng: &mut Rng) -> bool {
        let n = &self.counts;
        let p = s.p;
        if *in_duck >= DUCK || !comparable(p, s.proof, db) {
            return true;
        }
        if *in_duck == 0 && !duck.setup(p) {
            add(&n.refused, 1);
            *in_duck = DUCK;
            return true;
        }
        *in_duck += 1;
        let mut result = duck.compare(p, db, s.proof, 5, rng);
        if result.as_ref().is_err_and(|e| duck::is_internal_error(e)) {
            // Compare everything again without optimizers. If that fails too, treat it as a problem
            add(&n.crashed, 1);
            let mut plain = Duck::new(false);
            plain.setup(p);
            result = plain.compare(p, db, s.proof, 100, rng);
            // The connection cannot be used after an internal error
            *duck = Duck::new(true);
            duck.setup(p);
        }
        match result {
            Ok(k) => add(&n.compared, k as usize),
            // An overflow is a runtime error, not a silently wrong value
            Err(e) if duck::is_overflow(&e) => add(&n.overflowed, 1),
            Err(e) if duck::is_refusal(&e) => {
                *in_duck = DUCK;
                add(&n.refused, 1);
            }
            Err(e) => {
                self.fail(format!(
                    "[DuckDB and the evaluator disagree]\n{e}\n{}",
                    s.describe(db, p.rels.len() - 1, 0)
                ));
                return false;
            }
        }
        true
    }

    /// Returns whether there are no problems
    fn report(&self, count: u64, seed: u64) -> bool {
        let failures = self.failures.lock().unwrap();
        failures.iter().for_each(|f| println!("{f}\n"));
        let c = &self.counts;
        let n = |x: &AtomicU64| x.load(Relaxed);
        let kinds = [
            ("grain", &c.grain),
            ("NOT NULL", &c.not_null),
            ("NULL", &c.null),
            ("range", &c.range),
            ("total", &c.total),
            ("implies", &c.implies),
            ("values", &c.values),
            ("references", &c.references),
            ("all rows", &c.all_rows),
            ("other conditions", &c.other),
        ];
        println!("generated programs: {count} (seed {seed})");
        println!(
            "proven contracts: {} ({}; conditional: {})",
            kinds.iter().map(|(_, x)| n(x)).sum::<u64>(),
            kinds.map(|(name, x)| format!("{name} {}", n(x))).join(" / "),
            n(&c.conditional)
        );
        println!("data sets run: {}, given up: {}", n(&c.executed), n(&c.skipped));
        println!(
            "case without else: {} reported complete, {} warned about ({} had a real gap)",
            n(&c.complete),
            n(&c.warned),
            n(&c.leaked)
        );
        println!(
            "functions with `over` and `string_agg`: {} reported without ties, {} warned about, {} tables recalculated with another row order",
            n(&c.unique),
            n(&c.tied),
            n(&c.repeated)
        );
        println!(
            "cast: {} queries with casts reported safe, {} casts reported",
            n(&c.safe_casts),
            n(&c.bad_casts)
        );
        println!("proven function contracts: {}", n(&c.functions));
        println!("suggested fixes applied and checked: {}", n(&c.fixes));
        println!("suggested contracts added and checked: {}", n(&c.missing));
        println!("`tested` contracts that could be proven: {}", n(&c.provable));
        println!("data sets run with rounded products: {}", n(&c.rounded));
        println!(
            "tables and contracts compared with DuckDB: {}, data sets with a runtime overflow: {}",
            n(&c.compared),
            n(&c.overflowed)
        );
        println!(
            "data sets compared again without optimizers after an internal error in DuckDB: {}",
            n(&c.crashed)
        );
        println!(
            "programs refused by sqpt or DuckDB because of too many decimal places: {}",
            n(&c.refused)
        );
        let (time, i) = *self.slowest.lock().unwrap();
        println!("slowest proof of a program: {} milliseconds (program {i})", time.as_millis());
        println!("problems: {}", failures.len());
        failures.is_empty()
    }
}
