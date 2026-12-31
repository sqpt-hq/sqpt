//! 出力した SQL を DuckDB で実行し、評価器の結果と照合する。

use crate::sql::{create_tables, insert_rows, owners};
use duckdb::Connection;
use sqpt_core::dialect::DuckDb;
use sqpt_core::emit::Emitter;
use sqpt_core::eval::{Db, Row, Value, holds};
use sqpt_core::ir::*;
use sqpt_core::prove::Proof;
use sqpt_core::search::Rng;

pub struct Duck {
    c: Connection,
}

/// DuckDB の文字列表現と評価器の値が同じか
fn same(v: &Value, s: &Option<String>) -> bool {
    match (v, s) {
        (Value::Null, None) => true,
        (Value::Null, _) | (_, None) => false,
        (Value::Num(d), Some(s)) => {
            // 末尾の0の数だけが違ってよい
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

/// DuckDB の内部のエラー（SQL の誤りや、結果の違いではない）
pub fn is_internal_error(e: &str) -> bool {
    e.starts_with("INTERNAL Error") || e.starts_with("Invalid Error: unordered_map")
}

impl Duck {
    /// `optimize` が偽なら、最適化をすべて切る
    pub fn new(optimize: bool) -> Duck {
        let c = Connection::open_in_memory().expect("open DuckDB");
        // DuckDB 2.0.1 は、結合した後の sum を HAVING などで絞ると、この最適化が誤って行を消すことがある。
        // common_subplan は、同じ表を2回結合したときに集計の値を変えることがある。
        // 小さな例は docs/duckdb-sum-statistics.sql と docs/duckdb-common-subplan.sql。直った版に上げたら、この設定を外す
        c.execute_batch("set threads = 1; set disabled_optimizers = 'statistics_propagation,common_subplan'; create schema raw;")
            .unwrap();
        if !optimize {
            c.execute_batch("pragma disable_optimizer;").unwrap();
        }
        Duck { c }
    }

    pub fn setup(&mut self, p: &Program) {
        // 前の件のモデルを消す。同じ名前でも、ビューとテーブルの間は置き換えられない
        let old = "select 'drop view \"' || view_name || '\"' from duckdb_views() where not internal and schema_name = 'main'
            union all select 'drop table \"' || table_name || '\"' from duckdb_tables() where not internal and schema_name = 'main'";
        let mut sql: String = self
            .rows(old)
            .unwrap()
            .iter()
            .map(|r| format!("{};\n", r[0].as_ref().unwrap()))
            .collect();
        sql += &create_tables(&emitter(p));
        self.c
            .execute_batch(&sql)
            .unwrap_or_else(|e| panic!("DuckDB cannot run this SQL: {e}\n{sql}"));
    }

    fn rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let run = || -> duckdb::Result<_> {
            let mut st = self.c.prepare(sql)?;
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

    /// 全モデルの結果、全契約のテスト SQL、source の前提のテスト SQL を照合する
    /// 並び順が同点になりうる表は、どちらの結果も正しいので照合しない
    /// `percent` は、契約のテスト SQL を照合する割合（判定そのものは評価器が全件を確かめる）
    pub fn compare(&self, p: &Program, db: &Db, proof: &Proof, percent: usize, rng: &mut Rng) -> Result<u64, String> {
        let mut n = 0;
        let e = emitter(p);
        let sql = insert_rows(&e, db);
        self.c.execute_batch(&sql).map_err(|e| format!("{e}\n{sql}"))?;
        let owner = owners(p);
        for (r, rel) in p.rels.iter().enumerate() {
            for (what, sql) in e.source_tests(r).into_iter().map(|t| (t.text, t.sql)) {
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
                let cols: Vec<_> = rel.cols.iter().map(|c| format!("{}::varchar", e.d.ident(&c.name))).collect();
                let mut from = vec![e.physical(r)];
                // `sqpt show` が使う、ビューを使わない計算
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
                // 参照元との合計の比較は、参照元も同点がないときだけ
                let other = if let ClaimKind::SumEq(_, t, _) = c.kind {
                    proof.stable(t)
                } else {
                    true
                };
                if !other || !rng.chance(percent) {
                    continue;
                }
                let Ok(want) = holds(db, r, &c.kind) else { continue };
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
