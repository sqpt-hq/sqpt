//! Runs the generated SQL on DuckDB and compares it with the evaluator.

use crate::sql::{at_fixed_time, create_tables, insert_rows, owners, shown};
use duckdb::Connection;
use sqpt_core::dialect::DuckDb;
use sqpt_core::emit::Emitter;
use sqpt_core::eval::{Db, Row, Value, holds};
use sqpt_core::ir::*;
use sqpt_core::prove::Proof;
use sqpt_core::search::Rng;
use sqpt_syntax::time::format_timestamp;

pub struct Duck {
    c: Connection,
}

/// Whether the text from DuckDB and the value of the evaluator are the same
fn same(v: &Value, s: &Option<String>) -> bool {
    match (v, s) {
        (Value::Null, None) => true,
        (Value::Null, _) | (_, None) => false,
        (Value::Num(d), Some(s)) => {
            // Only the number of trailing zeros may differ
            let t = if s.contains('.') {
                s.trim_end_matches('0').trim_end_matches('.')
            } else {
                s
            };
            d.to_string() == if t == "-0" { "0" } else { t }
        }
        (Value::Float(x), Some(s)) => {
            let y: f64 = s.parse().unwrap();
            (x.0 - y).abs() <= 1e-9 * x.0.abs().max(1.0)
        }
        (Value::Text(a) | Value::Date(a), Some(s)) => a == s,
        (Value::Timestamp(t) | Value::TimestampTz(t), Some(s)) => format_timestamp(*t) == *s,
        (Value::Bool(b), Some(s)) => b.to_string() == *s,
    }
}

fn emitter(p: &Program) -> Emitter<'_> {
    Emitter {
        p,
        d: &DuckDb,
        schema: None,
    }
}

/// Whether DuckDB refuses a product because of too many decimal places. For a query in `with` that no other query reads, it does so only
/// when a contract is tested
pub fn is_refusal(error: &str) -> bool {
    error.contains("Out of Range Error: Needed scale")
}

/// Whether a number does not fit its type. This can also happen when a comparison converts both sides to one type with many decimal places
pub fn is_overflow(error: &str) -> bool {
    let to_decimal = error.starts_with("Conversion Error: Casting value") && error.contains(" to type DECIMAL(");
    error.starts_with("Out of Range Error: Overflow") || (to_decimal && error.contains("value is out of range!"))
}

/// An internal error in DuckDB, not wrong SQL or a different result
pub fn is_internal_error(e: &str) -> bool {
    e.starts_with("INTERNAL Error") || e.starts_with("Invalid Error: unordered_map")
}

impl Duck {
    /// If `optimize` is false, turns off all optimizers
    pub fn new(optimize: bool) -> Duck {
        let c = Connection::open_in_memory().expect("open DuckDB");
        // In DuckDB 2.0.1, this optimizer can wrongly remove rows when HAVING and the like filter on a sum after a join.
        // common_subplan can change the value of an aggregate when the same table is joined twice.
        // Small examples are in docs/duckdb-sum-statistics.sql and docs/duckdb-common-subplan.sql. Remove this setting after updating to a fixed version
        c.execute_batch("set threads = 1; set timezone = 'America/New_York'; set disabled_optimizers = 'statistics_propagation,common_subplan'; create schema raw;")
            .unwrap();
        if !optimize {
            c.execute_batch("pragma disable_optimizer;").unwrap();
        }
        Duck { c }
    }

    /// False if sqpt or DuckDB refuses the program because of too many decimal places, which is an error and not a silently wrong value
    pub fn setup(&mut self, p: &Program) -> bool {
        let refused = sqpt_core::dialect::check(p, &DuckDb, None);
        if refused.iter().any(|e| e.message.contains("too many decimal places")) {
            return false;
        }
        // Drop the models of the previous program. Even with the same name, a view cannot replace a table or the other way round
        let old = "select 'drop view \"' || view_name || '\"' from duckdb_views() where not internal and schema_name = 'main'
            union all select 'drop table \"' || table_name || '\"' from duckdb_tables() where not internal and schema_name = 'main'";
        let mut sql: String = self
            .rows(old)
            .unwrap()
            .iter()
            .map(|r| format!("{};\n", r[0].as_ref().unwrap()))
            .collect();
        sql += &create_tables(&emitter(p));
        match self.c.execute_batch(&at_fixed_time(&sql)) {
            Ok(()) => true,
            Err(e) if is_refusal(&e.to_string()) => false,
            Err(e) => panic!("DuckDB cannot run this SQL: {e}\n{sql}"),
        }
    }

    fn rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let run = || -> duckdb::Result<_> {
            let mut st = self.c.prepare(&at_fixed_time(sql))?;
            let mut rows = st.query([])?;
            let mut out = vec![];
            while let Some(r) = rows.next()? {
                let n = r.as_ref().column_count();
                out.push((0..n).map(|i| r.get(i)).collect::<duckdb::Result<Vec<Option<String>>>>()?);
            }
            Ok(out)
        };
        run().map_err(|e| format!("{e}\n{sql}"))
    }

    /// Compares the results of all models, the test SQL of all contracts, and the test SQL of the source declarations
    /// Tables whose order can have ties are not compared, because either result is correct
    /// `percent` is the share of contracts whose test SQL is compared (the evaluator itself checks all contracts)
    pub fn compare(&self, p: &Program, db: &Db, proof: &Proof, percent: usize, rng: &mut Rng) -> Result<u64, String> {
        let mut n = 0;
        let e = emitter(p);
        let sql = insert_rows(&e, db);
        self.c.execute_batch(&at_fixed_time(&sql)).map_err(|e| format!("{e}\n{sql}"))?;
        let owner = owners(p);
        for (r, rel) in p.rels.iter().enumerate() {
            let tests = e.source_tests(r);
            let combined = e.combined_source_test(r, &tests).map(|sql| ("the combined test".into(), sql));
            for (what, sql) in tests.into_iter().map(|t| (t.text, t.sql)).chain(combined) {
                if !rng.chance(percent) {
                    continue;
                }
                if self.empty(&sql)? {
                    n += 1;
                } else {
                    return Err(format!("a test of the assumptions failed: {what}\n{sql}"));
                }
            }
            if !proof.stable(r) {
                continue;
            }
            if matches!(rel.kind, RelKind::Model { .. }) {
                let cols: Vec<_> = rel.cols.iter().map(|c| shown(&e, c)).collect();
                let mut from = vec![e.physical(r)];
                // The calculation without views that `sqpt show` uses
                if rng.chance(percent) {
                    from.push(format!("(\n{}\n) as t", e.calculation_sql(r)));
                }
                for from in from {
                    let mut got = self.rows(&format!("select {} from {from}", cols.join(", ")))?;
                    let want: &Vec<Row> = db[r].as_ref().unwrap();
                    let total = got.len();
                    for w in want {
                        match got.iter().position(|g| w.iter().zip(g).all(|(a, b)| same(a, b))) {
                            Some(i) => drop(got.swap_remove(i)),
                            None => return Err(format!("{}: row missing in DuckDB: {w:?} (DuckDB has {total} rows)", rel.name)),
                        }
                    }
                    if !got.is_empty() {
                        return Err(format!("{}: extra rows in DuckDB: {got:?}", rel.name));
                    }
                    n += 1;
                }
            }
            for c in &rel.claims {
                // Compare the total with the source table only if that has no ties either
                let other = c.kind.other().is_none_or(|t| proof.stable(t));
                if !other || !rng.chance(percent) {
                    continue;
                }
                let Ok(want) = holds(p, db, r, &c.kind) else { continue };
                let sql = e.claim_test_sql(owner[r], r, &c.kind);
                if self.empty(&sql)? != want {
                    return Err(format!(
                        "different result for a contract (the evaluator says {want}): {}: {}\n{sql}",
                        rel.name,
                        p.claim_text(r, c)
                    ));
                }
                n += 1;
            }
        }
        Ok(n)
    }

    fn empty(&self, sql: &str) -> Result<bool, String> {
        self.rows(&format!("select count(*)::varchar from ({sql}) as violations"))
            .map(|r| r[0][0].as_deref() == Some("0"))
    }
}
