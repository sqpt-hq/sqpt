//! 構文木。すべての要素が位置情報を持つ。

use crate::{Dec, Span};

#[derive(Debug, Clone)]
pub struct Ident {
    /// ASCII は小文字に揃えてある
    pub name: String,
    /// 書かれたとおりの名前
    pub raw: String,
    pub span: Span,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Item {
    Source(Source),
    Model(Model),
    Function(Function),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    Int,
    Decimal,
    Text,
    Date,
    Bool,
    /// 割り算と avg の結果としてだけ現れる
    Float,
}

impl Type {
    pub fn is_numeric(self) -> bool {
        matches!(self, Type::Int | Type::Decimal | Type::Float)
    }
    pub fn name(self) -> &'static str {
        match self {
            Type::Int => "int",
            Type::Decimal => "decimal",
            Type::Text => "text",
            Type::Date => "date",
            Type::Bool => "bool",
            Type::Float => "float",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Source {
    pub name: Ident,
    /// 実テーブル（`raw.orders` など）
    pub table: Vec<Ident>,
    pub columns: Vec<ColumnDef>,
    /// `grain unknown` なら None
    pub grain: Option<Vec<Ident>>,
    pub grain_span: Span,
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: Ident,
    pub ty: Type,
    pub not_null: Option<Span>,
    pub check: Option<Expr>,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub name: Ident,
    /// ビューではなく、テーブルとして保存する
    pub materialized: bool,
    pub contract: Contract,
    pub query: Query,
}

/// 1つの値を返す計算
#[derive(Debug, Clone)]
pub struct Function {
    pub name: Ident,
    pub params: Vec<(Ident, Type)>,
    pub returns: Type,
    pub returns_span: Span,
    pub contract: Contract,
    pub body: Expr,
}

#[derive(Debug, Clone)]
pub struct Contract {
    /// 書き忘れなら None（証明できる候補を示すため、構文エラーにはしない）
    pub grain: Option<Grain>,
    pub claims: Vec<Claim>,
}

#[derive(Debug, Clone)]
pub struct Grain {
    pub columns: Vec<Ident>,
    pub tested: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Claim {
    /// `A implies B` の A
    pub when: Option<Expr>,
    pub expr: Expr,
    /// `tested ... because '理由'` の理由。`ensures` なら None
    pub tested: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub ctes: Vec<Cte>,
    pub body: Body,
}

/// 1つの SELECT か、`union` でつないだ2つ以上の SELECT
#[derive(Debug, Clone)]
pub struct Body {
    pub selects: Vec<Select>,
    /// `union all` なら真、重複を除く `union` なら偽
    pub all: bool,
}

#[derive(Debug, Clone)]
pub struct Cte {
    pub name: Ident,
    pub contract: Contract,
    pub body: Body,
}

#[derive(Debug, Clone)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<SelectItem>,
    pub from: TableRef,
    pub joins: Vec<Join>,
    pub where_: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct SelectItem {
    pub expr: Expr,
    pub alias: Option<Ident>,
}

#[derive(Debug, Clone)]
pub struct TableRef {
    pub name: Ident,
    pub alias: Ident,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinKind {
    Inner,
    Left,
    Cross,
}

#[derive(Debug, Clone)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    pub on: Option<Expr>,
}

/// ウィンドウの並び順の1つ。NULL は、向きによらず最後に並べる。`nulls first` なら最初
#[derive(Debug, Clone)]
pub struct OrderKey {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn is_comparison(self) -> bool {
        use BinOp::*;
        matches!(self, Eq | Ne | Lt | Le | Gt | Ge)
    }
    pub fn is_arith(self) -> bool {
        use BinOp::*;
        matches!(self, Add | Sub | Mul | Div)
    }
    /// 左右を入れ替えたときの比較
    pub fn flip(self) -> BinOp {
        use BinOp::*;
        match self {
            Lt => Gt,
            Le => Ge,
            Gt => Lt,
            Ge => Le,
            o => o,
        }
    }
    pub fn sql(self) -> &'static str {
        use BinOp::*;
        match self {
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Eq => "=",
            Ne => "<>",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            And => "and",
            Or => "or",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AggFunc {
    Sum,
    Count,
    Min,
    Max,
    Avg,
}

impl AggFunc {
    pub fn name(self) -> &'static str {
        match self {
            AggFunc::Sum => "sum",
            AggFunc::Count => "count",
            AggFunc::Min => "min",
            AggFunc::Max => "max",
            AggFunc::Avg => "avg",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Column {
        table: Option<Ident>,
        name: Ident,
    },
    /// 小数点の有無で int と decimal を区別する
    Number {
        value: Dec,
        decimal: bool,
    },
    Str(String),
    Date(String),
    Bool(bool),
    Null,
    /// `row_number() over (partition by ... order by ...)`
    RowNumber {
        partition: Vec<Expr>,
        order: Vec<OrderKey>,
    },
    /// 利用者が定義した関数の呼び出し
    Call {
        name: Ident,
        args: Vec<Expr>,
    },
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    In {
        expr: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    Between {
        expr: Box<Expr>,
        lo: Box<Expr>,
        hi: Box<Expr>,
        negated: bool,
    },
    Coalesce(Vec<Expr>),
    Case {
        whens: Vec<(Expr, Expr)>,
        else_: Option<Box<Expr>>,
    },
    /// `arg` が None なら count(*)
    Agg {
        func: AggFunc,
        distinct: bool,
        arg: Option<Box<Expr>>,
    },
}
