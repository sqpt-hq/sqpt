//! The syntax tree. Every element has its position.

use crate::time::{Part, Unit};
use crate::{Dec, Span};

#[derive(Debug, Clone)]
pub struct Ident {
    /// ASCII letters are in lower case. Where a table or function is used, it can be a path such as `../raw/orders`
    pub name: String,
    /// The name as written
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
    /// What a clock shows, without a time zone
    Timestamp,
    /// A point in time
    TimestampTz,
    Bool,
    /// Appears only as the result of a division or avg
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
            Type::Timestamp => "timestamp",
            Type::TimestampTz => "timestamptz",
            Type::Bool => "bool",
            Type::Float => "float",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Source {
    pub name: Ident,
    /// The table in the database, such as `raw.orders`. Empty if there is a file
    pub table: Vec<Ident>,
    /// The path of a CSV file, as in `from 'foods.csv'`
    pub file: Option<(String, Span)>,
    pub columns: Vec<ColumnDef>,
    /// None for `grain unknown`
    pub grain: Option<Vec<Ident>>,
    pub grain_span: Span,
    pub descriptions: Descriptions,
}

/// `description 'text'` for the table itself, and `description column 'text'`
#[derive(Debug, Clone, Default)]
pub struct Descriptions {
    pub table: Option<String>,
    pub columns: Vec<(Ident, String)>,
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: Ident,
    pub ty: Type,
    /// For `decimal(12, 2)`, the number of digits and how many of them are decimal places
    pub digits: Option<(u32, u32)>,
    pub not_null: Option<Span>,
    pub check: Option<Expr>,
    pub references: Option<Reference>,
    pub description: Option<String>,
}

/// `references table` or `references table (column)`
#[derive(Debug, Clone)]
pub struct Reference {
    pub table: Ident,
    /// If it is left out, the only grain column of the table
    pub column: Option<Ident>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub name: Ident,
    /// `materialization table` is true and `materialization view` is false. None if the model does not say it
    pub table: Option<bool>,
    pub contract: Contract,
    pub query: Query,
}

/// The calculation, which returns one value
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
    /// None if it was forgotten. This is not a syntax error, so that grains that can be proven are suggested
    pub grain: Option<Grain>,
    pub claims: Vec<Claim>,
    pub descriptions: Descriptions,
}

#[derive(Debug, Clone)]
pub struct Grain {
    pub columns: Vec<Ident>,
    pub tested: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Claim {
    /// The A in `A implies B`
    pub when: Option<Expr>,
    pub expr: Expr,
    /// The right side of `column references table` or `column covers table`
    pub references: Option<Reference>,
    /// Whether it is `covers`: the column has all values of the other one, not the other way around
    pub covers: bool,
    /// The table in `all table where condition`. The condition is `expr`, or `true` if there is none
    pub all: Option<Ident>,
    /// The reason in `tested ... because 'reason'`. None for `ensures`
    pub tested: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub ctes: Vec<Cte>,
    pub body: Body,
}

/// How SELECTs are combined. Rows are the same if each value is, and NULL counts as the same as NULL
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOp {
    UnionAll,
    /// Removes duplicates, like the ones below
    Union,
    /// Rows of the first SELECT that are in none of the others
    Except,
    /// Rows that are in every SELECT
    Intersect,
}

impl SetOp {
    pub fn name(self) -> &'static str {
        match self {
            SetOp::UnionAll | SetOp::Union => "union",
            SetOp::Except => "except",
            SetOp::Intersect => "intersect",
        }
    }
}

/// One SELECT, or two or more SELECTs combined
#[derive(Debug, Clone)]
pub struct Body {
    pub selects: Vec<Select>,
    /// `UnionAll` for one SELECT
    pub op: SetOp,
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
    pub qualify: Option<Expr>,
    pub span: Span,
}

/// `select item from table where ...` in an `exists` or `in`
#[derive(Debug, Clone)]
pub struct Subquery {
    /// None for `*`
    pub item: Option<Expr>,
    pub table: TableRef,
    pub where_: Option<Expr>,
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
    /// Only the first join of a query
    Full,
    Cross,
    /// Not written as a join. Keeps the rows that have a match, once each (`exists`, `in`)
    Exists,
    /// Keeps the rows without a match (`not exists`, `not in`)
    NotExists,
}

#[derive(Debug, Clone)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    pub on: Option<Expr>,
    /// The columns in `using (...)`, instead of `on`
    pub using: Vec<Ident>,
}

/// One key of a window order. NULL comes last in either direction, or first with `nulls first`
#[derive(Debug, Clone)]
pub struct OrderKey {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

/// `string_agg(arg, 'separator' order by order) filter (where filter)`
#[derive(Debug, Clone)]
pub struct StringAgg {
    pub distinct: bool,
    pub arg: Expr,
    pub separator: String,
    pub order: Vec<OrderKey>,
    pub filter: Option<Expr>,
}

/// The rows that an aggregate with `over` uses: from `from` to `to`, as positions relative to the current row. None has no limit.
/// So the last 7 rows are from -6 to 0
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Frame {
    pub from: Option<i64>,
    pub to: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum WindowFunc {
    RowNumber,
    /// `dense` has no gaps after rows with the same rank
    Rank {
        dense: bool,
    },
    Agg {
        func: AggFunc,
        arg: Option<Expr>,
        filter: Option<Expr>,
    },
    /// The value in the row that is `by` rows later: negative for `lag`, positive for `lead`
    Shift {
        expr: Expr,
        by: i64,
        default: Option<Expr>,
    },
}

#[derive(Debug, Clone)]
pub struct Window {
    pub func: WindowFunc,
    pub partition: Vec<Expr>,
    pub order: Vec<OrderKey>,
    /// None is the whole group without an order, and otherwise all rows up to the current one and those with the same order
    pub frame: Option<Frame>,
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
    /// The comparison after swapping both sides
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
    /// Whether there is a decimal point tells int from decimal
    Number {
        value: Dec,
        decimal: bool,
    },
    Str(String),
    Date(String),
    /// Microseconds. See `time`
    Timestamp(i64),
    TimestampTz(i64),
    Bool(bool),
    Null,
    /// A function with `over (partition by ... order by ...)`
    Window(Box<Window>),
    /// A call of a user-defined function, or of a built-in one that has no form of its own.
    /// The operators `||` and `%` are calls with that name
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
    Exists(Box<Subquery>),
    InQuery {
        expr: Box<Expr>,
        query: Box<Subquery>,
        negated: bool,
    },
    Between {
        expr: Box<Expr>,
        lo: Box<Expr>,
        hi: Box<Expr>,
        negated: bool,
    },
    Coalesce(Vec<Expr>),
    /// `cast(expr as ty)`, or `try_cast` if `safe` is true
    Cast {
        expr: Box<Expr>,
        ty: Type,
        safe: bool,
    },
    /// `date_trunc('unit', expr)`
    Trunc {
        unit: Unit,
        expr: Box<Expr>,
    },
    /// `extract(part from expr)`
    Extract {
        part: Part,
        expr: Box<Expr>,
    },
    /// `interval '3 months'`, as a number of months
    Months(i64),
    /// `today('zone')`
    Today(String),
    /// `start_of_day(expr, 'zone')`
    StartOfDay {
        expr: Box<Expr>,
        zone: String,
    },
    /// `expr at time zone 'zone'`
    AtZone {
        expr: Box<Expr>,
        zone: String,
    },
    Case {
        whens: Vec<(Expr, Expr)>,
        else_: Option<Box<Expr>>,
    },
    /// `arg` is None for count(*). `filter` is the condition in `filter (where ...)`
    Agg {
        func: AggFunc,
        distinct: bool,
        arg: Option<Box<Expr>>,
        filter: Option<Box<Expr>>,
    },
    StringAgg(Box<StringAgg>),
    /// `expr like 'pattern' escape '!'`, or `ilike` if `any_case` is true
    Like {
        expr: Box<Expr>,
        pattern: String,
        pattern_span: Span,
        escape: Option<char>,
        any_case: bool,
        negated: bool,
    },
    /// `a is distinct from b`, which treats NULL as a value
    Distinct {
        a: Box<Expr>,
        b: Box<Expr>,
        negated: bool,
    },
}

impl Expr {
    /// The direct subexpressions
    pub fn children(&self) -> Vec<&Expr> {
        match &self.kind {
            ExprKind::Column { .. }
            | ExprKind::Number { .. }
            | ExprKind::Str(_)
            | ExprKind::Date(_)
            | ExprKind::Today(_)
            | ExprKind::Months(_)
            | ExprKind::Timestamp(_)
            | ExprKind::TimestampTz(_)
            | ExprKind::Bool(_)
            | ExprKind::Null => {
                vec![]
            }
            ExprKind::Neg(a)
            | ExprKind::Not(a)
            | ExprKind::IsNull { expr: a, .. }
            | ExprKind::Cast { expr: a, .. }
            | ExprKind::Trunc { expr: a, .. }
            | ExprKind::Extract { expr: a, .. }
            | ExprKind::Like { expr: a, .. }
            | ExprKind::StartOfDay { expr: a, .. }
            | ExprKind::AtZone { expr: a, .. } => vec![a],
            ExprKind::Binary(_, a, b) => vec![a, b],
            ExprKind::In { expr, list, .. } => std::iter::once(&**expr).chain(list).collect(),
            ExprKind::Between { expr, lo, hi, .. } => vec![expr, lo, hi],
            ExprKind::Exists(q) => q.item.iter().chain(&q.where_).collect(),
            ExprKind::InQuery { expr, query, .. } => std::iter::once(&**expr).chain(&query.item).chain(&query.where_).collect(),
            ExprKind::Coalesce(l) | ExprKind::Call { args: l, .. } => l.iter().collect(),
            ExprKind::Case { whens, else_ } => whens.iter().flat_map(|(a, b)| [a, b]).chain(else_.as_deref()).collect(),
            ExprKind::Agg { arg, filter, .. } => arg.as_deref().into_iter().chain(filter.as_deref()).collect(),
            ExprKind::StringAgg(s) => {
                let keys = s.order.iter().map(|o| &o.expr);
                std::iter::once(&s.arg).chain(keys).chain(&s.filter).collect()
            }
            ExprKind::Distinct { a, b, .. } => vec![a, b],
            ExprKind::Window(w) => {
                let (a, b) = match &w.func {
                    WindowFunc::RowNumber | WindowFunc::Rank { .. } => (None, None),
                    WindowFunc::Agg { arg, filter, .. } => (arg.as_ref(), filter.as_ref()),
                    WindowFunc::Shift { expr, default, .. } => (Some(expr), default.as_ref()),
                };
                let keys = w.partition.iter().chain(w.order.iter().map(|o| &o.expr));
                a.into_iter().chain(b).chain(keys).collect()
            }
        }
    }
}
