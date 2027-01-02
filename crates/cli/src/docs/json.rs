//! `catalog.json`: the catalog for other tools

use super::catalog::*;
use crate::report::Counts;
use serde_json::{Value, json};
use sqpt_core::NAME;
use sqpt_core::ir::RelId;
use std::collections::BTreeSet;

impl Status {
    fn json(&self) -> Value {
        match self {
            Status::Conditional(tests) => json!({ "status": self.name(), "if_these_tests_pass": tests }),
            Status::Tested(why) => json!({ "status": self.name(), "reason": why }),
            _ => json!({ "status": self.name() }),
        }
    }
}

impl Statement {
    fn json(&self) -> Value {
        let mut v = json!({ "text": self.text });
        if !self.code.is_empty() {
            v["code"] = json!(self.code);
        }
        for (k, x) in self.status.json().as_object().expect("an object") {
            v[k] = x.clone();
        }
        v
    }
}

/// `docs` writes nothing if a contract is unproven, so that number is left out
fn counts(n: &Counts) -> Value {
    json!({ "proven": n.proven, "conditional": n.conditional, "tested": n.tested })
}

impl Catalog {
    pub fn json(&self) -> Value {
        let column = |(r, c): &Column| json!({ "table": self.tables[r].name, "column": self.column((*r, *c)).name });
        let columns = |v: &BTreeSet<Column>| v.iter().map(column).collect::<Vec<_>>();
        let names = |v: &BTreeSet<RelId>| v.iter().map(|r| self.tables[r].name.as_str()).collect::<Vec<_>>();
        let known = |v: &[Statement]| v.iter().map(Statement::json).collect::<Vec<_>>();
        let function_names = |v: &BTreeSet<usize>| v.iter().map(|f| self.functions[*f].name.as_str()).collect::<Vec<_>>();
        let tables = self.tables.values().map(|t| {
            let step = |i: &Inside| {
                let from = i.from.iter().map(|x| match t.with.get(&x.0) {
                    Some(w) => json!({ "with": w.name, "column": w.columns[x.1].name }),
                    None => column(x),
                });
                json!({ "calculation": i.code, "from": from.collect::<Vec<_>>() })
            };
            json!({
                "name": t.name,
                "kind": t.kind,
                "database_name": t.database_name,
                "storage": t.storage,
                "data_file": t.data,
                "description": t.description,
                "grain": t.grain,
                "known": known(&t.statements),
                "contracts": t.contracts.as_ref().map(counts),
                "columns": t.columns.iter().zip(&t.inside).map(|(c, i)| json!({
                    "last_step": step(i),
                    "name": c.name,
                    "type": c.ty,
                    "description": c.description.as_ref().map(|d| &d.text),
                    "description_from": c.description.as_ref().and_then(|d| d.from.as_ref()).map(column),
                    "known": known(&c.known),
                    "calculation": c.calculation.iter().map(|s| json!({ "with_column": (!s.name.is_empty()).then_some(&s.name), "code": s.code })).collect::<Vec<_>>(),
                    "from": columns(&c.from),
                    "origins": columns(&c.origins),
                    "used_in_columns": columns(&c.to),
                    "used_for_rows_in": names(&c.filters),
                    "use_count": c.users().len(),
                })).collect::<Vec<_>>(),
                "with": t.with.values().map(|w| json!({
                    "name": w.name,
                    "description": w.description,
                    "grain": w.grain,
                    "known": known(&w.statements),
                    "columns": w.columns.iter().map(|c| json!({
                        "name": c.name,
                        "type": c.ty,
                        "description": c.description,
                        "known": known(&c.known),
                        "last_step": step(&c.inside),
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "reads": names(&t.reads),
                "read_by": names(&t.read_by),
                "use_count": t.read_by.len(),
                "affects": names(&t.affects),
                "functions": function_names(&t.functions),
                "file": t.file,
                "page": t.page,
            })
        });
        let functions = self.functions.iter().map(|f| {
            json!({
                "name": f.name,
                "description": f.description,
                "parameters": f.params[..f.params.len() - 1].iter().map(|(n, t, d)| json!({ "name": n, "type": t, "description": d })).collect::<Vec<_>>(),
                "returns": f.params.last().map(|(_, t, d)| json!({ "type": t, "description": d })),
                "known": known(&f.statements),
                "contracts": counts(&f.contracts),
                "calculation": f.calculation,
                "used_in_models": names(&f.models),
                "used_in_functions": function_names(&f.functions),
                "use_count": f.models.len() + f.functions.len(),
                "call_count": f.calls,
                "file": f.file,
                "page": f.page,
            })
        });
        json!({
            "generator": NAME,
            "title": self.title,
            "contracts": counts(&self.contracts()),
            "models": self.beyond_grain.1,
            "models_with_more_than_grain": self.beyond_grain.0,
            "tables": tables.collect::<Vec<_>>(),
            "functions": functions.collect::<Vec<_>>(),
        })
    }
}
