//! どのデータベースでも使う、表の作成とデータの投入。

use ensuresql_core::emit::Emitter;
use ensuresql_core::eval::{Db, Value};
use ensuresql_core::ir::*;
use ensuresql_syntax::ast::Type;

fn is_source(rel: &Rel) -> bool {
    matches!(rel.kind, RelKind::Source { .. })
}

/// source の実テーブルと、モデルのビューを作る
pub fn create_tables(e: &Emitter) -> String {
    let mut sql = String::new();
    for (r, rel) in e.p.rels.iter().enumerate() {
        if is_source(rel) {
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
                    format!("{} {ty}", e.d.ident(&c.name))
                })
                .collect();
            sql += &format!(
                "drop table if exists {0} cascade; create table {0} ({1});\n",
                e.physical(r),
                cols.join(", ")
            );
        } else if matches!(rel.kind, RelKind::Model { .. }) {
            // PostgreSQL の create or replace view は、列の型や構成を変えられない
            sql += &format!("drop view if exists {} cascade;\n{}", e.physical(r), e.view_sql(r));
        }
    }
    sql
}

pub fn insert_rows(e: &Emitter, db: &Db) -> String {
    let literal = |v: &Value| match v {
        Value::Null => "null".into(),
        Value::Num(d) => d.to_string(),
        Value::Text(s) => e.d.string(s),
        Value::Date(s) => format!("date '{s}'"),
        Value::Bool(b) => b.to_string(),
        Value::Float(_) => unreachable!("source に浮動小数はない"),
    };
    let mut sql = String::new();
    for (r, _) in e.p.rels.iter().enumerate().filter(|(_, rel)| is_source(rel)) {
        let t = e.physical(r);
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
    sql
}

/// 表ごとに、それを持つモデル（CTE でなければ自分）
pub fn owners(p: &Program) -> Vec<RelId> {
    let mut owner: Vec<RelId> = (0..p.rels.len()).collect();
    for (r, rel) in p.rels.iter().enumerate() {
        if let RelKind::Model { ctes, .. } = &rel.kind {
            ctes.iter().for_each(|c| owner[*c] = r);
        }
    }
    owner
}
