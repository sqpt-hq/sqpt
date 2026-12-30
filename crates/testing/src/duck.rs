//! 出力した SQL を DuckDB で実行し、評価器の結果と照合する。

use duckdb::Connection;
use ensuresql_core::emit::ident;
use ensuresql_core::eval::{Db, Row, Value, holds};
use ensuresql_core::ir::*;
use ensuresql_core::search::Rng;
use ensuresql_syntax::ast::Type;

pub struct Duck {
    c: Connection,
}

fn table(rel: &Rel) -> Option<String> {
    match &rel.kind {
        RelKind::Source { table, .. } => Some(table.iter().map(|t| ident(t)).collect::<Vec<_>>().join(".")),
        _ => None,
    }
}

fn literal(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Num(d) => d.to_string(),
        Value::Text(s) => format!("'{s}'"),
        Value::Date(s) => format!("date '{s}'"),
        Value::Bool(b) => b.to_string(),
        Value::Float(_) => unreachable!("source に浮動小数はない"),
    }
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

impl Duck {
    pub fn new() -> Duck {
        let c = Connection::open_in_memory().expect("DuckDB を開く");
        // DuckDB 2.0.1 は、結合した後の sum を HAVING などで絞ると、この最適化が誤って行を消すことがある。
        // 最小の例は docs/duckdb-sum-statistics.sql。直った版に上げたら、この設定を外す
        c.execute_batch("set threads = 1; set disabled_optimizers = 'statistics_propagation'; create schema raw;")
            .unwrap();
        Duck { c }
    }

    pub fn setup(&mut self, p: &Program) {
        let mut sql = String::new();
        for (r, rel) in p.rels.iter().enumerate() {
            if let Some(t) = table(rel) {
                let cols: Vec<_> = rel
                    .cols
                    .iter()
                    .map(|c| {
                        let ty = match c.ty {
                            Type::Int => "integer",
                            Type::Decimal => "decimal(12, 2)",
                            Type::Text => "varchar",
                            Type::Date => "date",
                            _ => "boolean",
                        };
                        format!("{} {ty}", ident(&c.name))
                    })
                    .collect();
                sql += &format!("create or replace table {t} ({});\n", cols.join(", "));
            } else if matches!(rel.kind, RelKind::Model { .. }) {
                sql += &p.view_sql(r);
            }
        }
        self.c
            .execute_batch(&sql)
            .unwrap_or_else(|e| panic!("DuckDB で実行できない SQL: {e}\n{sql}"));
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
    /// `percent` は、契約のテスト SQL を照合する割合（判定そのものは評価器が全件を確かめる）
    pub fn compare(&self, p: &Program, db: &Db, percent: usize, rng: &mut Rng) -> Result<u64, String> {
        let mut n = 0;
        let mut sql = String::new();
        for (r, rel) in p.rels.iter().enumerate() {
            let Some(t) = table(rel) else { continue };
            sql += &format!("delete from {t};");
            let rows = db[r].as_ref().unwrap();
            if !rows.is_empty() {
                let v: Vec<_> = rows
                    .iter()
                    .map(|r| format!("({})", r.iter().map(literal).collect::<Vec<_>>().join(", ")))
                    .collect();
                sql += &format!("insert into {t} values {};", v.join(", "));
            }
        }
        self.c.execute_batch(&sql).map_err(|e| format!("{e}\n{sql}"))?;
        let mut owner: Vec<RelId> = (0..p.rels.len()).collect();
        for (r, rel) in p.rels.iter().enumerate() {
            if let RelKind::Model { ctes, .. } = &rel.kind {
                ctes.iter().for_each(|c| owner[*c] = r);
            }
        }
        for (r, rel) in p.rels.iter().enumerate() {
            for (_, what, sql) in p.source_tests(r) {
                if !rng.chance(percent) {
                    continue;
                }
                if self.empty(&sql)? {
                    n += 1;
                } else {
                    return Err(format!("前提のテストが失敗: {what}\n{sql}"));
                }
            }
            if matches!(rel.kind, RelKind::Model { .. }) {
                let cols: Vec<_> = rel.cols.iter().map(|c| format!("{}::varchar", ident(&c.name))).collect();
                let mut got = self.rows(&format!("select {} from {}", cols.join(", "), ident(&rel.name)))?;
                let want: &Vec<Row> = db[r].as_ref().unwrap();
                let total = got.len();
                for w in want {
                    match got.iter().position(|g| w.iter().zip(g).all(|(a, b)| same(a, b))) {
                        Some(i) => drop(got.swap_remove(i)),
                        None => return Err(format!("{}: DuckDB にない行 {w:?}（DuckDB は {total} 行）", rel.name)),
                    }
                }
                if !got.is_empty() {
                    return Err(format!("{}: DuckDB にだけある行 {got:?}", rel.name));
                }
                n += 1;
            }
            for c in &rel.claims {
                if !rng.chance(percent) {
                    continue;
                }
                let Ok(want) = holds(db, r, &c.kind) else { continue };
                let sql = p.claim_test_sql(owner[r], r, &c.kind);
                if self.empty(&sql)? != want {
                    return Err(format!(
                        "契約の判定が違う（評価器は {want}）: {}: {}\n{sql}",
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
