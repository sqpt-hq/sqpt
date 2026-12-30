//! 名前と型を解決した後の表現。位置情報は契約だけが持つ。

use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Span};

/// `Program::rels` の番号。名前ではなく番号で区別するので、別モデルの同名 CTE と混ざらない。
pub type RelId = usize;

/// 依存順に並んだ source / CTE / model。
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub rels: Vec<Rel>,
    pub functions: Vec<Function>,
    /// 関数を呼び出している場所と、`functions` の番号
    pub calls: Vec<(Span, usize)>,
    /// 関数の契約を確かめるためのプログラム
    pub is_function: bool,
}

/// 利用者が定義した関数。使う側では計算式に展開済み
#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    pub span: Span,
    pub params: Vec<Col>,
    pub returns: Type,
    /// 契約を確かめるためのプログラム。引数の表と、`result` と引数を列に持つモデルからなる
    pub program: Program,
}

#[derive(Debug, Clone)]
pub struct Rel {
    pub name: String,
    pub span: Span,
    pub cols: Vec<Col>,
    pub kind: RelKind,
    pub claims: Vec<Claim>,
}

#[derive(Debug, Clone)]
pub struct Col {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub enum RelKind {
    Source {
        table: Vec<String>,
        /// None は `grain unknown`
        grain: Option<Vec<usize>>,
        not_null: Vec<bool>,
        /// 列ごとの check。列は `Col(0, 列番号)`
        checks: Vec<Expr>,
    },
    Model {
        ctes: Vec<RelId>,
        body: Body,
        /// ビューではなく、テーブルとして保存する
        materialized: bool,
    },
    Cte {
        body: Body,
    },
    /// `union` でつなぐ SELECT の1つ。契約も、利用者が付けた名前もない
    Part {
        query: Query,
    },
}

#[derive(Debug, Clone)]
pub enum Body {
    Select(Query),
    /// `parts` は `RelKind::Part`。`all` なら重複を除かない
    Union {
        parts: Vec<RelId>,
        all: bool,
    },
}

impl Rel {
    /// source と `union` なら None
    pub fn query(&self) -> Option<&Query> {
        match &self.kind {
            RelKind::Model {
                body: Body::Select(query), ..
            }
            | RelKind::Cte { body: Body::Select(query) }
            | RelKind::Part { query } => Some(query),
            _ => None,
        }
    }
    pub fn query_mut(&mut self) -> Option<&mut Query> {
        match &mut self.kind {
            RelKind::Model {
                body: Body::Select(query), ..
            }
            | RelKind::Cte { body: Body::Select(query) }
            | RelKind::Part { query } => Some(query),
            _ => None,
        }
    }
    /// `union` でつなぐ SELECT と、重複を除かない（`union all`）か
    pub fn union(&self) -> Option<(&[RelId], bool)> {
        match &self.kind {
            RelKind::Model {
                body: Body::Union { parts, all },
                ..
            }
            | RelKind::Cte {
                body: Body::Union { parts, all },
            } => Some((parts, *all)),
            _ => None,
        }
    }
    pub fn is_materialized(&self) -> bool {
        matches!(self.kind, RelKind::Model { materialized: true, .. })
    }
    pub fn is_source(&self) -> bool {
        matches!(self.kind, RelKind::Source { .. })
    }
    pub fn is_part(&self) -> bool {
        matches!(self.kind, RelKind::Part { .. })
    }
    /// grain の契約。書き忘れなら None
    pub fn grain_claim(&self) -> Option<&Claim> {
        self.claims.iter().find(|c| matches!(c.kind, ClaimKind::Grain(_)))
    }
}

#[derive(Debug, Clone)]
pub struct Query {
    pub distinct: bool,
    /// 出力の列。名前は `Rel::cols` と同じ順
    pub items: Vec<Expr>,
    pub tables: Vec<Table>,
    pub where_: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
}

impl Query {
    pub fn is_aggregate(&self) -> bool {
        !self.group_by.is_empty() || self.having.is_some() || self.items.iter().any(Expr::has_agg)
    }
}

#[derive(Debug, Clone)]
pub struct Table {
    pub rel: RelId,
    pub alias: String,
    pub span: Span,
    /// FROM の先頭は None
    pub join: Option<JoinKind>,
    pub on: Option<Expr>,
}

#[derive(Debug, Clone)]
pub struct Claim {
    pub kind: ClaimKind,
    pub tested: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClaimKind {
    Grain(Vec<usize>),
    NotNull(usize),
    /// 値があり、比較が成り立つ
    Cmp(usize, BinOp, Dec),
    /// `列 is null or 列 >= 0`: 未設定（NULL）か、比較が成り立つ
    NullOr(usize, BinOp, Dec),
    /// 値がこの中のどれか。`null` なら未設定（NULL）も許す
    OneOf {
        col: usize,
        values: Vec<Expr>,
        null: bool,
    },
    /// 左の条件が真の行では、右の契約が成り立つ。左が偽か NULL の行は対象外
    Implies(Expr, Box<ClaimKind>),
    /// sum(出力列) = sum(参照元.列)
    SumEq(usize, RelId, usize),
    /// 1行ごとの任意の条件が真（`tested` だけ）。列は `Col(0, 列番号)`
    Row(Expr),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    /// (Query::tables の番号, 列番号)
    Col(usize, usize),
    Num {
        value: Dec,
        decimal: bool,
    },
    Str(String),
    Date(String),
    Bool(bool),
    Null,
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>, bool),
    In(Box<Expr>, Vec<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    Coalesce(Vec<Expr>),
    Case(Vec<(Expr, Expr)>, Option<Box<Expr>>),
    Agg(AggFunc, bool, Option<Box<Expr>>),
    /// 出力の列の一番外側にだけ現れる
    RowNumber {
        partition: Vec<Expr>,
        order: Vec<Order>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Order {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

impl ClaimKind {
    /// 1行ごとの契約なら、すべての行で真になるべき条件（`implies` の右側だけ）。列は `Col(0, 列番号)`
    pub fn row_condition(&self) -> Option<Expr> {
        let col = |c: &usize| Box::new(Expr::Col(0, *c));
        let cmp = |c: &usize, op: &BinOp, v: &Dec| {
            let v = Expr::Num {
                value: *v,
                decimal: !v.is_int(),
            };
            Expr::Bin(*op, col(c), Box::new(v))
        };
        Some(match self {
            ClaimKind::Grain(_) | ClaimKind::SumEq(..) => return None,
            ClaimKind::NotNull(c) => Expr::IsNull(col(c), true),
            ClaimKind::Cmp(c, op, v) => cmp(c, op, v),
            ClaimKind::NullOr(c, op, v) => Expr::Bin(BinOp::Or, Box::new(Expr::IsNull(col(c), false)), Box::new(cmp(c, op, v))),
            ClaimKind::OneOf { col: c, values, null } => {
                let listed = match &values[..] {
                    [one] => Expr::Bin(BinOp::Eq, col(c), Box::new(one.clone())),
                    all => Expr::In(col(c), all.to_vec(), false),
                };
                if !null {
                    return Some(listed);
                }
                Expr::Bin(BinOp::Or, Box::new(Expr::IsNull(col(c), false)), Box::new(listed))
            }
            ClaimKind::Implies(_, k) => return k.row_condition(),
            ClaimKind::Row(e) => e.clone(),
        })
    }
    /// `implies` の左側
    pub fn when(&self) -> Option<&Expr> {
        if let ClaimKind::Implies(a, _) = self { Some(a) } else { None }
    }
}

impl Expr {
    /// 部分式を置き換える。`f` が None を返したら中を見る
    pub fn replace(&self, f: &impl Fn(&Expr) -> Option<Expr>) -> Expr {
        if let Some(x) = f(self) {
            return x;
        }
        let go = |e: &Expr| Box::new(e.replace(f));
        let list = |l: &[Expr]| l.iter().map(|e| e.replace(f)).collect();
        match self {
            Expr::Col(..) | Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_) | Expr::Null => self.clone(),
            Expr::Neg(e) => Expr::Neg(go(e)),
            Expr::Not(e) => Expr::Not(go(e)),
            Expr::Bin(op, a, b) => Expr::Bin(*op, go(a), go(b)),
            Expr::IsNull(e, n) => Expr::IsNull(go(e), *n),
            Expr::In(e, l, n) => Expr::In(go(e), list(l), *n),
            Expr::Between(a, b, c, n) => Expr::Between(go(a), go(b), go(c), *n),
            Expr::Coalesce(l) => Expr::Coalesce(list(l)),
            Expr::Case(w, e) => Expr::Case(w.iter().map(|(a, b)| (a.replace(f), b.replace(f))).collect(), e.as_deref().map(go)),
            Expr::Agg(g, d, a) => Expr::Agg(*g, *d, a.as_deref().map(go)),
            Expr::RowNumber { partition, order } => Expr::RowNumber {
                partition: list(partition),
                order: order
                    .iter()
                    .map(|o| Order {
                        expr: o.expr.replace(f),
                        ..o.clone()
                    })
                    .collect(),
            },
        }
    }
    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Col(..) | Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_) | Expr::Null => vec![],
            Expr::Neg(e) | Expr::Not(e) | Expr::IsNull(e, _) => vec![e],
            Expr::Bin(_, a, b) => vec![a, b],
            Expr::In(e, l, _) => std::iter::once(&**e).chain(l).collect(),
            Expr::Between(a, b, c, _) => vec![a, b, c],
            Expr::Coalesce(l) => l.iter().collect(),
            Expr::Case(w, e) => w.iter().flat_map(|(a, b)| [a, b]).chain(e.as_deref()).collect(),
            Expr::Agg(_, _, a) => a.as_deref().into_iter().collect(),
            Expr::RowNumber { partition, order } => partition.iter().chain(order.iter().map(|o| &o.expr)).collect(),
        }
    }
    pub fn has_agg(&self) -> bool {
        matches!(self, Expr::Agg(..)) || self.children().into_iter().any(Expr::has_agg)
    }
    pub fn columns(&self) -> Vec<(usize, usize)> {
        match self {
            Expr::Col(t, c) => vec![(*t, *c)],
            _ => self.children().into_iter().flat_map(Expr::columns).collect(),
        }
    }
    pub fn is_const(&self) -> bool {
        matches!(self, Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_))
    }
    /// `and` で分けた各条件
    pub fn conjuncts(&self) -> Vec<&Expr> {
        match self {
            Expr::Bin(BinOp::And, a, b) => [a.conjuncts(), b.conjuncts()].concat(),
            e => vec![e],
        }
    }
    /// 型検査済みの式の型。NULL だけの式は None
    pub fn ty(&self, col: &impl Fn(usize, usize) -> Type) -> Option<Type> {
        match self {
            Expr::Col(t, c) => Some(col(*t, *c)),
            Expr::Num { decimal, .. } => Some(if *decimal { Type::Decimal } else { Type::Int }),
            Expr::Str(_) => Some(Type::Text),
            Expr::Date(_) => Some(Type::Date),
            Expr::Null => None,
            Expr::Neg(e) => e.ty(col),
            Expr::Bin(BinOp::Div, ..) | Expr::Agg(AggFunc::Avg, ..) => Some(Type::Float),
            Expr::Bin(op, a, b) if op.is_arith() => unify(a.ty(col), b.ty(col)).ok().flatten(),
            Expr::Bool(_) | Expr::Not(_) | Expr::Bin(..) | Expr::IsNull(..) | Expr::In(..) | Expr::Between(..) => Some(Type::Bool),
            Expr::Coalesce(l) => l.iter().fold(None, |t, e| unify(t, e.ty(col)).ok().flatten()),
            Expr::Case(w, e) => w
                .iter()
                .map(|(_, e)| e)
                .chain(e.as_deref())
                .fold(None, |t, e| unify(t, e.ty(col)).ok().flatten()),
            Expr::Agg(AggFunc::Count, ..) | Expr::RowNumber { .. } => Some(Type::Int),
            Expr::Agg(_, _, a) => a.as_ref().and_then(|a| a.ty(col)),
        }
    }
}

/// 2つの型を1つに揃える。None は NULL だけの式。
#[allow(clippy::result_unit_err)] // 失敗の理由は「型が違う」だけ。説明は呼び出す側が作る
pub fn unify(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>, ()> {
    match (a, b) {
        (None, t) | (t, None) => Ok(t),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => Ok(Some(if a == Type::Float || b == Type::Float {
            Type::Float
        } else {
            Type::Decimal
        })),
        _ => Err(()),
    }
}

impl Program {
    /// クエリの中の列の型
    pub fn query_col_ty<'a>(&'a self, q: &'a Query) -> impl Fn(usize, usize) -> Type + 'a {
        move |t, c| self.rels[q.tables[t].rel].cols[c].ty
    }
    /// 契約の検査に必要な、直接の参照先
    pub fn deps(&self, r: RelId) -> Vec<RelId> {
        let mut v: Vec<RelId> = self.rels[r].query().iter().flat_map(|q| q.tables.iter().map(|t| t.rel)).collect();
        v.extend(self.rels[r].union().iter().flat_map(|(parts, _)| parts.iter()));
        v.extend(self.rels[r].claims.iter().filter_map(|c| match c.kind {
            ClaimKind::SumEq(_, t, _) => Some(t),
            _ => None,
        }));
        v.sort();
        v.dedup();
        v
    }
    /// 自分を含む、上流すべて（番号順＝依存順）
    pub fn upstream(&self, r: RelId) -> Vec<RelId> {
        let mut seen = vec![false; self.rels.len()];
        let mut stack = vec![r];
        while let Some(x) = stack.pop() {
            if !std::mem::replace(&mut seen[x], true) {
                stack.extend(self.deps(x));
            }
        }
        (0..self.rels.len()).filter(|i| seen[*i]).collect()
    }
}
