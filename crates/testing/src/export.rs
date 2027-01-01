//! Writes SQL and expected results to compare on PostgreSQL, as one JSON object per line.

use crate::sql::{at_fixed_time, create_tables, insert_rows, owners, shown};
use crate::{case, comparable, dataset};
use sqpt_core::dialect::{self, Postgres};
use sqpt_core::emit::Emitter;
use sqpt_core::eval::{Value, holds};
use sqpt_core::ir::*;
use sqpt_core::prove::prove;
use sqpt_core::search::Pool;
use sqpt_syntax::time::format_timestamp;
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
        Value::Timestamp(t) | Value::TimestampTz(t) => format!("[\"s\",{}]", json(&format_timestamp(*t))),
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
            if !comparable(&p, &proof, &db) {
                continue;
            }
            // [SQL, expected rows]. For the test of a contract, an empty array if it passes, and true (at least one row) if it fails
            let mut queries = vec![];
            for (r, rel) in p.rels.iter().enumerate() {
                let tests = e.source_tests(r);
                let combined = e.combined_source_test(r, &tests);
                for sql in tests.into_iter().map(|t| t.sql).chain(combined) {
                    if rng.chance(20) {
                        queries.push(format!("[{},[]]", json(&sql)));
                    }
                }
                if !proof.stable(r) {
                    continue;
                }
                if matches!(rel.kind, RelKind::Model { .. }) {
                    let cols: Vec<_> = rel
                        .cols
                        .iter()
                        .map(|c| format!("{} as {}", shown(&e, c), e.d.ident(&c.name)))
                        .collect();
                    let select = |from: &str| json(&format!("select {} from {from}", cols.join(", ")));
                    let rows: Vec<_> = db[r]
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|r| format!("[{}]", r.iter().map(value).collect::<Vec<_>>().join(",")))
                        .collect();
                    let rows = rows.join(",");
                    queries.push(format!("[{},[{rows}]]", select(&e.physical(r))));
                    // The calculation without views that `sqpt show` uses
                    if rng.chance(20) {
                        queries.push(format!("[{},[{rows}]]", select(&format!("(\n{}\n) as t", e.calculation_sql(r)))));
                    }
                }
                for c in &rel.claims {
                    let other = c.kind.other().is_none_or(|t| proof.stable(t));
                    if other
                        && rng.chance(5)
                        && let Ok(ok) = holds(&p, &db, r, &c.kind)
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
        if writeln!(out, "{}", at_fixed_time(&line)).is_err() {
            return false;
        }
    }
    true
}
