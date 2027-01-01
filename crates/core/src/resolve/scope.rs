//! Names and types in expressions.

use super::*;

/// The size limit for expanded calculations. Nested calls can make them grow very quickly
pub(super) const MAX_SIZE: usize = 2000;

pub(super) const MAX_DEPTH: usize = 100;

pub(super) fn size(e: &Expr) -> (usize, usize) {
    let (n, d) = e.children().into_iter().map(size).fold((0, 0), |(n, d), (m, e)| (n + m, d.max(e)));
    (n + 1, d + 1)
}

pub(super) fn check_size(e: &Expr, span: Span) -> Result<()> {
    let (n, depth) = size(e);
    if n > MAX_SIZE || depth > MAX_DEPTH {
        return Err(
            Diagnostic::new(span, "the calculation becomes too large when its functions are expanded")
                .note("split it by moving intermediate results into a WITH"),
        );
    }
    Ok(())
}

/// Whether a date is always the first day of a month
fn starts_a_month(e: &Expr) -> bool {
    match e {
        Expr::Trunc(unit, _) => *unit <= Unit::Month,
        Expr::Cast {
            x, from: Type::Timestamp, ..
        } => starts_a_month(x),
        Expr::Date(s) => start_of_date(s).is_some_and(is_month_start),
        Expr::AddMonths(..) => true,
        _ => false,
    }
}

/// The most days that can be added to a date
const MAX_DAYS: i64 = 36_500;

/// Functions that are only used with `over`
pub(super) const WINDOWS: [&str; 5] = ["row_number", "rank", "dense_rank", "lag", "lead"];

pub(super) const BUILT_IN: [&str; 21] = [
    "today",
    "start_of_day",
    "sum",
    "count",
    "min",
    "max",
    "avg",
    "coalesce",
    "cast",
    "try_cast",
    "date_trunc",
    "nullif",
    "lower",
    "upper",
    "trim",
    "substring",
    "round",
    "abs",
    "greatest",
    "least",
    "extract",
];

pub(super) fn null_only(span: Span) -> Diagnostic {
    Diagnostic::new(span, "an expression that is only NULL has no type, so it cannot be used here")
        .note("to test for NULL, write `is null`")
}

/// A failing `cast` stops a query, but a condition about the data must give an answer for every row
pub(super) fn no_strict_cast(x: &Expr, span: Span, place: &str) -> Result<()> {
    match x.strict_cast() {
        Some(_) => Err(
            Diagnostic::new(span, format!("{place} cannot use `cast` to convert a text. Write `try_cast`"))
                .note("`try_cast(column as int) is not null` says that every value can be converted"),
        ),
        None => Ok(()),
    }
}

/// Whether values of the types can be compared
pub(super) fn same_kind(a: &ast::Expr, t: Type, b: &ast::Expr, u: Type) -> Result<()> {
    if unify(Some(t), Some(u)).is_ok() {
        return Ok(());
    }
    let d = Diagnostic::new(
        a.span.to(b.span),
        format!("cannot compare different types ({} and {})", t.name(), u.name()),
    );
    Err(match (t, u) {
        (Type::TimestampTz, Type::Timestamp | Type::Date) | (Type::Timestamp | Type::Date, Type::TimestampTz) => d
            .note("the result would depend on the time zone of the connection")
            .note("convert the timestamptz first, such as `ordered_at at time zone 'Asia/Tokyo'`"),
        _ => d,
    })
}

pub(super) fn find_agg(e: &ast::Expr) -> Option<Span> {
    match e.kind {
        ExprKind::Agg { .. } | ExprKind::StringAgg(_) => Some(e.span),
        _ => e.children().into_iter().find_map(find_agg),
    }
}

/// A function with `over`
pub(super) fn find_window(e: &ast::Expr) -> Option<Span> {
    match e.kind {
        ExprKind::Window(_) => Some(e.span),
        _ => e.children().into_iter().find_map(find_window),
    }
}

pub(super) fn grouped_window(span: Span) -> Diagnostic {
    Diagnostic::new(
        span,
        "a function with `over` cannot be in the same SELECT as an aggregate or GROUP BY",
    )
    .note("aggregate in a WITH first, and then use `over`")
}

pub(super) fn has_agg(e: &ast::Expr) -> bool {
    find_agg(e).is_some()
}

pub(super) fn no_agg(e: &ast::Expr, place: &str) -> Result<()> {
    match find_agg(e) {
        Some(s) => {
            let d = Diagnostic::new(s, format!("aggregate functions cannot be used in {place}"));
            Err(match place {
                "WHERE" => d.note("to keep only some of the groups, write the condition in HAVING"),
                _ => d,
            })
        }
        None => Ok(()),
    }
}

pub(super) struct Scope<'a> {
    pub(super) tables: Vec<(String, &'a [Col])>,
    pub(super) fns: &'a Fns<'a>,
    /// The parameter names and values while expanding a function. Table columns are not visible then
    pub(super) args: Option<Vec<(&'a str, Expr, Type)>>,
    /// Columns that `using` combined with a column of an earlier table. They are only found with the name of their table
    pub(super) merged: Vec<(usize, usize)>,
    /// The columns that `using` combined in a FULL JOIN. Without the name of a table, they mean the one that is not NULL
    pub(super) either: Vec<((usize, usize), (usize, usize))>,
    /// If set, a column without a table name belongs to this table: the one in an `exists` or `in`
    pub(super) unnamed: Option<usize>,
    /// Whether functions with `over` can be used
    pub(super) windows: bool,
    /// The names that the SELECT gives its columns
    pub(super) given: Given<'a>,
}

/// Names after `as` in a SELECT
pub(super) enum Given<'a> {
    /// They cannot be used here, which is worth an explanation
    Later(Vec<&'a str>),
    /// They stand for their calculation, unless a table has a column with the same name
    Known(&'a [(String, Expr, Type)]),
}

impl Given<'_> {
    pub(super) fn none() -> Self {
        Given::Later(vec![])
    }
}

/// An `exists` or `in` in a WHERE
pub(super) struct Test<'a> {
    pub(super) query: &'a ast::Subquery,
    pub(super) negated: bool,
    /// The left side of `in`
    pub(super) value: Option<&'a ast::Expr>,
    pub(super) span: Span,
}

impl<'a> Test<'a> {
    pub(super) fn find(e: &'a ast::Expr) -> Option<Test<'a>> {
        let (query, negated, value) = match &e.kind {
            ExprKind::Not(x) => {
                let t = Test::find(x)?;
                return Some(Test {
                    negated: !t.negated,
                    span: e.span,
                    ..t
                });
            }
            ExprKind::Exists(q) => (q, false, None),
            ExprKind::InQuery { expr, query, negated } => (query, *negated, Some(&**expr)),
            _ => return None,
        };
        Some(Test {
            query,
            negated,
            value,
            span: e.span,
        })
    }
}

/// The parts of `a and b and c`
pub(super) fn conjuncts(e: &ast::Expr) -> Vec<&ast::Expr> {
    match &e.kind {
        ExprKind::Binary(BinOp::And, a, b) => [conjuncts(a), conjuncts(b)].concat(),
        _ => vec![e],
    }
}

pub(super) fn all_of(l: impl IntoIterator<Item = Expr>) -> Option<Expr> {
    l.into_iter().reduce(|a, b| Expr::Bin(BinOp::And, Box::new(a), Box::new(b)))
}

// Lets a reference to Vec<Col> be passed directly
impl<'a> Scope<'a> {
    pub(super) fn boolean(&self, e: &ast::Expr, place: &str) -> Result<(Expr, Type)> {
        let (x, t) = self.typed(e)?;
        if t != Type::Bool {
            return Err(Diagnostic::new(
                e.span,
                format!("{place} needs a bool condition, but this is {}", t.name()),
            ));
        }
        Ok((x, t))
    }

    /// An expression with a known type. An expression that is only NULL is an error
    pub(super) fn typed(&self, e: &ast::Expr) -> Result<(Expr, Type)> {
        match self.expr(e)? {
            (x, Some(t)) => Ok((x, t)),
            _ => Err(null_only(e.span)),
        }
    }

    /// A function with `over`
    fn window(&self, w: &ast::Window) -> Result<(Expr, Type)> {
        let parts = match &w.func {
            ast::WindowFunc::RowNumber | ast::WindowFunc::Rank { .. } => vec![],
            ast::WindowFunc::Agg { arg, filter, .. } => arg.iter().chain(filter).collect(),
            ast::WindowFunc::Shift { expr, default, .. } => std::iter::once(expr).chain(default).collect(),
        };
        let keys = w.partition.iter().chain(w.order.iter().map(|o| &o.expr));
        for e in parts.into_iter().chain(keys) {
            if let Some(s) = find_window(e) {
                return Err(Diagnostic::new(s, "a function with `over` cannot be inside another one")
                    .note("calculate the inner one in a WITH first"));
            }
            if let Some(s) = find_agg(e) {
                return Err(grouped_window(s));
            }
        }
        let key = |e: &ast::Expr, place: &str| {
            let (x, t) = self.typed(e)?;
            if x.columns().is_empty() {
                return Err(Diagnostic::new(e.span, format!("{place} cannot contain a constant")));
            }
            Ok((x, t))
        };
        let mut partition = vec![];
        for e in &w.partition {
            let (x, t) = key(e, "PARTITION BY")?;
            if t == Type::Float {
                return Err(Diagnostic::new(e.span, "PARTITION BY cannot contain a floating-point value")
                    .note("because of rounding errors, results of division and avg that should be equal can differ"));
            }
            partition.push(x);
        }
        let mut order = vec![];
        for o in &w.order {
            order.push(Order {
                expr: key(&o.expr, "ORDER BY")?.0,
                desc: o.desc,
                nulls_first: o.nulls_first,
            });
        }
        let (func, ty) = match &w.func {
            ast::WindowFunc::RowNumber => (WindowFunc::RowNumber, Type::Int),
            ast::WindowFunc::Rank { dense } => (WindowFunc::Rank { dense: *dense }, Type::Int),
            ast::WindowFunc::Agg { func, arg, filter } => {
                let (x, ty) = self.aggregate(*func, arg.as_ref(), filter.as_ref())?;
                (WindowFunc::Agg(*func, x), ty)
            }
            ast::WindowFunc::Shift { expr, by, default } => {
                let (x, t) = self.typed(expr)?;
                let default = default.as_ref().map(|d| {
                    let (y, u) = self.typed(d)?;
                    // Otherwise some databases would round it to the type of the column
                    if (u != t || t == Type::Decimal) && !(u == Type::Int && t.is_numeric()) {
                        if t.is_numeric() && u.is_numeric() {
                            return Err(
                                Diagnostic::new(d.span, "the value for when there is no such row must be a whole number")
                                    .note("databases could round it to the digits of the column"),
                            );
                        }
                        return Err(Diagnostic::new(
                            d.span,
                            format!(
                                "this value is used where there is no such row, so it must be {}, but it is {}",
                                t.name(),
                                u.name()
                            ),
                        ));
                    }
                    Ok(y)
                });
                let default = default.transpose()?;
                (WindowFunc::Shift { x, by: *by, default }, t)
            }
        };
        Ok((
            Expr::Window(Box::new(Window {
                func,
                partition,
                order,
                frame: w.frame,
            })),
            ty,
        ))
    }

    /// The argument of an aggregate, without the rows that `filter` leaves out, and the type of the result
    fn aggregate(&self, func: ast::AggFunc, arg: Option<&ast::Expr>, filter: Option<&ast::Expr>) -> Result<(Option<Expr>, Type)> {
        // Aggregates leave out NULL, so `sum(x) filter (where c)` is `sum(case when c then x else null end)`
        let filter = filter.map(|c| self.boolean(c, "FILTER")).transpose()?;
        let kept = |x: Expr| match &filter {
            Some((c, _)) => Expr::Case(vec![(c.clone(), x)], Some(Box::new(Expr::Null))),
            None => x,
        };
        let Some(a) = arg else {
            let one = Expr::Num {
                value: sqpt_syntax::Dec::ONE,
                decimal: false,
            };
            return Ok((filter.is_some().then(|| kept(one)), Type::Int));
        };
        use ast::AggFunc::*;
        let (x, t) = match func {
            Sum | Avg => self.numeric(a)?,
            _ => self.typed(a)?,
        };
        let ty = match func {
            Count => Type::Int,
            Avg => Type::Float,
            _ => t,
        };
        Ok((Some(kept(x)), ty))
    }

    fn string_agg(&self, s: &ast::StringAgg) -> Result<Expr> {
        let keys = s.order.iter().map(|o| &o.expr);
        if let Some(span) = std::iter::once(&s.arg).chain(keys).chain(&s.filter).find_map(find_agg) {
            return Err(Diagnostic::new(span, "aggregate functions cannot be nested"));
        }
        let (x, t) = self.typed(&s.arg)?;
        if t != Type::Text {
            return Err(
                Diagnostic::new(s.arg.span, format!("`string_agg` needs a text, but this is {}", t.name()))
                    .note("convert it with `cast(... as text)`"),
            );
        }
        let (Some(kept), _) = self.aggregate(ast::AggFunc::Min, Some(&s.arg), s.filter.as_ref())? else {
            unreachable!("it has an argument")
        };
        let mut order = vec![];
        for o in &s.order {
            let (expr, _) = self.typed(&o.expr)?;
            if expr.columns().is_empty() {
                return Err(Diagnostic::new(o.expr.span, "ORDER BY cannot contain a constant"));
            }
            if s.distinct && (expr != x || s.order.len() > 1) {
                return Err(Diagnostic::new(
                    o.expr.span,
                    "with `distinct`, `string_agg` can only be in the order of the text itself",
                )
                .note("several rows can have the same text, so another order would not be clear"));
            }
            order.push(Order {
                expr: if s.distinct { kept.clone() } else { expr },
                desc: o.desc,
                // The text that it sorts by is never NULL
                nulls_first: o.nulls_first && !s.distinct,
            });
        }
        Ok(Expr::StringAgg(Box::new(StringAgg {
            x: kept,
            separator: s.separator.clone(),
            distinct: s.distinct,
            order,
        })))
    }

    /// The condition in QUALIFY. `items` are the output columns, which it can use by name
    pub(super) fn qualify(&self, e: &ast::Expr, items: &[(String, Expr)]) -> Result<Expr> {
        let wrong = || {
            Diagnostic::new(
                e.span,
                "QUALIFY can only compare a `row_number()`, `rank()` or `dense_rank()` with a number",
            )
            .note("write `qualify row_number() over (...) = 1`, or use the name of such a column")
        };
        let ExprKind::Binary(op, a, b) = &e.kind else {
            return Err(wrong());
        };
        let ExprKind::Number { value, decimal: false } = b.kind else {
            return Err(wrong());
        };
        let number = match &a.kind {
            ExprKind::Window(w) => self.window(w)?.0,
            ExprKind::Column { table: None, name } => {
                let found = items.iter().find(|(n, _)| *n == name.name);
                found.map(|(_, x)| x.clone()).ok_or_else(wrong)?
            }
            _ => return Err(wrong()),
        };
        if !matches!(&number, Expr::Window(w) if matches!(w.func, WindowFunc::RowNumber | WindowFunc::Rank { .. })) {
            return Err(wrong());
        }
        if !op.is_comparison() {
            return Err(wrong());
        }
        Ok(Expr::Bin(*op, Box::new(number), Box::new(Expr::Num { value, decimal: false })))
    }

    /// The table of an `exists` or `in`, which will be table number `at` of the query. `self` has the tables of the outer SELECT
    pub(super) fn test(&self, t: &Test, rel: RelId, cols: &'a [Col], at: usize) -> Result<Table> {
        let alias = &t.query.table.alias;
        if self.tables.iter().any(|(a, _)| *a == alias.name) {
            return Err(Diagnostic::new(
                alias.span,
                format!("table name `{}` is used twice. Give one of them an alias", alias.name),
            ));
        }
        let own = self.tables.len();
        let mut tables = self.tables.clone();
        tables.push((alias.name.clone(), cols));
        let inner = Scope {
            tables,
            fns: self.fns,
            args: None,
            merged: self.merged.clone(),
            either: vec![],
            unnamed: Some(own),
            windows: false,
            given: Given::none(),
        };
        let place = |e: &Expr| {
            e.replace(&|x| {
                if let Expr::Col(t, c) = x {
                    (*t == own).then_some(Expr::Col(at, *c))
                } else {
                    None
                }
            })
        };
        let mut on = vec![];
        for e in t.query.where_.iter().flat_map(conjuncts) {
            no_agg(e, "WHERE")?;
            on.push(place(&inner.boolean(e, "WHERE")?.0));
        }
        let filter = all_of(on.clone());
        let mut not_in = None;
        if let Some(value) = t.value {
            let Some(item) = &t.query.item else {
                return Err(Diagnostic::new(
                    t.span,
                    "`in (select * ...)` is not supported. Write the column name",
                ));
            };
            no_agg(value, "WHERE")?;
            no_agg(item, "WHERE")?;
            let ((x, ty), (y, other)) = (self.typed(value)?, inner.typed(item)?);
            same_kind(value, ty, item, other)?;
            if !y.columns().iter().any(|(t, _)| *t == own) {
                return Err(Diagnostic::new(
                    item.span,
                    format!("this does not use a column of `{}`, the table in this `in`", alias.name),
                ));
            }
            let y = place(&y);
            on.insert(0, Expr::Bin(BinOp::Eq, Box::new(x.clone()), Box::new(y.clone())));
            not_in = t.negated.then(|| {
                Box::new(NotIn {
                    value: x,
                    of: y,
                    filter,
                    span: t.span,
                })
            });
        } else {
            if let Some(item) = t.query.item.as_ref().filter(|i| !matches!(i.kind, ExprKind::Null)) {
                no_agg(item, "`exists`")?;
                inner.typed(item)?;
            }
            // Otherwise it keeps either all rows or none, which is most likely a forgotten table name
            if !on.iter().flat_map(Expr::columns).any(|(t, _)| t < own) {
                return Err(
                    Diagnostic::new(t.span, "the WHERE in this `exists` does not use a table of the outer SELECT")
                        .note("compare a column with one of the outer SELECT, such as `where o.customer_id = c.customer_id`"),
                );
            }
        }
        Ok(Table {
            rel,
            alias: alias.name.clone(),
            span: t.query.table.name.span.to(alias.span),
            join: Some(if t.negated {
                ast::JoinKind::NotExists
            } else {
                ast::JoinKind::Exists
            }),
            on: all_of(on),
            not_in,
        })
    }

    /// The start of a month, plus or minus a number of months
    fn add_months(&self, l: &ast::Expr, op: BinOp, n: i64) -> Result<(Expr, Option<Type>)> {
        let (x, t) = self.typed(l)?;
        let n = match op {
            BinOp::Add => n,
            BinOp::Sub => -n,
            _ => return Err(Diagnostic::new(l.span, "an `interval` can only be used with `+` and `-`")),
        };
        if t != Type::Date {
            return Err(Diagnostic::new(
                l.span,
                format!("an `interval` can only be added to a date, but this is {}", t.name()),
            )
            .note("convert it with `cast(... as date)`"));
        }
        if !starts_a_month(&x) {
            return Err(
                Diagnostic::new(l.span, "an `interval` can only be added to the first day of a month")
                    .note("one month before March 31 does not exist. For the start of the month, write `date_trunc('month', ...)`"),
            );
        }
        let (x, n) = match x {
            Expr::AddMonths(x, m) => (*x, n + m),
            x => (x, n),
        };
        let e = match (&x, n) {
            (_, 0) => x,
            (Expr::Date(s), _) => {
                let t = add_months(start_of_date(s).expect("checked by the parser"), n);
                if !in_range(t) {
                    return Err(Diagnostic::new(l.span, "dates are from year 1 to 9999"));
                }
                Expr::Date(date_of(t))
            }
            _ => Expr::AddMonths(Box::new(x), n),
        };
        Ok((e, Some(Type::Date)))
    }

    /// A date plus or minus a whole number of days
    fn add_days(&self, x: Expr, op: BinOp, l: &ast::Expr, r: &ast::Expr) -> Result<(Expr, Option<Type>)> {
        let ExprKind::Number { value, decimal: false } = &r.kind else {
            return Err(
                Diagnostic::new(r.span, "only a whole number of days can be added to or subtracted from a date")
                    .note("write the number itself, such as `today('Asia/Tokyo') - 1`"),
            );
        };
        let n = value.to_string().parse::<i64>().ok().filter(|n| n.abs() <= MAX_DAYS);
        let n = match (op, n) {
            (BinOp::Add, Some(n)) => n,
            (BinOp::Sub, Some(n)) => -n,
            (_, None) => return Err(Diagnostic::new(r.span, format!("the number of days can be at most {MAX_DAYS}"))),
            _ => return Err(Diagnostic::new(l.span, "a date can only be used with `+` and `-`")),
        };
        // Put `+ 1 + 1` into one number, so that equal dates are written in the same way
        let (x, n) = match x {
            Expr::AddDays(x, m) => (*x, n + m),
            x => (x, n),
        };
        let e = match (&x, n) {
            (_, 0) => x,
            (Expr::Date(s), _) => {
                let t = start_of_date(s).expect("checked by the parser") + n * DAY;
                if !in_range(t) {
                    return Err(Diagnostic::new(l.span.to(r.span), "dates are from year 1 to 9999"));
                }
                Expr::Date(date_of(t))
            }
            _ => Expr::AddDays(Box::new(x), n),
        };
        Ok((e, Some(Type::Date)))
    }

    fn start_of_day(&self, e: &ast::Expr, zone: &str, span: Span) -> Result<(Expr, Option<Type>)> {
        let (x, t) = self.typed(e)?;
        if t != Type::Date {
            return Err(Diagnostic::new(
                e.span,
                format!("`start_of_day` needs a date, but this is {}", t.name()),
            ));
        }
        if clear_days_since(zone).is_none() {
            return Err(Diagnostic::new(span, format!("`start_of_day` is not supported for '{zone}'"))
                .note("when clocks are set back there, midnight happens twice"));
        }
        Ok((Expr::StartOfDay(Box::new(x), zone.into()), Some(Type::TimestampTz)))
    }

    pub(super) fn numeric(&self, e: &ast::Expr) -> Result<(Expr, Type)> {
        let (x, t) = self.typed(e)?;
        self.number(e, x, t)
    }

    fn number(&self, e: &ast::Expr, x: Expr, t: Type) -> Result<(Expr, Type)> {
        if !t.is_numeric() {
            return Err(Diagnostic::new(e.span, format!("expected a number, but this is {}", t.name())));
        }
        Ok((x, t))
    }

    /// From timestamptz to timestamp. From timestamp to timestamptz only in UTC
    fn at_zone(&self, e: &ast::Expr, zone: &str) -> Result<(Expr, Option<Type>)> {
        let (x, t) = self.typed(e)?;
        let x = Box::new(x);
        match t {
            Type::TimestampTz => Ok((Expr::AtZone(x, zone.into()), Some(Type::Timestamp))),
            Type::Timestamp if zone == "UTC" => Ok((Expr::FromUtc(x), Some(Type::TimestampTz))),
            Type::Timestamp => Err(
                Diagnostic::new(e.span, format!("converting timestamp to timestamptz in '{zone}' is not supported"))
                    .note("when clocks change, some times happen twice or never, so only 'UTC' is supported")
                    .note(format!("if the times are in UTC, write `at time zone 'UTC' at time zone '{zone}'`")),
            ),
            _ => Err(Diagnostic::new(
                e.span,
                format!("`at time zone` needs timestamptz or timestamp, but this is {}", t.name()),
            )),
        }
    }

    fn trunc(&self, e: &ast::Expr, unit: Unit) -> Result<(Expr, Option<Type>)> {
        let (x, t) = self.typed(e)?;
        let d = match t {
            Type::Timestamp => None,
            Type::Date if unit < Unit::Day => None,
            Type::Date => Some(Diagnostic::new(
                e.span,
                format!("this is a date, so `date_trunc` cannot cut it to '{}'", unit.name()),
            )),
            Type::TimestampTz => Some(
                Diagnostic::new(e.span, "`date_trunc` needs a date or timestamp, but this is timestamptz")
                    .note("the result would depend on the time zone of the connection")
                    .note("convert the timestamptz first, such as `ordered_at at time zone 'Asia/Tokyo'`"),
            ),
            _ => Some(Diagnostic::new(
                e.span,
                format!("`date_trunc` needs a date or timestamp, but this is {}", t.name()),
            )),
        };
        d.map_or_else(|| Ok((Expr::Trunc(unit, Box::new(x)), Some(t))), Err)
    }

    pub(super) fn comparable(&self, a: &ast::Expr, b: &ast::Expr) -> Result<(Expr, Expr)> {
        let ((x, t), (y, u)) = (self.typed(a)?, self.typed(b)?);
        same_kind(a, t, b, u)?;
        Ok((x, y))
    }

    /// `a is distinct from b`, or `a is not distinct from b` if `negated`
    fn distinct(&self, a: &ast::Expr, b: &ast::Expr, negated: bool) -> Result<Expr> {
        let null = |x: Expr, set| Expr::IsNull(Box::new(x), set);
        match (&a.kind, &b.kind) {
            (_, ExprKind::Null) => return Ok(null(self.typed(a)?.0, !negated)),
            (ExprKind::Null, _) => return Ok(null(self.typed(b)?.0, !negated)),
            _ => {}
        }
        let (x, y) = self.comparable(a, b)?;
        // Only one of them can be NULL if the other is a constant, which makes it simpler
        let (x, y) = if x.is_const() { (y, x) } else { (x, y) };
        if y.is_const() {
            let set = null(x.clone(), negated);
            let (op, and) = if negated { (BinOp::Eq, BinOp::And) } else { (BinOp::Ne, BinOp::Or) };
            return Ok(Expr::Bin(and, Box::new(set), Box::new(Expr::Bin(op, Box::new(x), Box::new(y)))));
        }
        // Both sides are in it three times, so nested ones grow quickly
        let same = same_or_both_null(x, y);
        check_size(&same, a.span.to(b.span))?;
        Ok(if negated { same } else { Expr::Not(Box::new(same)) })
    }

    pub(super) fn unify_all<'e>(&self, es: impl Iterator<Item = &'e ast::Expr>) -> Result<(Vec<Expr>, Option<Type>)> {
        let (mut v, mut ty) = (vec![], None);
        for e in es {
            let (x, t) = self.expr(e)?;
            ty = unify(ty, t).map_err(|_| {
                Diagnostic::new(
                    e.span,
                    format!("the types do not match ({} and {})", ty.unwrap().name(), t.unwrap().name()),
                )
            })?;
            v.push(x);
        }
        Ok((v, ty))
    }

    pub(super) fn cast(&self, span: Span, e: &ast::Expr, to: Type, safe: bool) -> Result<(Expr, Option<Type>)> {
        let (x, from) = self.typed(e)?;
        if from == to {
            return Ok((x, Some(to)));
        }
        use Type::*;
        if !matches!(
            (from, to),
            (Text, Int | Decimal | Date) | (Int, Decimal | Text) | (Date, Text) | (Timestamp, Date)
        ) {
            let d = Diagnostic::new(span, format!("converting {} to {} is not supported", from.name(), to.name()));
            return Err(match (from, to) {
                (Decimal | Float, Int) => d.note("databases round in different ways, so the result would depend on the database"),
                (Decimal | Float, Text) => {
                    d.note("databases write decimal places in different ways, so the result would depend on the database")
                }
                (TimestampTz, Date) => d
                    .note("the date depends on the time zone, so it would change with the settings of the connection")
                    .note("write the time zone, such as `cast(ordered_at at time zone 'Asia/Tokyo' as date)`"),
                _ => d.note(
                    "the supported conversions are text to int / decimal / date, int to decimal / text, date to text, and timestamp to date",
                ),
            });
        }
        if x.is_const()
            && let Some(v) = convert_constant(&x, to)
        {
            return Ok((v, Some(to)));
        }
        let cast = Expr::Cast {
            x: Box::new(x),
            from,
            to,
            strict: Strict((from == Text && !safe).then_some(span)),
        };
        Ok((cast, Some(to)))
    }

    /// Expands a function call. Separate from `expr` to keep its stack frame small, because the recursion is deep
    pub(super) fn call(&self, span: Span, name: &ast::Ident, args: &[ast::Expr]) -> Result<(Expr, Option<Type>)> {
        let key = self.fns.paths.full(name)?;
        let Some(f) = self.fns.defs.get(&key) else {
            let mut known: Vec<&str> = self.fns.defs.keys().map(String::as_str).collect();
            known.sort();
            let known: Vec<_> = BUILT_IN.into_iter().chain(WINDOWS).chain(["string_agg"]).chain(known).collect();
            let e = Diagnostic::new(name.span, format!("there is no function `{}`", name.name));
            return Err(match scalar::instead(&name.name) {
                Some(hint) => e.note(hint),
                None => did_you_mean(&name.name, known.iter().copied(), e).note(format!("available functions: {}", known.join(", "))),
            });
        };
        if args.len() != f.params.len() {
            let params: Vec<_> = f.params.iter().map(|(n, t)| format!("{n} {}", t.name())).collect();
            return Err(Diagnostic::new(
                span,
                format!("`{}` takes {} arguments, but {} were given", name.name, f.params.len(), args.len()),
            )
            .note(format!("definition: {}({})", name.name, params.join(", "))));
        }
        let mut values = vec![];
        for (a, (param, want)) in args.iter().zip(&f.params) {
            let (x, t) = self.typed(a)?;
            if !assignable(t, *want) {
                return Err(Diagnostic::new(
                    a.span,
                    format!("parameter `{param}` needs {}, but this is {}", want.name(), t.name()),
                ));
            }
            values.push((param.as_str(), x, t));
        }
        self.fns.calls.borrow_mut().push((name.span, f.index));
        // Put in the arguments and go through the calculation again. Types are decided again from the arguments
        let inner = Scope {
            tables: vec![],
            fns: self.fns,
            args: Some(values),
            merged: vec![],
            either: vec![],
            unnamed: None,
            windows: false,
            given: Given::none(),
        };
        let (x, t) = inner.typed(&f.body)?;
        check_size(&x, span)?;
        Ok((x, Some(t)))
    }

    pub(super) fn column(&self, table: Option<&ast::Ident>, name: &ast::Ident) -> Result<(Expr, Option<Type>)> {
        let hits: Vec<(usize, usize)> = self
            .tables
            .iter()
            .enumerate()
            .filter(|(_, (a, _))| table.is_none_or(|t| t.name == *a))
            .filter_map(|(i, (_, cols))| cols.iter().position(|c| c.name == name.name).map(|j| (i, j)))
            .filter(|at| table.is_some() || self.unnamed.map_or(!self.merged.contains(at), |t| t == at.0))
            .collect();
        Ok(match hits[..] {
            [at] if let Some((_, other)) = self.either.iter().find(|(x, _)| *x == at && table.is_none()) => {
                let l = [at, *other].map(|(t, c)| Expr::Col(t, c)).to_vec();
                let types = [at, *other].map(|(t, c)| Some(self.tables[t].1[c].ty));
                (Expr::Coalesce(l), unify(types[0], types[1]).expect("compared before"))
            }
            [(i, j)] => (Expr::Col(i, j), Some(self.tables[i].1[j].ty)),
            [] => {
                if table.is_none()
                    && let Given::Known(all) = self.given
                    && let Some((_, x, t)) = all.iter().find(|(n, ..)| *n == name.name)
                {
                    return Ok((x.clone(), Some(*t)));
                }
                if let Some(t) = table
                    && !self.tables.iter().any(|(a, _)| *a == t.name)
                {
                    let d = Diagnostic::new(t.span, format!("table `{}` cannot be used here", t.name));
                    let tables: Vec<_> = self.tables.iter().map(|(a, _)| format!("`{a}`")).collect();
                    return Err(match &self.tables[..] {
                        [] => d,
                        // The columns of a result
                        [(none, _)] if none.is_empty() => d.note(format!(
                            "a contract is about the columns of the result, so write them without a table name: `{}`",
                            name.name
                        )),
                        _ => d.note(format!("the tables here are {}", tables.join(", "))),
                    });
                }
                if table.is_none()
                    && let Given::Later(all) = &self.given
                    && all.contains(&name.name.as_str())
                {
                    return Err(Diagnostic::new(
                        name.span,
                        format!("`{}` is a name given in this SELECT, so it cannot be used here", name.name),
                    )
                    .note("repeat its calculation here, or calculate it in a WITH and use it in the next SELECT"));
                }
                let known: Vec<_> = self
                    .tables
                    .iter()
                    .enumerate()
                    .filter(|(i, (a, _))| table.map_or(self.unnamed.is_none_or(|t| t == *i), |t| t.name == *a))
                    .flat_map(|(_, (_, c))| c.iter().map(|c| c.name.as_str()))
                    .collect();
                let d = Diagnostic::new(name.span, format!("there is no column `{}`", name.name));
                let mut d = did_you_mean(&name.name, known.iter().copied(), d).note(format!("available columns: {}", known.join(", ")));
                if table.is_none()
                    && self.unnamed.is_some()
                    && let Some((t, _)) = self.tables.iter().find(|(_, c)| c.iter().any(|c| c.name == name.name))
                {
                    d = d.note(format!(
                        "inside `exists` and `in`, a column of the outer SELECT needs its table name: `{t}.{}`",
                        name.name
                    ));
                }
                return Err(d);
            }
            _ => {
                let c: Vec<_> = hits.iter().map(|(i, _)| format!("{}.{}", self.tables[*i].0, name.name)).collect();
                return Err(Diagnostic::new(
                    name.span,
                    format!("column `{}` is ambiguous, because several tables have it", name.name),
                )
                .note(format!("candidates: {}", c.join(", "))));
            }
        })
    }

    pub(super) fn expr(&self, e: &ast::Expr) -> Result<(Expr, Option<Type>)> {
        let b = Box::new;
        let bool_ = Some(Type::Bool);
        Ok(match &e.kind {
            ExprKind::Call { name, args } => match self.scalar(e.span, &name.name, args)? {
                Some(x) => x,
                None => self.call(e.span, name, args)?,
            },
            ExprKind::Column { table: None, name } if self.args.is_some() => {
                let args = self.args.as_ref().unwrap();
                let (_, x, t) = args.iter().find(|(n, ..)| *n == name.name).expect("checked at the definition");
                (x.clone(), Some(*t))
            }
            ExprKind::Column { table, name } => self.column(table.as_ref(), name)?,
            ExprKind::Number { value, decimal } => (
                Expr::Num {
                    value: *value,
                    decimal: *decimal,
                },
                Some(if *decimal { Type::Decimal } else { Type::Int }),
            ),
            ExprKind::Str(s) => (Expr::Str(s.clone()), Some(Type::Text)),
            ExprKind::Date(s) => (Expr::Date(s.clone()), Some(Type::Date)),
            ExprKind::Timestamp(t) => (Expr::Timestamp(*t), Some(Type::Timestamp)),
            ExprKind::TimestampTz(t) => (Expr::TimestampTz(*t), Some(Type::TimestampTz)),
            ExprKind::AtZone { expr, zone } => self.at_zone(expr, zone)?,
            ExprKind::Months(_) => {
                return Err(
                    Diagnostic::new(e.span, "an `interval` can only be used after a date and `+` or `-`")
                        .note("such as `date_trunc('month', today('Asia/Tokyo')) - interval '1 month'`"),
                );
            }
            ExprKind::Today(zone) => (Expr::Today(zone.clone()), Some(Type::Date)),
            ExprKind::StartOfDay { expr, zone } => self.start_of_day(expr, zone, e.span)?,
            ExprKind::Trunc { unit, expr } => self.trunc(expr, *unit)?,
            ExprKind::Extract { part, expr } => self.extract(*part, expr)?,
            ExprKind::Bool(v) => (Expr::Bool(*v), bool_),
            ExprKind::Null => (Expr::Null, None),
            ExprKind::Neg(a) => {
                let (x, t) = self.numeric(a)?;
                (Expr::Neg(b(x)), Some(t))
            }
            ExprKind::Not(a) => (Expr::Not(b(self.boolean(a, "not")?.0)), bool_),
            ExprKind::Binary(op, l, r) if op.is_arith() => {
                if let ExprKind::Months(n) = r.kind {
                    return self.add_months(l, *op, n);
                }
                let (x, t) = self.typed(l)?;
                if t == Type::Date && *op == BinOp::Sub && !matches!(r.kind, ExprKind::Number { .. }) {
                    let (y, u) = self.typed(r)?;
                    if u == Type::Date {
                        return Ok(self.days_between(x, y));
                    }
                }
                if t == Type::Date {
                    return self.add_days(x, *op, l, r);
                }
                let ((x, t), (y, u)) = (self.number(l, x, t)?, self.numeric(r)?);
                let ty = if *op == BinOp::Div {
                    Some(Type::Float)
                } else {
                    unify(Some(t), Some(u)).unwrap()
                };
                (Expr::Bin(*op, b(x), b(y)), ty)
            }
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                let (x, y) = self.comparable(l, r)?;
                (Expr::Bin(*op, b(x), b(y)), bool_)
            }
            ExprKind::Binary(op, l, r) => (
                Expr::Bin(*op, b(self.boolean(l, op.sql())?.0), b(self.boolean(r, op.sql())?.0)),
                bool_,
            ),
            ExprKind::IsNull { expr, negated } => (Expr::IsNull(b(self.typed(expr)?.0), *negated), bool_),
            ExprKind::In { expr, list, negated } => {
                let mut l = vec![];
                for i in list {
                    l.push(self.comparable(expr, i)?.1);
                }
                (Expr::In(b(self.typed(expr)?.0), l, *negated), bool_)
            }
            ExprKind::Like {
                expr,
                pattern,
                pattern_span,
                escape,
                any_case,
                negated,
            } => {
                let like = self.like(expr, (pattern, *pattern_span), *escape, *any_case)?;
                (if *negated { Expr::Not(b(like)) } else { like }, bool_)
            }
            ExprKind::Distinct { a, b, negated } => (self.distinct(a, b, *negated)?, bool_),
            ExprKind::Between { expr, lo, hi, negated } => {
                let (x, l) = self.comparable(expr, lo)?;
                let (_, h) = self.comparable(expr, hi)?;
                (Expr::Between(b(x), b(l), b(h), *negated), bool_)
            }
            ExprKind::Coalesce(l) => {
                let (v, t) = self.unify_all(l.iter())?;
                (Expr::Coalesce(v), t)
            }
            ExprKind::Cast { expr, ty, safe } => self.cast(e.span, expr, *ty, *safe)?,
            ExprKind::Case { whens, else_ } => {
                let conds = whens
                    .iter()
                    .map(|(c, _)| Ok(self.boolean(c, "when")?.0))
                    .collect::<Result<Vec<_>>>()?;
                let (mut v, t) = self.unify_all(whens.iter().map(|(_, x)| x).chain(else_.as_deref()))?;
                let last = if else_.is_some() {
                    v.pop().map(b)
                } else if self.args.is_some() {
                    // The warning about gaps is given only once, at the definition of the function
                    Some(b(Expr::Null))
                } else {
                    None
                };
                (Expr::Case(conds.into_iter().zip(v).collect(), last), t)
            }
            ExprKind::Window(w) => {
                if !self.windows {
                    return Err(
                        Diagnostic::new(e.span, "a function with `over` can only be used in the columns of a SELECT")
                            .note("to filter by the result, calculate it in a WITH first. For a `row_number()` or rank, you can also write `qualify row_number() over (...) = 1`"),
                    );
                }
                let (x, t) = self.window(w)?;
                (x, Some(t))
            }
            ExprKind::Exists(_) | ExprKind::InQuery { .. } => {
                return Err(Diagnostic::new(
                    e.span,
                    "`exists` and `in (select ...)` can only be used in WHERE, joined to other conditions with `and`",
                )
                .note("elsewhere, use a LEFT JOIN with a table that has one row per key, and `is not null`"));
            }
            ExprKind::Agg {
                func,
                distinct,
                arg,
                filter,
            } => {
                if let Some(s) = arg.iter().chain(filter).find_map(|x| find_agg(x)) {
                    return Err(Diagnostic::new(s, "aggregate functions cannot be nested"));
                }
                let (x, ty) = self.aggregate(*func, arg.as_deref(), filter.as_deref())?;
                (Expr::Agg(*func, *distinct, x.map(b)), Some(ty))
            }
            ExprKind::StringAgg(s) => (self.string_agg(s)?, Some(Type::Text)),
        })
    }
}
