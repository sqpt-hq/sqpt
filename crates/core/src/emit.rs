//! 普通の SQL を出力する。方言の違いは `Dialect` が受け持つ。

use crate::NAME;
use crate::dialect::{Dialect, DuckDb};
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Span};

/// 式を SQL にする
struct Printer<'a> {
    d: &'a dyn Dialect,
    /// 列の表示
    col: &'a dyn Fn(usize, usize) -> String,
    ty: &'a dyn Fn(usize, usize) -> Type,
}

impl Printer<'_> {
    fn number(&self, value: Dec, decimal: bool) -> String {
        if decimal || !value.is_int() {
            self.d.decimal(value)
        } else {
            value.to_string()
        }
    }

    /// 括弧が必要なら付ける
    fn sub(&self, x: &Expr) -> String {
        let bare = match x {
            Expr::Num { value, .. } => !value.is_negative(),
            Expr::Bin(BinOp::Div, ..) | Expr::Neg(_) | Expr::Not(_) | Expr::Bin(..) => false,
            Expr::IsNull(..) | Expr::In(..) | Expr::Between(..) => false,
            _ => true,
        };
        if bare { self.expr(x) } else { format!("({})", self.expr(x)) }
    }

    fn list(&self, l: &[Expr]) -> String {
        l.iter().map(|x| self.expr(x)).collect::<Vec<_>>().join(", ")
    }

    fn expr(&self, e: &Expr) -> String {
        let not = |n: bool| if n { "not " } else { "" };
        match e {
            Expr::Col(t, c) => (self.col)(*t, *c),
            Expr::Num { value, decimal } => self.number(*value, *decimal),
            Expr::Str(s) => self.d.string(s),
            Expr::Date(d) => format!("date '{d}'"),
            Expr::Bool(b) => b.to_string(),
            Expr::Null => "null".into(),
            Expr::Neg(x) => format!("-{}", self.sub(x)),
            Expr::Not(x) => format!("not {}", self.sub(x)),
            Expr::Bin(BinOp::Div, a, b) if self.d.float_type().is_some() => {
                let f = self.d.float_type().unwrap();
                format!("cast({} as {f}) / cast({} as {f})", self.expr(a), self.expr(b))
            }
            Expr::Bin(op, a, b) => {
                // and / or の同じ演算子の左側と、and / or の中の比較には括弧を付けない
                let logical = !op.is_arith() && !op.is_comparison();
                let side = |x: &Expr, left: bool| match x {
                    Expr::Bin(o, ..) if logical && (o.is_comparison() || (left && o == op)) => self.expr(x),
                    Expr::IsNull(..) if logical => self.expr(x),
                    Expr::Num { .. } if op.is_comparison() => self.expr(x),
                    _ => self.sub(x),
                };
                format!("{} {} {}", side(a, true), op.sql(), side(b, false))
            }
            Expr::IsNull(x, n) => format!("{} is {}null", self.sub(x), not(*n)),
            Expr::In(x, l, n) => format!("{} {}in ({})", self.sub(x), not(*n), self.list(l)),
            Expr::Between(x, a, b, n) => format!("{} {}between {} and {}", self.sub(x), not(*n), self.sub(a), self.sub(b)),
            // 引数1つの coalesce を受け付けない方言がある
            Expr::Coalesce(l) if l.len() == 1 => format!("({})", self.expr(&l[0])),
            Expr::Coalesce(l) => format!("coalesce({})", self.list(l)),
            Expr::Case(w, els) => {
                let mut s = "case".to_string();
                for (c, v) in w {
                    s += &format!(" when {} then {}", self.expr(c), self.expr(v));
                }
                if let Some(x) = els {
                    s += &format!(" else {}", self.expr(x));
                }
                s + " end"
            }
            Expr::RowNumber { partition, order } => {
                let mut s = "row_number() over (".to_string();
                if !partition.is_empty() {
                    s += &format!("partition by {} ", self.list(partition));
                }
                // NULL の並ぶ位置は方言によって違うので、いつも書く
                let key = |o: &Order| {
                    let (desc, nulls) = (if o.desc { " desc" } else { "" }, if o.nulls_first { "first" } else { "last" });
                    format!("{}{desc} nulls {nulls}", self.expr(&o.expr))
                };
                s + &format!("order by {})", order.iter().map(key).collect::<Vec<_>>().join(", "))
            }
            Expr::Agg(_, _, None) => "count(*)".into(),
            Expr::Agg(f, distinct, Some(a)) => {
                let is_bool = || a.ty(&self.ty) == Some(Type::Bool);
                let name = match (f, self.d.bool_min_max()) {
                    (AggFunc::Min, Some((min, _))) if is_bool() => min,
                    (AggFunc::Max, Some((_, max))) if is_bool() => max,
                    _ => f.name(),
                };
                // min / max の distinct は結果を変えないので、書かない
                let distinct = if *distinct && !matches!(f, AggFunc::Min | AggFunc::Max) {
                    "distinct "
                } else {
                    ""
                };
                let s = format!("{name}({distinct}{})", self.expr(a));
                match self.d.float_type() {
                    Some(t) if *f == AggFunc::Avg => format!("cast({s} as {t})"),
                    _ => s,
                }
            }
        }
    }
}

/// エラーや契約の表示に使う、方言によらない書き方
fn display(e: &Expr, col: &dyn Fn(usize, usize) -> String, ty: &dyn Fn(usize, usize) -> Type) -> String {
    Printer { d: &DuckDb, col, ty }.expr(e)
}

impl Program {
    /// クエリの中の列を `別名.列` で表示する
    pub fn show(&self, q: &Query, e: &Expr) -> String {
        let col = |t: usize, c: usize| {
            let name = &self.rels[q.tables[t].rel].cols[c].name;
            // 関数の引数には、表の名前がない
            if q.tables[t].alias.is_empty() {
                name.clone()
            } else {
                format!("{}.{name}", q.tables[t].alias)
            }
        };
        display(e, &col, &self.query_col_ty(q))
    }

    fn kind_text(&self, r: RelId, kind: &ClaimKind) -> String {
        let cols = &self.rels[r].cols;
        let show = |e: &Expr| display(e, &|_, c| cols[c].name.clone(), &|_, c| cols[c].ty);
        match kind {
            ClaimKind::Grain(g) => format!("grain {}", g.iter().map(|i| cols[*i].name.clone()).collect::<Vec<_>>().join(", ")),
            ClaimKind::SumEq(i, t, j) => {
                format!(
                    "sum({}) = sum({}.{})",
                    cols[*i].name, self.rels[*t].name, self.rels[*t].cols[*j].name
                )
            }
            ClaimKind::Implies(a, k) => format!("{} implies {}", show(a), self.kind_text(r, k)),
            k => show(&k.row_condition().expect("a contract on single rows")),
        }
    }

    /// 契約を元の言語の書き方で表示する
    pub fn claim_text(&self, r: RelId, c: &Claim) -> String {
        let body = self.kind_text(r, &c.kind);
        let grain = matches!(c.kind, ClaimKind::Grain(_));
        let s = match &c.tested {
            Some(why) if grain => format!("{body} tested because {}", DuckDb.string(why)),
            Some(why) => format!("tested {body} because {}", DuckDb.string(why)),
            None if grain => body,
            None => format!("ensures {body}"),
        };
        s.replace(['\n', '\r'], " ")
    }
}

/// 1つの方言と出力先に向けて SQL を作る
#[derive(Clone, Copy)]
pub struct Emitter<'a> {
    pub p: &'a Program,
    pub d: &'a dyn Dialect,
    /// ビューの出力先。None なら接続先の既定のスキーマ
    pub schema: Option<&'a str>,
}

impl Emitter<'_> {
    fn ident(&self, name: &str) -> String {
        self.d.ident(name)
    }

    fn query_expr(&self, q: &Query, e: &Expr) -> String {
        let col = |t: usize, c: usize| {
            format!(
                "{}.{}",
                self.ident(&q.tables[t].alias),
                self.ident(&self.p.rels[q.tables[t].rel].cols[c].name)
            )
        };
        Printer {
            d: self.d,
            col: &col,
            ty: &self.p.query_col_ty(q),
        }
        .expr(e)
    }

    /// 表の1行についての条件
    fn row_expr(&self, r: RelId, e: &Expr) -> String {
        let cols = &self.p.rels[r].cols;
        Printer {
            d: self.d,
            col: &|_, c| self.ident(&cols[c].name),
            ty: &|_, c| cols[c].ty,
        }
        .expr(e)
    }

    /// SQL の中での参照名（source は実テーブル、ほかは名前）
    pub fn physical(&self, r: RelId) -> String {
        match &self.p.rels[r].kind {
            RelKind::Source { table, .. } => table.iter().map(|p| self.ident(p)).collect::<Vec<_>>().join("."),
            RelKind::Part { .. } => unreachable!("nothing refers to a SELECT in a union"),
            RelKind::Cte { .. } => self.ident(&self.p.rels[r].name),
            RelKind::Model { .. } => {
                let schema: String = self.schema.iter().flat_map(|s| s.split('.')).map(|s| self.ident(s) + ".").collect();
                schema + &self.ident(&self.p.rels[r].name)
            }
        }
    }

    pub fn select_sql(&self, r: RelId) -> String {
        let rel = &self.p.rels[r];
        if let Some((parts, all)) = rel.union() {
            let word = if all { "union all" } else { self.d.union_distinct() };
            let parts: Vec<_> = parts.iter().map(|x| self.select_sql(*x)).collect();
            return parts.join(&format!("\n{word}\n"));
        }
        let q = rel.query().expect("a source has no SELECT");
        let items: Vec<_> = q
            .items
            .iter()
            .zip(&rel.cols)
            .map(|(e, c)| {
                let value = if *e == Expr::Null {
                    self.d.null(c.ty)
                } else {
                    self.query_expr(q, e)
                };
                format!("  {value} as {}", self.ident(&c.name))
            })
            .collect();
        let mut s = format!("select{}\n{}", if q.distinct { " distinct" } else { "" }, items.join(",\n"));
        for t in &q.tables {
            let kw = match t.join {
                None => "from",
                Some(JoinKind::Inner) => "join",
                Some(JoinKind::Left) => "left join",
                Some(JoinKind::Cross) => "cross join",
            };
            s += &format!("\n{kw} {} as {}", self.physical(t.rel), self.ident(&t.alias));
            if let Some(on) = &t.on {
                s += &format!(" on {}", self.query_expr(q, on));
            }
        }
        if let Some(w) = &q.where_ {
            s += &format!("\nwhere {}", self.query_expr(q, w));
        }
        if !q.group_by.is_empty() {
            let keys: Vec<_> = q.group_by.iter().map(|k| self.query_expr(q, k)).collect();
            s += &format!("\ngroup by {}", keys.join(", "));
        }
        if let Some(h) = &q.having {
            s += &format!("\nhaving {}", self.query_expr(q, h));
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
                    self.ident(&self.p.rels[*c].name),
                    self.select_sql(*c).replace('\n', "\n  ")
                )
            })
            .collect();
        format!("with {}\n", parts.join(",\n"))
    }

    /// モデルの SELECT 文
    pub fn model_sql(&self, r: RelId) -> String {
        let RelKind::Model { ctes, .. } = &self.p.rels[r].kind else {
            panic!("not a model")
        };
        format!("{}{}", self.with_sql(ctes), self.select_sql(r))
    }

    /// 上流のモデルのビューやテーブルを使わずに、モデルを計算する SQL
    pub fn calculation_sql(&self, r: RelId) -> String {
        let sql = Emitter { schema: None, ..*self };
        let models: Vec<_> = self
            .p
            .upstream(r)
            .into_iter()
            .filter(|x| matches!(self.p.rels[*x].kind, RelKind::Model { .. }))
            .map(|x| format!("{} as (\n{}\n)", sql.physical(x), sql.model_sql(x)))
            .collect();
        format!("with {}\nselect * from {}", models.join(",\n"), sql.physical(r))
    }

    /// ビューかテーブルを作る SQL。契約をコメントとして添える
    pub fn create_sql(&self, r: RelId) -> String {
        let rel = &self.p.rels[r];
        let mut s = String::new();
        for c in &rel.claims {
            s += &format!("-- {}\n", self.p.claim_text(r, c));
        }
        let (name, select) = (self.physical(r), self.model_sql(r));
        if rel.is_materialized() {
            return s + &self.d.create_table(&name, &select);
        }
        s + &format!("create or replace view {name} as\n{select};\n")
    }

    /// 契約に違反する行を返す SQL（0行なら合格）。`owner` は CTE を持つモデル
    pub fn claim_test_sql(&self, owner: RelId, r: RelId, kind: &ClaimKind) -> String {
        let with = match &self.p.rels[owner].kind {
            RelKind::Model { ctes, .. } if owner != r || matches!(kind, ClaimKind::SumEq(_, t, _) if ctes.contains(t)) => {
                self.with_sql(ctes)
            }
            _ => String::new(),
        };
        let cols = &self.p.rels[r].cols;
        let from = self.physical(r);
        // 条件が NULL になる行も違反にする
        let is_true = |e: &Expr| format!("coalesce({}, false)", self.row_expr(r, e));
        let body = match kind {
            ClaimKind::Grain(g) => {
                let g = g.iter().map(|i| self.ident(&cols[*i].name)).collect::<Vec<_>>().join(", ");
                format!("select {g}, count(*) as row_count from {from} group by {g} having count(*) > 1")
            }
            ClaimKind::SumEq(i, t, j) => format!(
                "select * from (\n  select\n    (select sum({}) from {from}) as actual,\n    (select sum({}) from {}) as expected\n) as t\nwhere actual is distinct from expected",
                self.ident(&cols[*i].name),
                self.ident(&self.p.rels[*t].cols[*j].name),
                self.physical(*t)
            ),
            _ => {
                let cond = match kind.row_condition().expect("a contract on single rows") {
                    // NULL にならない条件は、そのまま書く
                    e @ Expr::IsNull(..) => format!("not ({})", self.row_expr(r, &e)),
                    e => format!("not {}", is_true(&e)),
                };
                let when = kind.when().map_or(String::new(), |a| format!("{} and ", is_true(a)));
                format!("select * from {from} where {when}{cond}")
            }
        };
        format!("{with}{body}")
    }

    /// モデル（CTE を含む）の `tested` の契約を確かめる SQL
    pub fn claim_tests(&self, r: RelId) -> Vec<ClaimTest> {
        let rel = &self.p.rels[r];
        let RelKind::Model { ctes, .. } = &rel.kind else {
            return vec![];
        };
        let mut out = vec![];
        for &x in ctes.iter().chain([&r]) {
            let owner = if x == r {
                rel.name.clone()
            } else {
                format!("{}__{}", rel.name, self.p.rels[x].name)
            };
            for (n, c) in self.p.rels[x].claims.iter().enumerate().filter(|(_, c)| c.tested.is_some()) {
                out.push(ClaimTest {
                    owner: owner.clone(),
                    number: n + 1,
                    text: self.p.claim_text(x, c),
                    sql: self.claim_test_sql(r, x, &c.kind),
                    span: c.span,
                });
            }
        }
        out
    }

    /// source の宣言（証明の前提）を確かめる SQL。型の検査を先に並べる
    pub fn source_tests(&self, r: RelId) -> Vec<SourceTest> {
        let rel = &self.p.rels[r];
        let RelKind::Source {
            table,
            grain,
            not_null,
            checks,
            ..
        } = &rel.kind
        else {
            return vec![];
        };
        let from = self.physical(r);
        let mut out = vec![];
        for c in &rel.cols {
            let sql = self.d.type_test(table, &from, &self.ident(&c.name), c.ty);
            out.push(SourceTest {
                name: format!("{}_type", c.name),
                text: format!("{} {}", c.name, c.ty.name()),
                sql,
                is_type: true,
            });
        }
        if let Some(g) = grain {
            let k = ClaimKind::Grain(g.clone());
            let text = self.p.claim_text(
                r,
                &Claim {
                    kind: k.clone(),
                    tested: None,
                    span: rel.span,
                },
            );
            out.push(SourceTest {
                name: "grain".into(),
                text,
                sql: self.claim_test_sql(r, r, &k),
                is_type: false,
            });
        }
        for (i, c) in rel.cols.iter().enumerate() {
            if not_null[i] {
                out.push(SourceTest {
                    name: format!("{}_not_null", c.name),
                    text: format!("{} not null", c.name),
                    sql: self.claim_test_sql(r, r, &ClaimKind::NotNull(i)),
                    is_type: false,
                });
            }
        }
        for (i, e) in checks.iter().enumerate() {
            let text = display(e, &|_, c| rel.cols[c].name.clone(), &|_, c| rel.cols[c].ty).replace(['\n', '\r'], " ");
            out.push(SourceTest {
                name: format!("check_{}", i + 1),
                text: format!("check ({text})"),
                // check は CHECK 制約と同じく、偽のときだけ違反（NULL は合格）
                sql: format!("select * from {from} where not ({})", self.row_expr(r, e)),
                is_type: false,
            });
        }
        out
    }
}

/// source の宣言1つを確かめる SQL（0行なら合格）
pub struct SourceTest {
    pub name: String,
    /// 宣言の書き方
    pub text: String,
    pub sql: String,
    pub is_type: bool,
}

/// `tested` の契約1つを確かめる SQL（0行なら合格）
pub struct ClaimTest {
    /// モデルの名前。CTE の契約なら「モデル__CTE」
    pub owner: String,
    /// その表で何番目の契約か
    pub number: usize,
    pub text: String,
    pub sql: String,
    pub span: Span,
}

/// 生成したファイルの1行目。この行があるファイルだけを消してよい。
pub fn header() -> String {
    format!("-- generated by {NAME}; do not edit")
}
