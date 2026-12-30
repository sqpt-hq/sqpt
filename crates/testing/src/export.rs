//! PostgreSQL で照合するための SQL と期待値を、1行1件の JSON で出力する。

use crate::sql::{create_tables, insert_rows, owners};
use crate::{case, dataset};
use ensuresql_core::dialect::{self, Postgres};
use ensuresql_core::emit::Emitter;
use ensuresql_core::eval::{Value, holds};
use ensuresql_core::ir::*;
use ensuresql_core::prove::prove;
use ensuresql_core::search::Pool;
use std::io::Write;

fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => o.extend(['\\', c]),
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}

fn value(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Num(d) => format!("[\"n\",{}]", json(&d.to_string())),
        Value::Float(f) => format!("[\"f\",{}]", json(&f.0.to_string())),
        Value::Text(s) | Value::Date(s) => format!("[\"s\",{}]", json(s)),
        Value::Bool(b) => format!("[\"s\",\"{b}\"]"),
    }
}

pub fn postgres(count: u64, seed: u64) -> bool {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for i in 0..count {
        let (text, p, mut rng) = case(seed.wrapping_mul(1_000_000_007).wrapping_add(i));
        assert!(dialect::check(&p, &Postgres, None).is_empty());
        let e = Emitter {
            p: &p,
            d: &Postgres,
            schema: None,
        };
        let pool = Pool::new(&p, &(0..p.rels.len()).collect::<Vec<_>>());
        let proof = prove(&p);
        let owner = owners(&p);
        let mut data = vec![];
        for _ in 0..2 {
            let Some(db) = dataset(&p, &pool, &mut rng, None) else { continue };
            // [SQL, 期待する行]。契約のテストは、合格なら空の配列、不合格なら true（1行以上）
            let mut queries = vec![];
            for (r, rel) in p.rels.iter().enumerate() {
                for (_, _, sql) in e.source_tests(r) {
                    if rng.chance(20) {
                        queries.push(format!("[{},[]]", json(&sql)));
                    }
                }
                if !proof.stable(r) {
                    continue;
                }
                if matches!(rel.kind, RelKind::Model { .. }) {
                    let cols: Vec<_> = rel.cols.iter().map(|c| format!("{0}::text as {0}", e.d.ident(&c.name))).collect();
                    let sql = format!("select {} from {}", cols.join(", "), e.physical(r));
                    let rows: Vec<_> = db[r]
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|r| format!("[{}]", r.iter().map(value).collect::<Vec<_>>().join(",")))
                        .collect();
                    queries.push(format!("[{},[{}]]", json(&sql), rows.join(",")));
                }
                for c in &rel.claims {
                    let other = if let ClaimKind::SumEq(_, t, _) = c.kind {
                        proof.stable(t)
                    } else {
                        true
                    };
                    if other
                        && rng.chance(5)
                        && let Ok(ok) = holds(&db, r, &c.kind)
                    {
                        let sql = e.claim_test_sql(owner[r], r, &c.kind);
                        queries.push(format!("[{},{}]", json(&sql), if ok { "[]" } else { "true" }));
                    }
                }
            }
            data.push(format!(
                "{{\"insert\":{},\"queries\":[{}]}}",
                json(&insert_rows(&e, &db)),
                queries.join(",")
            ));
        }
        let line = format!(
            "{{\"text\":{},\"setup\":{},\"data\":[{}]}}",
            json(&text),
            json(&create_tables(&e)),
            data.join(",")
        );
        if writeln!(out, "{line}").is_err() {
            return false;
        }
    }
    true
}
