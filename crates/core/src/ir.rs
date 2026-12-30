//! 名前と型を解決した後の表現。位置情報は契約だけが持つ。

use ensuresql_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use ensuresql_syntax::{Dec, Span};

/// `Program::rels` の番号。名前ではなく番号で区別するので、別モデルの同名 CTE と混ざらない。
pub type RelId = usize;

/// 依存順に並んだ source / CTE / model。
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub rels: Vec<Rel>,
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
        query: Query,
    },
    Cte {
        query: Query,
    },
}

impl Rel {
    pub fn query(&self) -> Option<&Query> {
        match &self.kind {
            RelKind::Source { .. } => None,
            RelKind::Model { query, .. } | RelKind::Cte { query } => Some(query),
        }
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
    Cmp(usize, BinOp, Dec),
    /// sum(出力列) = sum(参照元.列)
    SumEq(usize, RelId, usize),
    /// 1行ごとの任意の条件（`tested` だけ）。列は `Col(0, 列番号)`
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
}

impl Expr {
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
            Expr::Agg(AggFunc::Count, ..) => Some(Type::Int),
            Expr::Agg(_, _, a) => a.as_ref().and_then(|a| a.ty(col)),
        }
    }
}

/// 2つの型を1つに揃える。None は NULL だけの式。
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
