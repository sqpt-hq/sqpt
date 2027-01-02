//! The program after names and types are resolved. Only contracts keep their positions.

use crate::digits::Digits;
use crate::eval::Value;
use sqpt_syntax::ast::{AggFunc, BinOp, Frame, JoinKind, SetOp, Type};
use sqpt_syntax::time::{Part, Unit};
use sqpt_syntax::{Dec, Diagnostic, Span};
use std::sync::Arc;

/// An index into `Program::rels`. Using indexes instead of names keeps CTEs with the same name in different models apart.
pub type RelId = usize;

/// Sources, CTEs and models in dependency order.
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub rels: Vec<Rel>,
    pub functions: Vec<Function>,
    /// For each column of each table, limits for the type if it is a decimal
    pub digits: Vec<Vec<Digits>>,
    /// Where functions are called, with the index into `functions`
    pub calls: Vec<(Span, usize)>,
    /// Whether this program exists to check the contracts of a function
    pub is_function: bool,
    /// In a project, the path of each file. The SQL has it as a comment, so that a query in the history of the database can be traced back
    pub files: Vec<String>,
    /// Found while reading the files of sources
    pub warnings: Vec<Diagnostic>,
}

/// A user-defined function. Its calls are already replaced with its calculation
#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    pub span: Span,
    pub params: Vec<Col>,
    pub returns: Type,
    /// The program to check the contracts: a table of the parameters, and a model with `result` and the parameters as columns
    pub program: Program,
}

#[derive(Debug, Clone)]
pub struct Rel {
    /// In a project, the path of a source or model, such as `/facts/orders`
    pub name: String,
    pub span: Span,
    pub cols: Vec<Col>,
    pub kind: RelKind,
    pub claims: Vec<Claim>,
    pub docs: Docs,
}

/// The descriptions as written. They mean nothing to the proofs
#[derive(Debug, Clone, Default)]
pub struct Docs {
    pub table: Option<String>,
    /// For each column, or empty if no column has one
    pub cols: Vec<Option<String>>,
}

impl Docs {
    pub fn column(&self, c: usize) -> Option<&str> {
        self.cols.get(c)?.as_deref()
    }
}

#[derive(Debug, Clone)]
pub struct Col {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub enum RelKind {
    Source {
        /// Empty if there is a file
        table: Vec<String>,
        csv: Option<CsvFile>,
        /// None is `grain unknown`
        grain: Option<Vec<usize>>,
        not_null: Vec<bool>,
        /// The checks of the columns. A column is `Col(0, column index)`
        checks: Vec<Expr>,
        /// For each column, the source column that has all of its values except NULL
        references: Vec<Option<(RelId, usize)>>,
        /// For each column, the declared number of digits, and how many of them are decimal places
        digits: Vec<Option<(u32, u32)>>,
    },
    Model {
        ctes: Vec<RelId>,
        body: Body,
        /// Save as a table instead of a view
        materialized: bool,
        /// Whether the model itself says so, not the settings of the project
        explicit: bool,
    },
    Cte {
        body: Body,
    },
    /// One of the SELECTs that a `Body` combines. It has no contract and no name given by the user
    Part {
        query: Query,
    },
}

/// A file that `run` turns into a table. The proofs use only the declarations, so that a new row cannot break the proof of a model
#[derive(Debug, Clone)]
pub struct CsvFile {
    /// As written
    pub path: String,
    pub span: Span,
    /// They match the declarations, except for `undecided`
    pub rows: Arc<Vec<Vec<Value>>>,
    /// The checks that only the database can decide
    pub undecided: Vec<usize>,
}

#[derive(Debug, Clone)]
pub enum Body {
    Select(Box<Query>),
    /// `parts` are `RelKind::Part`
    Set {
        parts: Vec<RelId>,
        op: SetOp,
    },
    /// A SELECT with a FULL JOIN. It gives the same rows as the two `parts` together: the first has a LEFT JOIN instead, and the second
    /// has the rows of the second table without a match. Everything except the SQL is about the parts
    Full {
        written: Box<Query>,
        parts: [RelId; 2],
    },
}

/// The name of a model in the database, such as `facts__orders`. It always contains the directories, so that adding a file never changes it
pub fn sql_name(name: &str) -> String {
    name.trim_start_matches('/').replace('/', "__")
}

impl Rel {
    /// The type of a column as it is declared, such as `decimal(12, 2)`
    pub fn type_text(&self, c: usize) -> String {
        let name = self.cols[c].ty.name();
        match &self.kind {
            RelKind::Source { digits, .. } => digits[c].map_or(name.into(), |(all, places)| format!("{name}({all}, {places})")),
            _ => name.into(),
        }
    }
    pub fn sql_name(&self) -> String {
        sql_name(&self.name)
    }
    /// The name without the directories
    pub fn short_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }
    /// None for a source, or if there are `parts`
    pub fn query(&self) -> Option<&Query> {
        match &self.kind {
            RelKind::Model {
                body: Body::Select(query), ..
            }
            | RelKind::Cte { body: Body::Select(query) } => Some(query),
            RelKind::Part { query } => Some(query),
            _ => None,
        }
    }
    /// The same as `written`
    pub fn written_mut(&mut self) -> Option<&mut Query> {
        match &mut self.kind {
            RelKind::Model { body, .. } | RelKind::Cte { body } => match body {
                Body::Select(query) | Body::Full { written: query, .. } => Some(query),
                Body::Set { .. } => None,
            },
            RelKind::Part { query } => Some(query),
            RelKind::Source { .. } => None,
        }
    }
    fn body(&self) -> Option<&Body> {
        match &self.kind {
            RelKind::Model { body, .. } | RelKind::Cte { body } => Some(body),
            _ => None,
        }
    }
    /// The SELECTs that are combined, and how. For a FULL JOIN, the two parts that it stands for
    pub fn parts(&self) -> Option<(&[RelId], SetOp)> {
        match self.body()? {
            Body::Set { parts, op } => Some((parts, *op)),
            Body::Full { parts, .. } => Some((parts, SetOp::UnionAll)),
            Body::Select(_) => None,
        }
    }
    /// The SELECT with a FULL JOIN, as it is written
    pub fn full_join(&self) -> Option<&Query> {
        match self.body()? {
            Body::Full { written, .. } => Some(written),
            _ => None,
        }
    }
    /// The one SELECT that is written, also with a FULL JOIN
    pub fn written(&self) -> Option<&Query> {
        self.query().or(self.full_join())
    }
    pub fn is_materialized(&self) -> bool {
        matches!(self.kind, RelKind::Model { materialized: true, .. })
    }
    /// The file of a source
    pub fn csv(&self) -> Option<&CsvFile> {
        match &self.kind {
            RelKind::Source { csv, .. } => csv.as_ref(),
            _ => None,
        }
    }
    /// Whether sqpt creates it as a table, not as a view
    pub fn is_created_as_table(&self) -> bool {
        self.is_materialized() || self.csv().is_some()
    }
    /// Whether sqpt creates it in the database
    pub fn is_created(&self) -> bool {
        self.is_model() || self.csv().is_some()
    }
    pub fn is_model(&self) -> bool {
        matches!(self.kind, RelKind::Model { .. })
    }
    pub fn is_source(&self) -> bool {
        matches!(self.kind, RelKind::Source { .. })
    }
    pub fn is_part(&self) -> bool {
        matches!(self.kind, RelKind::Part { .. })
    }
    /// The contract on the grain. None if it was forgotten
    pub fn grain_claim(&self) -> Option<&Claim> {
        self.claims.iter().find(|c| matches!(c.kind, ClaimKind::Grain(_)))
    }
}

#[derive(Debug, Clone)]
pub struct Query {
    pub distinct: bool,
    /// The output columns, in the same order as the names in `Rel::cols`
    pub items: Vec<Expr>,
    pub tables: Vec<Table>,
    pub where_: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    /// Keeps only rows where this is true: a `row_number()` compared with a number. Not in a query with aggregates
    pub qualify: Option<Expr>,
}

impl Query {
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.items.iter().chain(self.conditions())
    }
    /// All expressions that decide which rows there are
    pub fn conditions(&self) -> impl Iterator<Item = &Expr> {
        let on = self.tables.iter().filter_map(|t| t.on.as_ref());
        on.chain(&self.where_)
            .chain(&self.group_by)
            .chain(&self.having)
            .chain(&self.qualify)
    }
    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        let tables = self.tables.iter_mut().flat_map(|t| {
            let not_in = t
                .not_in
                .iter_mut()
                .flat_map(|n| [&mut n.value, &mut n.of].into_iter().chain(&mut n.filter));
            t.on.iter_mut().chain(not_in)
        });
        tables
            .chain(&mut self.items)
            .chain(&mut self.where_)
            .chain(&mut self.group_by)
            .chain(&mut self.having)
            .chain(&mut self.qualify)
    }
    /// The `row_number()` or rank in `qualify`, and whether the condition keeps at most one row of each group
    pub fn kept_number(&self) -> Option<(&Expr, bool)> {
        let Some(Expr::Bin(op, number, n)) = &self.qualify else {
            return None;
        };
        let Expr::Num { value, .. } = **n else { return None };
        let unique = matches!(&**number, Expr::Window(w) if w.func == WindowFunc::RowNumber);
        let one = unique
            && match op {
                BinOp::Eq => true,
                BinOp::Le => value <= Dec::ONE,
                BinOp::Lt => value <= Dec::int(2),
                _ => false,
            };
        Some((number, one))
    }
    /// The rows of the first table in FROM that this query is calculated from, before grouping. `cols` is its number of columns
    pub fn used_rows(&self, cols: usize) -> Query {
        Query {
            distinct: false,
            items: (0..cols).map(|c| Expr::Col(0, c)).collect(),
            group_by: vec![],
            having: None,
            qualify: None,
            ..self.clone()
        }
    }
    /// Only in the `written` query of a `Body::Full`
    pub fn has_full_join(&self) -> bool {
        self.tables.iter().any(|t| t.join == Some(JoinKind::Full))
    }
    pub fn is_aggregate(&self) -> bool {
        !self.group_by.is_empty() || self.having.is_some() || self.items.iter().any(Expr::has_agg)
    }
}

#[derive(Debug, Clone)]
pub struct Table {
    pub rel: RelId,
    pub alias: String,
    pub span: Span,
    /// None for the first table in FROM. The tables of `exists` and `in` come last, and only their own `on` uses their columns
    pub join: Option<JoinKind>,
    pub on: Option<Expr>,
    /// If this is written as `not in`
    pub not_in: Option<Box<NotIn>>,
}

impl Table {
    /// Whether it only decides which rows to keep, for `exists` and `in`
    pub fn is_test(&self) -> bool {
        matches!(self.join, Some(JoinKind::Exists | JoinKind::NotExists))
    }
}

/// `value not in (select of from ... where filter)`. With a NULL on either side this is never true, unlike for `not exists`
#[derive(Debug, Clone)]
pub struct NotIn {
    pub value: Expr,
    pub of: Expr,
    pub filter: Option<Expr>,
    pub span: Span,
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
    /// `column is null`: never set
    IsNull(usize),
    /// There is a value, and the comparison holds
    Cmp(usize, BinOp, Dec),
    /// `column is null or column >= 0`: not set (NULL), or the comparison holds
    NullOr(usize, BinOp, Dec),
    /// The value is one of these. With `null`, it may also be not set (NULL)
    OneOf {
        col: usize,
        values: Vec<Expr>,
        null: bool,
    },
    /// For rows where the left condition is true, the right contract holds. Rows where the left is false or NULL are not checked
    Implies(Expr, Box<ClaimKind>),
    /// sum(output column) = sum(source table.column)
    SumEq(usize, RelId, usize),
    /// Every value of the column except NULL is in the column of the other table
    References(usize, RelId, usize),
    /// Every value of the column of the other table except NULL is in the column
    Covers(usize, RelId, usize),
    /// The rows of the first table in FROM that the result is calculated from are all its rows where the condition is true, each once, and no
    /// others. In the condition, a column is `Col(0, column index)` of that table
    All(RelId, Option<Expr>),
    /// Any other condition on single rows. A column is `Col(0, column index)`
    Row(Expr),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    /// (index into Query::tables, column index)
    Col(usize, usize),
    Num {
        value: Dec,
        decimal: bool,
    },
    Str(String),
    Date(String),
    /// Microseconds. See `sqpt_syntax::time`
    Timestamp(i64),
    /// In UTC
    TimestampTz(i64),
    Bool(bool),
    Null,
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>, bool),
    In(Box<Expr>, Vec<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    Coalesce(Vec<Expr>),
    /// A conversion from `from` to `to`. A text that cannot be converted gives NULL
    Cast {
        x: Box<Expr>,
        from: Type,
        to: Type,
        strict: Strict,
    },
    /// The time that a clock in the time zone shows
    AtZone(Box<Expr>, String),
    /// The point in time at which a clock in UTC shows this time
    FromUtc(Box<Expr>),
    /// The date today in the time zone. The same in the whole statement
    Today(String),
    /// A date, plus or minus a number of days
    AddDays(Box<Expr>, i64),
    /// The start of a month, plus or minus a number of months
    AddMonths(Box<Expr>, i64),
    /// The point in time at which a date starts in the time zone
    StartOfDay(Box<Expr>, String),
    /// The start of the month and so on. Has the type of its operand
    Trunc(Unit, Box<Expr>),
    Case(Vec<(Expr, Expr)>, Option<Box<Expr>>),
    /// A function of values of the same row
    Func(Func, Vec<Expr>),
    Agg(AggFunc, bool, Option<Box<Expr>>),
    StringAgg(Box<StringAgg>),
    /// Appears only in output columns and in QUALIFY
    Window(Box<Window>),
}

/// The texts of a group except NULL, in this order. With `distinct`, the order only has the text itself
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StringAgg {
    pub x: Expr,
    pub separator: String,
    pub distinct: bool,
    pub order: Vec<Order>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WindowFunc {
    RowNumber,
    Rank {
        dense: bool,
    },
    Agg(AggFunc, Option<Expr>),
    /// The value `by` rows later, or earlier if negative. `default` is for when there is no such row
    Shift {
        x: Expr,
        by: i64,
        default: Option<Expr>,
    },
}

/// A value calculated from several rows, without grouping them. Its arguments are about other rows too,
/// so what is known only about the current row must not be used for them
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Window {
    pub func: WindowFunc,
    pub partition: Vec<Expr>,
    pub order: Vec<Order>,
    pub frame: Option<Frame>,
}

impl Window {
    /// The keys of PARTITION BY and ORDER BY
    pub fn keys(&self) -> impl Iterator<Item = &Expr> {
        self.partition.iter().chain(self.order.iter().map(|o| &o.expr))
    }
    /// Whether the result depends on which of several rows with the same order comes first
    pub fn needs_order(&self) -> bool {
        match self.func {
            WindowFunc::RowNumber | WindowFunc::Shift { .. } => true,
            WindowFunc::Agg(..) => self.frame.is_some(),
            WindowFunc::Rank { .. } => false,
        }
    }
    /// Whether an aggregate always uses the current row
    pub fn has_current(&self) -> bool {
        let Some(Frame { from, to }) = self.frame else { return true };
        from.is_none_or(|n| n <= 0) && to.is_none_or(|n| n >= 0)
    }
}

/// The result is NULL if any argument is, except for `greatest` and `least`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Func {
    Lower,
    Upper,
    /// Removes spaces at both ends, but not other white space
    Trim,
    Concat,
    /// The start, from 1, and the number of characters
    Substring(i64, Option<i64>),
    /// Rounds a decimal half away from zero to a number of decimal places
    Round(i64),
    Abs,
    /// They leave out NULL
    Greatest,
    Least,
    /// The remainder of an int after dividing by this number, with the sign of the int
    Remainder(i64),
    Extract(Part),
    /// The number of days from the second date to the first
    Days,
    /// Whether the first text has the form of the second, which is a constant. With the character that makes `%` and `_` ordinary
    Like(Option<char>),
}

/// For a `cast` that could fail, its position. sqpt must prove that it never fails.
///
/// The value and the SQL are the same as for `try_cast`, so this makes no difference when comparing expressions.
/// That way, `check (try_cast(id as int) is not null)` says something about `cast(id as int)`
#[derive(Clone, Copy)]
pub struct Strict(pub Option<Span>);

impl PartialEq for Strict {
    fn eq(&self, _: &Strict) -> bool {
        true
    }
}
impl Eq for Strict {}
impl std::hash::Hash for Strict {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}
impl std::fmt::Debug for Strict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Order {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

impl ClaimKind {
    /// For a contract on single rows, the condition that must be true for every row (only the right side of `implies`). A column is `Col(0, column index)`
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
            ClaimKind::Grain(_) | ClaimKind::SumEq(..) | ClaimKind::References(..) | ClaimKind::Covers(..) | ClaimKind::All(..) => {
                return None;
            }
            ClaimKind::NotNull(c) => Expr::IsNull(col(c), true),
            ClaimKind::IsNull(c) => Expr::IsNull(col(c), false),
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
    /// The other table that the contract compares with
    pub fn other(&self) -> Option<RelId> {
        match self {
            ClaimKind::SumEq(_, t, _) | ClaimKind::References(_, t, _) | ClaimKind::Covers(_, t, _) | ClaimKind::All(t, _) => Some(*t),
            _ => None,
        }
    }
    /// All conditions in the contract. The columns belong to the table with the contract, or for `All` to the other table
    pub fn conditions(&self) -> Vec<Expr> {
        if let ClaimKind::All(_, c) = self {
            return c.iter().cloned().collect();
        }
        self.row_condition().into_iter().chain(self.when().cloned()).collect()
    }
    /// The left side of `implies`
    pub fn when(&self) -> Option<&Expr> {
        if let ClaimKind::Implies(a, _) = self { Some(a) } else { None }
    }
}

impl Expr {
    /// Replaces subexpressions. If `f` returns None, looks inside the expression
    pub fn replace(&self, f: &impl Fn(&Expr) -> Option<Expr>) -> Expr {
        if let Some(x) = f(self) {
            return x;
        }
        let go = |e: &Expr| Box::new(e.replace(f));
        let list = |l: &[Expr]| l.iter().map(|e| e.replace(f)).collect();
        let sorted = |l: &[Order]| {
            let key = |o: &Order| Order {
                expr: o.expr.replace(f),
                ..o.clone()
            };
            l.iter().map(key).collect()
        };
        match self {
            Expr::Col(..) | Expr::Null | Expr::Today(_) => self.clone(),
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Timestamp(_) | Expr::TimestampTz(_) | Expr::Bool(_) => self.clone(),
            Expr::Neg(e) => Expr::Neg(go(e)),
            Expr::AtZone(e, zone) => Expr::AtZone(go(e), zone.clone()),
            Expr::FromUtc(e) => Expr::FromUtc(go(e)),
            Expr::AddDays(e, n) => Expr::AddDays(go(e), *n),
            Expr::AddMonths(e, n) => Expr::AddMonths(go(e), *n),
            Expr::StartOfDay(e, zone) => Expr::StartOfDay(go(e), zone.clone()),
            Expr::Trunc(unit, e) => Expr::Trunc(*unit, go(e)),
            Expr::Not(e) => Expr::Not(go(e)),
            Expr::Bin(op, a, b) => Expr::Bin(*op, go(a), go(b)),
            Expr::IsNull(e, n) => Expr::IsNull(go(e), *n),
            Expr::In(e, l, n) => Expr::In(go(e), list(l), *n),
            Expr::Between(a, b, c, n) => Expr::Between(go(a), go(b), go(c), *n),
            Expr::Coalesce(l) => Expr::Coalesce(list(l)),
            Expr::Func(g, l) => Expr::Func(*g, list(l)),
            Expr::Cast { x, from, to, strict } => Expr::Cast {
                x: go(x),
                from: *from,
                to: *to,
                strict: *strict,
            },
            Expr::Case(w, e) => Expr::Case(w.iter().map(|(a, b)| (a.replace(f), b.replace(f))).collect(), e.as_deref().map(go)),
            Expr::Agg(g, d, a) => Expr::Agg(*g, *d, a.as_deref().map(go)),
            Expr::StringAgg(s) => Expr::StringAgg(Box::new(StringAgg {
                x: s.x.replace(f),
                separator: s.separator.clone(),
                distinct: s.distinct,
                order: sorted(&s.order),
            })),
            Expr::Window(w) => Expr::Window(Box::new(Window {
                func: match &w.func {
                    WindowFunc::RowNumber | WindowFunc::Rank { .. } => w.func.clone(),
                    WindowFunc::Agg(g, a) => WindowFunc::Agg(*g, a.as_ref().map(|a| a.replace(f))),
                    WindowFunc::Shift { x, by, default } => WindowFunc::Shift {
                        x: x.replace(f),
                        by: *by,
                        default: default.as_ref().map(|d| d.replace(f)),
                    },
                },
                partition: list(&w.partition),
                order: sorted(&w.order),
                frame: w.frame,
            })),
        }
    }
    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Col(..) | Expr::Null | Expr::Today(_) => vec![],
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Timestamp(_) | Expr::TimestampTz(_) | Expr::Bool(_) => vec![],
            Expr::Neg(e) | Expr::Not(e) | Expr::IsNull(e, _) | Expr::Cast { x: e, .. } => vec![e],
            Expr::AtZone(e, _)
            | Expr::FromUtc(e)
            | Expr::Trunc(_, e)
            | Expr::AddDays(e, _)
            | Expr::AddMonths(e, _)
            | Expr::StartOfDay(e, _) => vec![e],
            Expr::Bin(_, a, b) => vec![a, b],
            Expr::In(e, l, _) => std::iter::once(&**e).chain(l).collect(),
            Expr::Between(a, b, c, _) => vec![a, b, c],
            Expr::Coalesce(l) | Expr::Func(_, l) => l.iter().collect(),
            Expr::Case(w, e) => w.iter().flat_map(|(a, b)| [a, b]).chain(e.as_deref()).collect(),
            Expr::Agg(_, _, a) => a.as_deref().into_iter().collect(),
            Expr::StringAgg(s) => std::iter::once(&s.x).chain(s.order.iter().map(|o| &o.expr)).collect(),
            Expr::Window(w) => {
                let (a, b) = match &w.func {
                    WindowFunc::RowNumber | WindowFunc::Rank { .. } => (None, None),
                    WindowFunc::Agg(_, a) => (a.as_ref(), None),
                    WindowFunc::Shift { x, default, .. } => (Some(x), default.as_ref()),
                };
                a.into_iter().chain(b).chain(w.keys()).collect()
            }
        }
    }
    pub fn has_today(&self) -> bool {
        matches!(self, Expr::Today(_)) || self.children().into_iter().any(Expr::has_today)
    }
    pub fn has_agg(&self) -> bool {
        matches!(self, Expr::Agg(..) | Expr::StringAgg(_)) || self.children().into_iter().any(Expr::has_agg)
    }
    /// All window functions in it, which are never inside each other
    pub fn windows(&self) -> Vec<&Window> {
        match self {
            Expr::Window(w) => vec![w],
            _ => self.children().into_iter().flat_map(Expr::windows).collect(),
        }
    }
    pub fn string_aggs(&self) -> Vec<&StringAgg> {
        match self {
            Expr::StringAgg(s) => vec![s],
            _ => self.children().into_iter().flat_map(Expr::string_aggs).collect(),
        }
    }
    /// The same as `replace`, but only for the current row: leaves window functions as they are
    pub fn replace_here(&self, f: &impl Fn(&Expr) -> Option<Expr>) -> Expr {
        self.replace(&|x| {
            if matches!(x, Expr::Window(_)) {
                Some(f(x).unwrap_or_else(|| x.clone()))
            } else {
                f(x)
            }
        })
    }
    /// The position of a `cast` that could fail
    pub fn strict_cast(&self) -> Option<Span> {
        match self {
            Expr::Cast {
                strict: Strict(Some(s)), ..
            } => Some(*s),
            _ => self.children().into_iter().find_map(Expr::strict_cast),
        }
    }
    pub fn columns(&self) -> Vec<(usize, usize)> {
        match self {
            Expr::Col(t, c) => vec![(*t, *c)],
            _ => self.children().into_iter().flat_map(Expr::columns).collect(),
        }
    }
    pub fn is_const(&self) -> bool {
        matches!(
            self,
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Timestamp(_) | Expr::TimestampTz(_) | Expr::Bool(_)
        )
    }
    /// The conditions separated by `and`
    pub fn conjuncts(&self) -> Vec<&Expr> {
        match self {
            Expr::Bin(BinOp::And, a, b) => [a.conjuncts(), b.conjuncts()].concat(),
            e => vec![e],
        }
    }
    /// The type of a checked expression. None for an expression that is only NULL
    pub fn ty(&self, col: &impl Fn(usize, usize) -> Type) -> Option<Type> {
        match self {
            Expr::Col(t, c) => Some(col(*t, *c)),
            Expr::Num { decimal, .. } => Some(if *decimal { Type::Decimal } else { Type::Int }),
            Expr::Str(_) | Expr::StringAgg(_) => Some(Type::Text),
            Expr::Date(_) | Expr::Today(_) | Expr::AddDays(..) | Expr::AddMonths(..) => Some(Type::Date),
            Expr::Timestamp(_) | Expr::AtZone(..) => Some(Type::Timestamp),
            Expr::TimestampTz(_) | Expr::FromUtc(_) | Expr::StartOfDay(..) => Some(Type::TimestampTz),
            Expr::Null => None,
            Expr::Cast { to, .. } => Some(*to),
            Expr::Neg(e) | Expr::Trunc(_, e) => e.ty(col),
            Expr::Bin(BinOp::Div, ..) | Expr::Agg(AggFunc::Avg, ..) => Some(Type::Float),
            Expr::Bin(op, a, b) if op.is_arith() => unify(a.ty(col), b.ty(col)).ok().flatten(),
            Expr::Bool(_) | Expr::Not(_) | Expr::Bin(..) | Expr::IsNull(..) | Expr::In(..) | Expr::Between(..) => Some(Type::Bool),
            Expr::Func(Func::Like(_), _) => Some(Type::Bool),
            Expr::Func(Func::Lower | Func::Upper | Func::Trim | Func::Concat | Func::Substring(..), _) => Some(Type::Text),
            Expr::Func(Func::Remainder(_) | Func::Extract(_) | Func::Days, _) => Some(Type::Int),
            Expr::Coalesce(l) | Expr::Func(Func::Round(_) | Func::Abs | Func::Greatest | Func::Least, l) => {
                l.iter().fold(None, |t, e| unify(t, e.ty(col)).ok().flatten())
            }
            Expr::Case(w, e) => w
                .iter()
                .map(|(_, e)| e)
                .chain(e.as_deref())
                .fold(None, |t, e| unify(t, e.ty(col)).ok().flatten()),
            Expr::Agg(AggFunc::Count, ..) => Some(Type::Int),
            Expr::Agg(_, _, a) => a.as_ref().and_then(|a| a.ty(col)),
            Expr::Window(w) => match &w.func {
                WindowFunc::RowNumber | WindowFunc::Rank { .. } | WindowFunc::Agg(AggFunc::Count, _) => Some(Type::Int),
                WindowFunc::Agg(AggFunc::Avg, _) => Some(Type::Float),
                WindowFunc::Agg(_, a) => a.as_ref().and_then(|a| a.ty(col)),
                WindowFunc::Shift { x, .. } => x.ty(col),
            },
        }
    }
}

/// `a is not distinct from b`, written with other operators, so that the proofs know what it means. It is never NULL
pub fn same_or_both_null(a: Expr, b: Expr) -> Expr {
    let is_null = |x: &Expr, negated| Expr::IsNull(Box::new(x.clone()), negated);
    let and = |x, y| Expr::Bin(BinOp::And, Box::new(x), Box::new(y));
    let set = and(is_null(&a, true), is_null(&b, true));
    let both = and(is_null(&a, false), is_null(&b, false));
    let equal = Expr::Bin(BinOp::Eq, Box::new(a), Box::new(b));
    Expr::Bin(BinOp::Or, Box::new(and(set, equal)), Box::new(both))
}

/// The two sides, if this is what `same_or_both_null` returns
pub fn sides_of_same(e: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::Bin(BinOp::Or, set, _) = e else { return None };
    let Expr::Bin(BinOp::And, _, equal) = &**set else { return None };
    let Expr::Bin(BinOp::Eq, a, b) = &**equal else { return None };
    (*e == same_or_both_null((**a).clone(), (**b).clone())).then_some((a, b))
}

/// Combines two types into one. None is an expression that is only NULL.
#[allow(clippy::result_unit_err)] // The only reason for failure is that the types differ. The caller writes the message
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
    /// The types of the columns in a query
    pub fn query_col_ty<'a>(&'a self, q: &'a Query) -> impl Fn(usize, usize) -> Type + 'a {
        move |t, c| self.rels[q.tables[t].rel].cols[c].ty
    }
    /// They are not in the SQL
    pub fn parts_of_full_joins(&self) -> Vec<RelId> {
        let full = self.rels.iter().filter(|r| r.full_join().is_some());
        full.filter_map(Rel::parts).flat_map(|(parts, _)| parts.to_vec()).collect()
    }
    /// The direct references needed to check the contracts
    pub fn deps(&self, r: RelId) -> Vec<RelId> {
        let mut v: Vec<RelId> = self.rels[r].query().iter().flat_map(|q| q.tables.iter().map(|t| t.rel)).collect();
        v.extend(self.rels[r].parts().iter().flat_map(|(parts, _)| parts.iter()));
        v.extend(self.rels[r].claims.iter().filter_map(|c| c.kind.other()));
        if let RelKind::Source { references, .. } = &self.rels[r].kind {
            v.extend(references.iter().flatten().map(|(t, _)| t));
        }
        v.sort();
        v.dedup();
        v
    }
    /// All upstream tables including itself, by index, which is dependency order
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
