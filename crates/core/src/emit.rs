//! 普通の SQL（DuckDB）を出力する。

use crate::NAME;
use crate::ir::*;
use ensuresql_syntax::ast::{JoinKind, Type};

/// DuckDB で引用符なしでは使えない単語のうち、この言語で名前に使えるもの
const QUOTED: &str = " unique trailing to summarize some returning primary placing pivot_wider pivot array variadic initially default \
unpivot desc null analyse column fetch pivot_longer both collate constraint do foreign create cast describe check leading asymmetric \
asc for deferrable symmetric references only show analyze into lambda tuple unpack tablesample verbose struct similar semi overlaps \
positional collation map isnull try_cast authorization glob generated asof freeze notnull columns at binary concurrently anti xmltable \
xmlnamespaces xmlforest xmlexists trim xmlparse xmlconcat timestamp substring setof row time precision position bit overlay xmlelement \
out numeric interval nullif grouping_id values integer nchar struct national varchar grouping treat int char inout decimal dec \
xmlserialize xmlattributes float xmlpi character real none extract bigint smallint xmlroot boolean coalesce user current_date \
current_time current_timestamp localtime localtimestamp current_user session_user current_role current_schema current_catalog date text ";

pub fn ident(name: &str) -> String {
    if !name.is_ascii() || QUOTED.split(' ').any(|w| w == name) {
        format!("\"{name}\"")
    } else {
        name.into()
    }
}

fn string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 式を SQL にする。`col` は列の表示を決める。
pub fn expr(e: &Expr, col: &dyn Fn(usize, usize) -> String) -> String {
    let sub = |x: &Expr| match x {
        Expr::Col(..) | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_) | Expr::Null | Expr::Coalesce(_) | Expr::Case(..) | Expr::Agg(..) => {
            expr(x, col)
        }
        Expr::Num { value, .. } if !value.is_negative() => expr(x, col),
        _ => format!("({})", expr(x, col)),
    };
    let list = |l: &[Expr]| l.iter().map(|x| expr(x, col)).collect::<Vec<_>>().join(", ");
    let not = |n: bool| if n { "not " } else { "" };
    match e {
        Expr::Col(t, c) => col(*t, *c),
        Expr::Num { value, decimal } => {
            if *decimal && value.is_int() {
                format!("{value}.0")
            } else {
                value.to_string()
            }
        }
        Expr::Str(s) => string(s),
        Expr::Date(d) => format!("date '{d}'"),
        Expr::Bool(b) => b.to_string(),
        Expr::Null => "null".into(),
        Expr::Neg(x) => format!("-{}", sub(x)),
        Expr::Not(x) => format!("not {}", sub(x)),
        Expr::Bin(op, a, b) => {
            // and / or の同じ演算子の左側と、and / or の中の比較には括弧を付けない
            let side = |x: &Expr, left: bool| match x {
                Expr::Bin(o, ..) if !op.is_arith() && !op.is_comparison() && (o.is_comparison() || (left && o == op)) => expr(x, col),
                Expr::IsNull(..) if !op.is_arith() && !op.is_comparison() => expr(x, col),
                _ => sub(x),
            };
            format!("{} {} {}", side(a, true), op.sql(), side(b, false))
        }
        Expr::IsNull(x, n) => format!("{} is {}null", sub(x), not(*n)),
        Expr::In(x, l, n) => format!("{} {}in ({})", sub(x), not(*n), list(l)),
        Expr::Between(x, a, b, n) => format!("{} {}between {} and {}", sub(x), not(*n), sub(a), sub(b)),
        Expr::Coalesce(l) => format!("coalesce({})", list(l)),
        Expr::Case(w, els) => {
            let mut s = "case".to_string();
            for (c, v) in w {
                s += &format!(" when {} then {}", expr(c, col), expr(v, col));
            }
            if let Some(x) = els {
                s += &format!(" else {}", expr(x, col));
            }
            s + " end"
        }
        Expr::Agg(f, d, a) => match a {
            None => "count(*)".into(),
            Some(a) => format!("{}({}{})", f.name(), if *d { "distinct " } else { "" }, expr(a, col)),
        },
    }
}

impl Program {
    /// クエリの中の列を `別名.列` で表示する
    pub fn show(&self, q: &Query, e: &Expr) -> String {
        expr(e, &|t, c| {
            format!("{}.{}", ident(&q.tables[t].alias), ident(&self.rels[q.tables[t].rel].cols[c].name))
        })
    }

    /// SQL の中での参照名（source は実テーブル、ほかは名前）
    fn physical(&self, r: RelId) -> String {
        match &self.rels[r].kind {
            RelKind::Source { table, .. } => table.iter().map(|p| ident(p)).collect::<Vec<_>>().join("."),
            _ => ident(&self.rels[r].name),
        }
    }

    pub fn select_sql(&self, r: RelId) -> String {
        let rel = &self.rels[r];
        let q = rel.query().expect("source には SELECT がない");
        let items: Vec<_> = q
            .items
            .iter()
            .zip(&rel.cols)
            .map(|(e, c)| format!("  {} as {}", self.show(q, e), ident(&c.name)))
            .collect();
        let mut s = format!("select{}\n{}", if q.distinct { " distinct" } else { "" }, items.join(",\n"));
        for t in &q.tables {
            let kw = match t.join {
                None => "from",
                Some(JoinKind::Inner) => "join",
                Some(JoinKind::Left) => "left join",
                Some(JoinKind::Cross) => "cross join",
            };
            s += &format!("\n{kw} {} as {}", self.physical(t.rel), ident(&t.alias));
            if let Some(on) = &t.on {
                s += &format!(" on {}", self.show(q, on));
            }
        }
        if let Some(w) = &q.where_ {
            s += &format!("\nwhere {}", self.show(q, w));
        }
        if !q.group_by.is_empty() {
            let keys: Vec<_> = q.group_by.iter().map(|k| self.show(q, k)).collect();
            s += &format!("\ngroup by {}", keys.join(", "));
        }
        if let Some(h) = &q.having {
            s += &format!("\nhaving {}", self.show(q, h));
        }
        s
    }

    fn with_sql(&self, ctes: &[RelId]) -> String {
        if ctes.is_empty() {
            return String::new();
        }
        let parts: Vec<_> = ctes
            .iter()
            .map(|c| {
                format!(
                    "{} as (\n  {}\n)",
                    ident(&self.rels[*c].name),
                    self.select_sql(*c).replace('\n', "\n  ")
                )
            })
            .collect();
        format!("with {}\n", parts.join(",\n"))
    }

    /// モデルの SELECT 文
    pub fn model_sql(&self, r: RelId) -> String {
        let RelKind::Model { ctes, .. } = &self.rels[r].kind else {
            panic!("モデルではない")
        };
        format!("{}{}", self.with_sql(ctes), self.select_sql(r))
    }

    /// ビューを作る SQL。契約をコメントとして添える
    pub fn view_sql(&self, r: RelId) -> String {
        let rel = &self.rels[r];
        let mut s = String::new();
        for c in &rel.claims {
            s += &format!("-- {}\n", self.claim_text(r, c));
        }
        s + &format!("create or replace view {} as\n{};\n", ident(&rel.name), self.model_sql(r))
    }

    /// 契約を元の言語の書き方で表示する
    pub fn claim_text(&self, r: RelId, c: &Claim) -> String {
        let cols = &self.rels[r].cols;
        let body = match &c.kind {
            ClaimKind::Grain(g) => format!("grain {}", g.iter().map(|i| cols[*i].name.clone()).collect::<Vec<_>>().join(", ")),
            ClaimKind::NotNull(i) => format!("{} is not null", cols[*i].name),
            ClaimKind::Cmp(i, op, v) => format!("{} {} {v}", cols[*i].name, op.sql()),
            ClaimKind::SumEq(i, t, j) => {
                format!(
                    "sum({}) = sum({}.{})",
                    cols[*i].name, self.rels[*t].name, self.rels[*t].cols[*j].name
                )
            }
            ClaimKind::Row(e) => expr(e, &|_, c| cols[c].name.clone()),
        };
        let grain = matches!(c.kind, ClaimKind::Grain(_));
        let s = match &c.tested {
            Some(why) if grain => format!("{body} tested because {}", string(why)),
            Some(why) => format!("tested {body} because {}", string(why)),
            None if grain => body,
            None => format!("ensures {body}"),
        };
        s.replace(['\n', '\r'], " ")
    }

    /// 契約に違反する行を返す SQL（0行なら合格）。`owner` は CTE を持つモデル
    pub fn claim_test_sql(&self, owner: RelId, r: RelId, kind: &ClaimKind) -> String {
        let with = match &self.rels[owner].kind {
            RelKind::Model { ctes, .. } if owner != r || matches!(kind, ClaimKind::SumEq(_, t, _) if ctes.contains(t)) => {
                self.with_sql(ctes)
            }
            _ => String::new(),
        };
        let cols = &self.rels[r].cols;
        let from = self.physical(r);
        let row = |cond: String| format!("select * from {from} where not ({cond})");
        let body = match kind {
            ClaimKind::Grain(g) => {
                let g = g.iter().map(|i| ident(&cols[*i].name)).collect::<Vec<_>>().join(", ");
                format!("select {g}, count(*) as row_count from {from} group by {g} having count(*) > 1")
            }
            ClaimKind::NotNull(i) => row(format!("{} is not null", ident(&cols[*i].name))),
            ClaimKind::Cmp(i, op, v) => row(format!("{} {} {v}", ident(&cols[*i].name), op.sql())),
            ClaimKind::Row(e) => row(expr(e, &|_, c| ident(&cols[c].name))),
            ClaimKind::SumEq(i, t, j) => format!(
                "select * from (\n  select\n    (select sum({}) from {from}) as actual,\n    (select sum({}) from {}) as expected\n) as t\nwhere actual is distinct from expected",
                ident(&cols[*i].name),
                ident(&self.rels[*t].cols[*j].name),
                self.physical(*t)
            ),
        };
        format!("{with}{body}")
    }

    /// source の宣言（証明の前提）を確かめる SQL。(名前, 内容, SQL)
    pub fn source_tests(&self, r: RelId) -> Vec<(String, String, String)> {
        let rel = &self.rels[r];
        let RelKind::Source {
            grain, not_null, checks, ..
        } = &rel.kind
        else {
            return vec![];
        };
        let from = self.physical(r);
        let mut out = vec![];
        for c in &rel.cols {
            let n = ident(&c.name);
            let ok = match c.ty {
                Type::Int => format!(
                    "typeof({n}) in ('TINYINT', 'SMALLINT', 'INTEGER', 'BIGINT', 'HUGEINT', 'UTINYINT', 'USMALLINT', 'UINTEGER', 'UBIGINT', 'UHUGEINT')"
                ),
                Type::Decimal => format!("typeof({n}) like 'DECIMAL%'"),
                Type::Text => format!("typeof({n}) = 'VARCHAR'"),
                Type::Date => format!("typeof({n}) = 'DATE'"),
                Type::Bool => format!("typeof({n}) = 'BOOLEAN'"),
                Type::Float => unreachable!("source に浮動小数は宣言できない"),
            };
            out.push((
                format!("{}_type", c.name),
                format!("{} {}", c.name, c.ty.name()),
                format!("select typeof({n}) as actual_type from {from} where not ({ok}) limit 1"),
            ));
        }
        if let Some(g) = grain {
            let k = ClaimKind::Grain(g.clone());
            let text = self.claim_text(
                r,
                &Claim {
                    kind: k.clone(),
                    tested: None,
                    span: rel.span,
                },
            );
            out.push(("grain".into(), text, self.claim_test_sql(r, r, &k)));
        }
        for (i, c) in rel.cols.iter().enumerate() {
            if not_null[i] {
                out.push((
                    format!("{}_not_null", c.name),
                    format!("{} not null", c.name),
                    self.claim_test_sql(r, r, &ClaimKind::NotNull(i)),
                ));
            }
        }
        for (i, e) in checks.iter().enumerate() {
            let text = expr(e, &|_, c| rel.cols[c].name.clone()).replace(['\n', '\r'], " ");
            out.push((
                format!("check_{}", i + 1),
                format!("check ({text})"),
                self.claim_test_sql(r, r, &ClaimKind::Row(e.clone())),
            ));
        }
        out
    }
}

/// 生成したファイルの1行目。この行があるファイルだけを消してよい。
pub fn header() -> String {
    format!("-- generated by {NAME}; do not edit")
}
