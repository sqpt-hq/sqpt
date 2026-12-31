//! SQL の方言ごとのアダプタ。
//!
//! アダプタの役割は、その意味を各方言の SQL で正確に再現すること。
//! 再現できない構文は `check` でエラーにする。前提にしている意味は次のとおり。
//!
//! - 割り算と avg の結果は浮動小数。整数同士でも切り捨てない
//! - int と decimal の足し算、引き算、掛け算、合計には誤差がない（桁あふれは実行時エラー）。
//!   decimal 同士の積だけは丸める方言があり、`product_scale` で証明器に伝える
//! - `1.5` のような定数は decimal
//! - 名前の大文字と小文字は区別しない（実テーブルの名前だけは、書いたとおりに渡す）
//!
//! 新しい方言は `Dialect` を実装し、`ALL` に加える。

use crate::ir::*;
use sqpt_syntax::ast::{BinOp, Type};
use sqpt_syntax::{Dec, Diagnostic};

pub trait Dialect: Sync {
    fn name(&self) -> &'static str;

    /// 実際のデータベースで動かして、証明器の意味と一致することを確かめたか
    fn verified(&self) -> bool;

    /// 出力先を指定しないとき、ビューが作られるスキーマ
    fn default_schema(&self) -> Option<&'static str> {
        None
    }

    /// ビューの出力先のスキーマの指定が必須か
    fn requires_schema(&self) -> bool {
        false
    }

    /// 名前。必要なら引用符を付ける
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) {
            format!("\"{}\"", name.to_ascii_lowercase())
        } else {
            name.into()
        }
    }

    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    /// 誤差のない小数の定数
    fn decimal(&self, v: Dec) -> String {
        if v.is_int() { format!("{v}.0") } else { v.to_string() }
    }

    /// 重複を除く `union` の書き方
    fn union_distinct(&self) -> &'static str {
        "union"
    }

    /// `union` でつなぐ、NULL だけの列
    fn null(&self, _: Type) -> String {
        "null".into()
    }

    /// 割り算と avg を浮動小数にするために変換する型。None なら変換しなくても浮動小数になる
    fn float_type(&self) -> Option<&'static str>;

    /// bool の min / max が使えないときの代わりの関数
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        None
    }

    /// decimal 同士の積が小数何桁に丸められうるか。None なら誤差がない
    fn product_scale(&self) -> Option<u32> {
        None
    }

    /// decimal の定数に書ける小数の桁数
    fn max_scale(&self) -> u32 {
        18
    }

    /// 表の名前の長さの上限（バイト）。超えた分を黙って切り詰める方言では、別のモデルと同じ名前になりうる
    fn max_name(&self) -> usize {
        usize::MAX
    }

    /// SELECT の結果をテーブルに保存する文。すでにあれば置き換える
    fn create_table(&self, name: &str, select: &str) -> String {
        format!("create or replace table {name} as\n{select};\n")
    }

    /// 列の型が宣言と違うときに行を返す SQL。`table` は実テーブルの名前、`from` はその SQL での表記
    fn type_test(&self, table: &[String], from: &str, column: &str, ty: Type) -> String;
}

/// 使える方言。先頭が既定
pub const ALL: [&dyn Dialect; 4] = [&DuckDb, &Postgres, &BigQuery, &Snowflake];

pub fn find(name: &str) -> Option<&'static dyn Dialect> {
    ALL.into_iter().find(|d| d.name() == name)
}

/// どれかの方言で、引用符なしでは名前に使えない単語。引用符が不要な方言で付けても害はない
const RESERVED: &str = " unique trailing to summarize some returning primary placing pivot_wider pivot array variadic initially default \
unpivot desc null analyse column fetch pivot_longer both collate constraint do foreign create cast describe check leading asymmetric \
asc for deferrable symmetric references only show analyze into lambda tuple unpack tablesample verbose struct similar semi overlaps \
positional collation map isnull try_cast authorization glob generated asof freeze notnull columns at binary concurrently anti xmltable \
xmlnamespaces xmlforest xmlexists trim xmlparse xmlconcat timestamp substring setof row time precision position bit overlay xmlelement \
out numeric interval nullif grouping_id values integer nchar struct national varchar grouping treat int char inout decimal dec \
xmlserialize xmlattributes float xmlpi character real none extract bigint smallint xmlroot boolean coalesce user current_date \
current_time current_timestamp localtime localtimestamp current_user session_user current_role current_schema current_catalog date text \
table system_user merge_action json json_array json_object json_scalar json_serialize json_table json_query json_value json_exists normalize \
greatest least \
assert_rows_modified contains cube current define enum escape exclude following groups hash if ignore lookup merge new no nulls of \
partition preceding proto range recursive respect rollup rows set unbounded unnest within \
account alter connect connection database delete drop grant gscluster increment insert issue minus organization raise regexp revoke \
rlike sample schema start trigger update view whenever ";

fn needs_quote(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || RESERVED.split(' ').any(|w| w == lower)
}

fn one_of(names: &[&str]) -> String {
    names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")
}

pub struct DuckDb;

impl Dialect for DuckDb {
    fn name(&self) -> &'static str {
        "duckdb"
    }
    fn verified(&self) -> bool {
        true
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("main")
    }
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) { format!("\"{name}\"") } else { name.into() }
    }
    fn float_type(&self) -> Option<&'static str> {
        None
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
        let ok = match ty {
            Type::Int => format!(
                "typeof({c}) in ({})",
                one_of(&[
                    "TINYINT",
                    "SMALLINT",
                    "INTEGER",
                    "BIGINT",
                    "HUGEINT",
                    "UTINYINT",
                    "USMALLINT",
                    "UINTEGER",
                    "UBIGINT",
                    "UHUGEINT"
                ])
            ),
            Type::Decimal => format!("typeof({c}) like 'DECIMAL%'"),
            Type::Text => format!("typeof({c}) = 'VARCHAR'"),
            Type::Date => format!("typeof({c}) = 'DATE'"),
            Type::Bool => format!("typeof({c}) = 'BOOLEAN'"),
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        format!("select typeof({c}) as actual_type from {from} where not ({ok}) limit 1")
    }
}

pub struct Postgres;

impl Dialect for Postgres {
    fn name(&self) -> &'static str {
        "postgres"
    }
    fn verified(&self) -> bool {
        true
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("public")
    }
    fn create_table(&self, name: &str, select: &str) -> String {
        // PostgreSQL に create or replace table はない。ほかのビューが参照していれば、cascade で消さずにエラーにする
        format!("begin;\ndrop table if exists {name};\ncreate table {name} as\n{select};\ncommit;\n")
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("double precision")
    }
    fn max_name(&self) -> usize {
        63
    }
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        Some(("bool_and", "bool_or"))
    }
    /// 型のない NULL を2つつなぐと text になり、3つ目の数値とつなげない
    fn null(&self, ty: Type) -> String {
        let name = match ty {
            Type::Int => "integer",
            Type::Decimal => "numeric",
            Type::Text => "text",
            Type::Date => "date",
            Type::Bool => "boolean",
            Type::Float => "double precision",
        };
        format!("cast(null as {name})")
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
        let names: &[&str] = match ty {
            Type::Int => &["smallint", "integer", "bigint"],
            Type::Decimal => &["numeric"],
            Type::Text => &["text", "character varying"],
            Type::Date => &["date"],
            Type::Bool => &["boolean"],
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        let mut ok = format!("pg_typeof({c})::text in ({})", one_of(names));
        if ty == Type::Decimal {
            // numeric には NaN と無限大も入る。範囲の証明はこれらがないことを前提にしている
            ok += &format!(" and ({c} is null or {c}::text not in ('NaN', 'Infinity', '-Infinity'))");
        }
        format!("select pg_typeof({c})::text as actual_type, {c} as actual_value from {from} where not ({ok}) limit 1")
    }
}

pub struct BigQuery;

impl Dialect for BigQuery {
    fn union_distinct(&self) -> &'static str {
        "union distinct"
    }
    fn name(&self) -> &'static str {
        "bigquery"
    }
    fn verified(&self) -> bool {
        false
    }
    /// ビューの中の参照には、データセットの名前が必須
    fn requires_schema(&self) -> bool {
        true
    }
    fn ident(&self, name: &str) -> String {
        // 表の名前は大文字と小文字が区別されるので、変えない
        if needs_quote(name) { format!("`{name}`") } else { name.into() }
    }
    fn string(&self, s: &str) -> String {
        let s = s
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        format!("'{s}'")
    }
    /// `1.5` と書くと浮動小数になる
    fn decimal(&self, v: Dec) -> String {
        format!("numeric '{v}'")
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("float64")
    }
    /// NUMERIC の小数は9桁まで
    fn product_scale(&self) -> Option<u32> {
        Some(9)
    }
    fn max_scale(&self) -> u32 {
        9
    }
    fn type_test(&self, table: &[String], _: &str, c: &str, ty: Type) -> String {
        let like = match ty {
            Type::Int => "INT64",
            Type::Decimal => "NUMERIC%",
            Type::Text => "STRING%",
            Type::Date => "DATE",
            Type::Bool => "BOOL",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        let (name, dataset) = table.split_last().expect("at least one name");
        let dataset: String = dataset.iter().map(|p| self.ident(p) + ".").collect();
        format!(
            "select data_type as actual_type from {dataset}INFORMATION_SCHEMA.COLUMNS where table_name = {} and lower(column_name) = {} and data_type not like '{like}'",
            self.string(name),
            self.string(c.trim_matches('`'))
        )
    }
}

pub struct Snowflake;

impl Dialect for Snowflake {
    fn name(&self) -> &'static str {
        "snowflake"
    }
    fn verified(&self) -> bool {
        false
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("public")
    }
    /// 引用符のない名前は大文字として扱われるので、引用符を付けるときは大文字に揃える
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) {
            format!("\"{}\"", name.to_ascii_uppercase())
        } else {
            name.into()
        }
    }
    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("double")
    }
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        Some(("booland_agg", "boolor_agg"))
    }
    /// 積の小数は、両辺の桁数の和か12桁の小さい方（どちらかが12桁を超えていれば、その桁数）
    fn product_scale(&self) -> Option<u32> {
        Some(12)
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type) -> String {
        let like = match ty {
            Type::Int => "NUMBER(%,0)%",
            Type::Decimal => "NUMBER(%",
            Type::Text => "VARCHAR%",
            Type::Date => "DATE%",
            Type::Bool => "BOOLEAN%",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        format!(
            "select system$typeof({c}) as actual_type from {from} where {c} is not null and system$typeof({c}) not like '{like}' limit 1"
        )
    }
}

/// この方言で、証明と同じ意味の SQL を出力できるか
pub fn check(p: &Program, d: &dyn Dialect, schema: Option<&str>) -> Vec<Diagnostic> {
    let mut errors = vec![];
    let target = schema.or(d.default_schema());
    for rel in &p.rels {
        let mut exprs: Vec<&Expr> = vec![];
        for c in &rel.claims {
            for e in c.kind.row_condition().iter().chain(c.kind.when()) {
                errors.extend(problems(e, d).into_iter().map(|m| Diagnostic::new(c.span, m)));
            }
        }
        if matches!(rel.kind, RelKind::Model { .. }) && rel.name.len() > d.max_name() {
            errors.push(Diagnostic::new(
                rel.span,
                format!("model `{}`: {} names can have at most {} bytes", rel.name, d.name(), d.max_name()),
            ));
        }
        match &rel.kind {
            RelKind::Source { table, checks, .. } => {
                for m in checks.iter().flat_map(|e| problems(e, d)) {
                    errors.push(Diagnostic::new(rel.span, format!("check of source `{}`: {m}", rel.name)));
                }
                if d.requires_schema() && table.len() < 2 {
                    errors.push(
                        Diagnostic::new(
                            rel.span,
                            format!("{} needs a dataset name for the table of source `{}`", d.name(), rel.name),
                        )
                        .note("write `source name from dataset.table (...)`"),
                    );
                }
                let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
                if let [.., s, t] = &table[..]
                    && target.is_some_and(|x| same(x, s))
                    && let Some(m) = p.rels.iter().find(|m| matches!(m.kind, RelKind::Model { .. }) && same(&m.name, t))
                {
                    errors.push(Diagnostic::new(
                        m.span,
                        format!(
                            "the output of model `{}` would have the same name as the table of source `{}`, {s}.{t}",
                            m.name, rel.name
                        ),
                    ));
                }
            }
            _ => {
                // union なら、つなぐ SELECT のほうで調べる
                let Some(query) = rel.query() else { continue };
                exprs.extend(query.tables.iter().filter_map(|t| t.on.as_ref()));
                exprs.extend(query.items.iter().chain(&query.where_).chain(&query.group_by).chain(&query.having));
                for e in exprs {
                    for m in problems(e, d) {
                        errors.push(Diagnostic::new(rel.span, format!("`{}`, `{}`: {m}", rel.name, p.show(query, e))));
                    }
                }
            }
        }
    }
    errors
}

fn scale_error(d: &dyn Dialect) -> String {
    format!(
        "{} decimals have at most {} decimal places, so this constant cannot be represented exactly",
        d.name(),
        d.max_scale()
    )
}

fn problems(e: &Expr, d: &dyn Dialect) -> Vec<String> {
    let mut v: Vec<String> = e.children().into_iter().flat_map(|c| problems(c, d)).collect();
    match e {
        Expr::Num { value, .. } if value.scale() > d.max_scale() => v.push(scale_error(d)),
        _ => {}
    }
    v
}

/// 契約が守られていても、この方言では計算結果が変わりうる場所
pub fn warnings(p: &Program, d: &dyn Dialect) -> Vec<Diagnostic> {
    let Some(scale) = d.product_scale() else { return vec![] };
    let mut out = vec![];
    for rel in &p.rels {
        let Some(q) = rel.query() else { continue };
        let ty = p.query_col_ty(q);
        let rounds = |e: &&Expr| rounded_product(e, &ty);
        let mut places: Vec<String> = q
            .items
            .iter()
            .zip(&rel.cols)
            .filter(|(e, _)| rounds(e))
            .map(|(_, c)| format!("the values of column `{}`", c.name))
            .collect();
        let conditions = q
            .tables
            .iter()
            .filter_map(|t| t.on.as_ref())
            .chain(&q.where_)
            .chain(&q.group_by)
            .chain(&q.having);
        places.extend(conditions.filter(rounds).map(|e| format!("the rows decided by `{}`", p.show(q, e))));
        if !places.is_empty() {
            out.push(
                Diagnostic::new(
                    rel.span,
                    format!("on {}, some results of `{}` may change: {}", d.name(), rel.name, places.join(", ")),
                )
                .note(format!("the product of two decimals may be rounded to {scale} decimal places"))
                .note("proven contracts still hold, because the proofs take this rounding into account"),
            );
        }
    }
    out
}

/// decimal 同士の積を含むか
fn rounded_product(e: &Expr, ty: &impl Fn(usize, usize) -> Type) -> bool {
    let decimal = |x: &Expr| x.ty(ty) == Some(Type::Decimal);
    matches!(e, Expr::Bin(BinOp::Mul, a, b) if decimal(a) && decimal(b)) || e.children().into_iter().any(|c| rounded_product(c, ty))
}
