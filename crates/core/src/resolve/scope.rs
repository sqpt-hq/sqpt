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
        ExprKind::Agg { .. } => Some(e.span),
        _ => e.children().into_iter().find_map(find_agg),
    }
}

pub(super) fn has_agg(e: &ast::Expr) -> bool {
    find_agg(e).is_some()
}

pub(super) fn no_agg(e: &ast::Expr, place: &str) -> Result<()> {
    match find_agg(e) {
        Some(s) => Err(Diagnostic::new(s, format!("aggregate functions cannot be used in {place}"))),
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

    pub(super) fn row_number(&self, partition: &[ast::Expr], order: &[ast::OrderKey]) -> Result<Expr> {
        let key = |e: &ast::Expr, place: &str| {
            no_agg(e, place)?;
            let (x, t) = self.typed(e)?;
            if x.columns().is_empty() {
                return Err(Diagnostic::new(e.span, format!("{place} cannot contain a constant")));
            }
            Ok((x, t))
        };
        let mut parts = vec![];
        for e in partition {
            let (x, t) = key(e, "PARTITION BY")?;
            if t == Type::Float {
                return Err(Diagnostic::new(e.span, "PARTITION BY cannot contain a floating-point value")
                    .note("because of rounding errors, results of division and avg that should be equal can differ"));
            }
            parts.push(x);
        }
        let mut keys = vec![];
        for o in order {
            keys.push(Order {
                expr: key(&o.expr, "ORDER BY")?.0,
                desc: o.desc,
                nulls_first: o.nulls_first,
            });
        }
        Ok(Expr::RowNumber {
            partition: parts,
            order: keys,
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
            let known = BUILT_IN.into_iter().chain(known);
            let e = Diagnostic::new(name.span, format!("there is no function `{}`", name.name));
            return Err(match scalar::instead(&name.name) {
                Some(hint) => e.note(hint),
                None => e.note(format!("available functions: {}", known.collect::<Vec<_>>().join(", "))),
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
            .filter(|at| table.is_some() || !self.merged.contains(at))
            .collect();
        Ok(match hits[..] {
            [(i, j)] => (Expr::Col(i, j), Some(self.tables[i].1[j].ty)),
            [] => {
                if let Some(t) = table
                    && !self.tables.iter().any(|(a, _)| *a == t.name)
                {
                    return Err(Diagnostic::new(t.span, format!("table `{}` cannot be used here", t.name)));
                }
                let known: Vec<_> = self
                    .tables
                    .iter()
                    .filter(|(a, _)| table.is_none_or(|t| t.name == *a))
                    .flat_map(|(_, c)| c.iter().map(|c| c.name.as_str()))
                    .collect();
                return Err(Diagnostic::new(name.span, format!("there is no column `{}`", name.name))
                    .note(format!("available columns: {}", known.join(", "))));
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
            ExprKind::RowNumber { .. } => {
                return Err(Diagnostic::new(
                    e.span,
                    "`row_number()` can only be a column of a SELECT, in the form `row_number() over (...) as name`",
                )
                .note("to filter by the number, add it in a WITH and then use `where name = 1` in the next SELECT"));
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
                // Aggregates leave out NULL, so `sum(x) filter (where c)` is `sum(case when c then x else null end)`
                let filter = filter.as_ref().map(|c| self.boolean(c, "FILTER")).transpose()?;
                let kept = |x: Expr| match &filter {
                    Some((c, _)) => Expr::Case(vec![(c.clone(), x)], Some(b(Expr::Null))),
                    None => x,
                };
                let Some(a) = arg else {
                    let one = Expr::Num {
                        value: sqpt_syntax::Dec::ONE,
                        decimal: false,
                    };
                    let rows = filter.is_some().then(|| b(kept(one)));
                    return Ok((Expr::Agg(*func, false, rows), Some(Type::Int)));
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
                (Expr::Agg(*func, *distinct, Some(b(kept(x)))), Some(ty))
            }
        })
    }
}
