//! Writes plain SQL. `Dialect` handles the differences between dialects.

mod tests;
mod text;

pub use tests::{ClaimTest, SourceTest};

use crate::NAME;
use crate::dialect::{Dialect, DuckDb};
use crate::digits::{self, Digits};
use crate::eval::{Value, convert_constant};
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, Frame, JoinKind, SetOp, Type};
use sqpt_syntax::time::format_timestamp;
use sqpt_syntax::{Dec, Span};

/// Turns expressions into SQL
struct Printer<'a> {
    d: &'a dyn Dialect,
    /// How to write a column
    col: &'a dyn Fn(usize, usize) -> String,
    ty: &'a dyn Fn(usize, usize) -> Type,
    digits: &'a dyn Fn(usize, usize) -> Digits,
    /// The name of an expression that was already calculated
    named: &'a dyn Fn(&Expr) -> Option<String>,
    /// Whether to write expressions as in a `.sqpt` file, for messages
    language: bool,
}

/// The arguments, if a `case` means the same as `nullif`
fn nullif<'e>(whens: &'e [(Expr, Expr)], els: Option<&Expr>) -> Option<(&'e Expr, &'e Expr)> {
    match whens {
        [(Expr::Bin(BinOp::Eq, a, b), Expr::Null)] if els == Some(&**a) => Some((a, b)),
        _ => None,
    }
}

/// `like` and `is distinct from`, which bind more than `and` and `or`
fn is_test(e: &Expr) -> bool {
    let e = if let Expr::Not(x) = e { x } else { e };
    matches!(e, Expr::Func(Func::Like(_), _)) || sides_of_same(e).is_some()
}

/// Whether a calculated key of `group by` is used in `having` or inside another expression, such as `f(a) + 1` with `group by f(a)`
fn uses_keys(q: &Query) -> bool {
    let key = |e: &Expr| !matches!(e, Expr::Col(..)) && q.group_by.contains(e);
    fn inside(e: &Expr, key: &dyn Fn(&Expr) -> bool) -> bool {
        e.children().into_iter().any(|c| key(c) || inside(c, key))
    }
    let in_items = q.items.iter().any(|e| !key(e) && inside(e, &key));
    let Some(h) = &q.having else { return in_items };
    // With any `having`, BigQuery does not find a key that is in two columns
    let twice = q.items.iter().enumerate().any(|(i, e)| key(e) && q.items[..i].contains(e));
    in_items || twice || key(h) || inside(h, &key)
}

/// Converts one of several values that are combined, if decimal places could be lost
fn converted(d: &dyn Dialect, e: &Expr, sql: String, places: Option<u32>) -> String {
    // There is always room for 20 digits before the decimal point, so shorter constants are not converted
    let short = e.is_const() && sql.len() <= 20;
    match places.and_then(|n| d.wide_decimal(n)) {
        Some(ty) if *e != Expr::Null && !short => format!("cast({sql} as {ty})"),
        _ => sql,
    }
}

impl Printer<'_> {
    fn places(&self, e: &Expr) -> Option<u32> {
        if self.language {
            None
        } else {
            digits::common_places(e, self.digits)
        }
    }

    /// The values that `e` combines into one type
    fn values(&self, e: &Expr, l: &[Expr]) -> String {
        let places = self.places(e);
        l.iter()
            .map(|x| converted(self.d, x, self.expr(x), places))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn func(&self, f: &Func, l: &[Expr]) -> String {
        let all = |op: &str| l.iter().map(|x| self.sub(x)).collect::<Vec<_>>().join(op);
        let list = self.list(l);
        match f {
            Func::Lower => format!("lower({list})"),
            Func::Upper => format!("upper({list})"),
            // In DuckDB, `trim` with one argument also removes other white space
            Func::Trim if !self.language => format!("trim(both ' ' from {list})"),
            Func::Trim => format!("trim({list})"),
            Func::Concat => all(" || "),
            Func::Substring(start, None) => format!("substring({list}, {start})"),
            Func::Substring(start, Some(len)) => format!("substring({list}, {start}, {len})"),
            Func::Round(places) if self.language => format!("round({list}, {places})"),
            Func::Round(places) => self.d.round(&list, *places),
            Func::Abs => format!("abs({list})"),
            Func::Greatest | Func::Least => unreachable!("see `values`"),
            Func::Remainder(n) if *n < 0 => format!("{} % ({n})", self.sub(&l[0])),
            Func::Remainder(n) => format!("{} % {n}", self.sub(&l[0])),
            Func::Extract(part) if self.language => format!("extract({} from {list})", part.name()),
            // A decimal in PostgreSQL
            Func::Extract(part) => format!("cast(extract({} from {list}) as bigint)", part.name()),
            Func::Days => all(" - "),
            Func::Like(_) => self.like(l, *f, false),
        }
    }

    /// The name of the function in this dialect
    fn aggregate(&self, f: AggFunc, of: &Expr) -> &'static str {
        let is_bool = || of.ty(&self.ty) == Some(Type::Bool);
        match (f, self.d.bool_min_max()) {
            (AggFunc::Min, Some((min, _))) if is_bool() => min,
            (AggFunc::Max, Some((_, max))) if is_bool() => max,
            _ => f.name(),
        }
    }

    /// The argument of an aggregate function
    fn aggregated(&self, f: AggFunc, x: &Expr) -> String {
        let sql = self.expr(x);
        match self.d.wide_average() {
            Some(t) if f == AggFunc::Avg && x.ty(&self.ty) == Some(Type::Decimal) => format!("cast({sql} as {t})"),
            _ => sql,
        }
    }

    /// Converts the result of `avg` to floating point
    fn average(&self, sql: String) -> String {
        match self.d.float_type() {
            Some(t) => format!("cast({sql} as {t})"),
            None => sql,
        }
    }

    /// `aggregate` is whether the order belongs to an aggregate function, such as `sum(x) over (order by y)`
    fn order(&self, l: &[Order], aggregate: bool) -> String {
        // The position of NULLs differs between dialects, so always write it
        let key = |o: &Order| {
            let (desc, nulls) = (if o.desc { " desc" } else { "" }, if o.nulls_first { "first" } else { "last" });
            let x = self.expr(&o.expr);
            // NULLs are the smallest values there
            if aggregate && !self.d.places_nulls_in_aggregates() && o.nulls_first == o.desc {
                return format!("{} is null{desc}, {x}{desc}", self.sub(&o.expr));
            }
            format!("{x}{desc} nulls {nulls}")
        };
        l.iter().map(key).collect::<Vec<_>>().join(", ")
    }

    fn string_agg(&self, s: &StringAgg) -> String {
        let (x, separator) = (self.expr(&s.x), self.d.string(&s.separator));
        if s.distinct {
            let desc = if s.order[0].desc { " desc" } else { "" };
            return self.d.string_agg(&format!("distinct {x}"), &separator, &format!("{x}{desc}"));
        }
        self.d.string_agg(&x, &separator, &self.order(&s.order, true))
    }

    fn window(&self, w: &Window) -> String {
        let call = match &w.func {
            WindowFunc::RowNumber => "row_number()".into(),
            WindowFunc::Rank { dense: false } => "rank()".into(),
            WindowFunc::Rank { dense: true } => "dense_rank()".into(),
            WindowFunc::Agg(_, None) => "count(*)".into(),
            WindowFunc::Agg(f, Some(x)) => format!("{}({})", self.aggregate(*f, x), self.aggregated(*f, x)),
            WindowFunc::Shift { x, by, default } => {
                let name = if *by < 0 { "lag" } else { "lead" };
                let rest = match default {
                    Some(d) => format!(", {}, {}", by.abs(), self.expr(d)),
                    None if by.abs() == 1 => String::new(),
                    None => format!(", {}", by.abs()),
                };
                format!("{name}({}{rest})", self.expr(x))
            }
        };
        let mut over = vec![];
        if !w.partition.is_empty() {
            over.push(format!("partition by {}", self.list(&w.partition)));
        }
        if !w.order.is_empty() {
            over.push(format!(
                "order by {}",
                self.order(&w.order, matches!(w.func, WindowFunc::Agg(..)) && w.frame.is_none())
            ));
        }
        if let Some(Frame { from, to }) = w.frame {
            let bound = |n: Option<i64>, unlimited: &str| match n {
                None => format!("unbounded {unlimited}"),
                Some(0) => "current row".into(),
                Some(n) if n < 0 => format!("{} preceding", -n),
                Some(n) => format!("{n} following"),
            };
            over.push(format!("rows between {} and {}", bound(from, "preceding"), bound(to, "following")));
        }
        let sql = format!("{call} over ({})", over.join(" "));
        if matches!(w.func, WindowFunc::Agg(AggFunc::Avg, _)) {
            self.average(sql)
        } else {
            sql
        }
    }

    fn like(&self, l: &[Expr], f: Func, negated: bool) -> String {
        let not = if negated { "not " } else { "" };
        let escape = if let Func::Like(Some(c)) = f {
            format!(" escape '{c}'")
        } else {
            String::new()
        };
        format!("{} {not}like {}{escape}", self.sub(&l[0]), self.expr(&l[1]))
    }

    fn number(&self, value: Dec, decimal: bool) -> String {
        if decimal || !value.is_int() {
            self.d.decimal(value)
        } else {
            value.to_string()
        }
    }

    /// Adds parentheses if necessary
    fn sub(&self, x: &Expr) -> String {
        if let Some(name) = (self.named)(x) {
            return name;
        }
        let bare = match x {
            Expr::Num { value, .. } => !value.is_negative(),
            Expr::Bin(BinOp::Div, ..) | Expr::Neg(_) | Expr::Not(_) | Expr::Bin(..) => false,
            Expr::IsNull(..) | Expr::In(..) | Expr::Between(..) | Expr::AtZone(..) | Expr::FromUtc(_) => false,
            Expr::AddDays(..) | Expr::Func(Func::Concat | Func::Remainder(_) | Func::Days | Func::Like(_), _) => false,
            Expr::AddMonths(..) => !self.language,
            Expr::StartOfDay(..) => self.language,
            _ => true,
        };
        if bare { self.expr(x) } else { format!("({})", self.expr(x)) }
    }

    fn list(&self, l: &[Expr]) -> String {
        l.iter().map(|x| self.expr(x)).collect::<Vec<_>>().join(", ")
    }

    fn expr(&self, e: &Expr) -> String {
        if let Some(name) = (self.named)(e) {
            return name;
        }
        let not = |n: bool| if n { "not " } else { "" };
        match e {
            Expr::Col(t, c) => (self.col)(*t, *c),
            Expr::Num { value, decimal } => self.number(*value, *decimal),
            Expr::Str(s) => self.d.string(s),
            Expr::Date(d) => format!("date '{d}'"),
            Expr::Timestamp(t) => format!("timestamp '{}'", format_timestamp(*t)),
            Expr::TimestampTz(t) => format!("timestamptz '{}+00:00'", format_timestamp(*t)),
            Expr::Today(zone) if self.language => format!("today('{zone}')"),
            Expr::Today(zone) => format!("cast((now() at time zone '{zone}') as date)"),
            Expr::AddDays(x, n) => format!("{} {} {}", self.sub(x), if *n < 0 { "-" } else { "+" }, n.abs()),
            Expr::AddMonths(x, n) => {
                let sign = if *n < 0 { "-" } else { "+" };
                let (count, unit) = if n % 12 == 0 { (n.abs() / 12, "year") } else { (n.abs(), "month") };
                let s = if count == 1 { "" } else { "s" };
                let sum = format!("{} {sign} interval '{count} {unit}{s}'", self.sub(x));
                // The databases turn the date into a timestamp
                if self.language { sum } else { format!("cast({sum} as date)") }
            }
            Expr::StartOfDay(x, zone) if self.language => format!("start_of_day({}, '{zone}')", self.expr(x)),
            Expr::StartOfDay(x, zone) => format!("cast({} as timestamp) at time zone '{zone}'", self.expr(x)),
            Expr::FromUtc(x) => format!("{} at time zone 'UTC'", self.sub(x)),
            // DuckDB turns a date into a timestamp, and PostgreSQL into a timestamptz that depends on the connection
            Expr::Trunc(unit, x) if !self.language && x.ty(&self.ty) == Some(Type::Date) => {
                format!("cast(date_trunc('{}', cast({} as timestamp)) as date)", unit.name(), self.expr(x))
            }
            Expr::Trunc(unit, x) => format!("date_trunc('{}', {})", unit.name(), self.expr(x)),
            Expr::AtZone(x, zone) => format!("{} at time zone '{zone}'", self.sub(x)),
            Expr::Bool(b) => b.to_string(),
            Expr::Null => "null".into(),
            Expr::Neg(x) => format!("-{}", self.sub(x)),
            e if let Some((a, b)) = sides_of_same(e) => format!("{} is not distinct from {}", self.sub(a), self.sub(b)),
            Expr::Not(x) if let Some((a, b)) = sides_of_same(x) => format!("{} is distinct from {}", self.sub(a), self.sub(b)),
            Expr::Not(x) if let Expr::Func(f @ Func::Like(_), l) = &**x => self.like(l, *f, true),
            Expr::Not(x) => format!("not {}", self.sub(x)),
            Expr::Bin(BinOp::Div, a, b) if self.d.float_type().is_some() => {
                let f = self.d.float_type().unwrap();
                format!("cast({} as {f}) / cast({} as {f})", self.expr(a), self.expr(b))
            }
            Expr::Bin(op, a, b) => {
                // No parentheses for the left side of the same and / or, or for comparisons inside and / or
                let logical = !op.is_arith() && !op.is_comparison();
                let side = |x: &Expr, left: bool| match x {
                    e if logical && is_test(e) => self.expr(x),
                    e if sides_of_same(e).is_some() => self.sub(x),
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
            Expr::Cast { x, from, to, strict } if self.language => {
                // A conversion that cannot fail is shown as `cast`, whichever was written
                let name = if *from == Type::Text && strict.0.is_none() {
                    "try_cast"
                } else {
                    "cast"
                };
                format!("{name}({} as {})", self.expr(x), to.name())
            }
            // PostgreSQL converts a constant when it reads the SQL, so a constant that cannot be converted would be an error
            Expr::Cast { x, to, .. } if x.is_const() => match convert_constant(x, *to) {
                Some(v) => self.expr(&v),
                None => format!("cast(null as {})", self.d.cast_type(*to)),
            },
            Expr::Cast { x, from, to, .. } => self.d.cast(&self.sub(x), *from, *to),
            // Some dialects do not accept coalesce with one argument
            Expr::Coalesce(l) if l.len() == 1 => format!("({})", self.expr(&l[0])),
            Expr::Coalesce(l) => format!("coalesce({})", self.values(e, l)),
            Expr::Func(Func::Greatest, l) => format!("greatest({})", self.values(e, l)),
            Expr::Func(Func::Least, l) => format!("least({})", self.values(e, l)),
            Expr::Func(f, l) => self.func(f, l),
            Expr::Case(w, els) if let Some((x, y)) = nullif(w, els.as_deref()) => {
                format!("nullif({}, {})", self.expr(x), self.expr(y))
            }
            Expr::Case(w, els) => {
                let places = self.places(e);
                let value = |x: &Expr| converted(self.d, x, self.expr(x), places);
                let mut s = "case".to_string();
                for (c, v) in w {
                    s += &format!(" when {} then {}", self.expr(c), value(v));
                }
                if let Some(x) = els {
                    s += &format!(" else {}", value(x));
                }
                s + " end"
            }
            Expr::Window(w) => self.window(w),
            Expr::StringAgg(s) => self.string_agg(s),
            Expr::Agg(_, _, None) => "count(*)".into(),
            Expr::Agg(f, distinct, Some(a)) => {
                let name = self.aggregate(*f, a);
                // distinct does not change min / max, so leave it out
                let distinct = if *distinct && !matches!(f, AggFunc::Min | AggFunc::Max) {
                    "distinct "
                } else {
                    ""
                };
                let s = format!("{name}({distinct}{})", self.aggregated(*f, a));
                if *f == AggFunc::Avg { self.average(s) } else { s }
            }
        }
    }
}

/// Creates SQL for one dialect and one destination
#[derive(Clone, Copy)]
pub struct Emitter<'a> {
    pub p: &'a Program,
    pub d: &'a dyn Dialect,
    /// Where to create the views. None means the default schema of the connection
    pub schema: Option<&'a str>,
}

impl Emitter<'_> {
    fn ident(&self, name: &str) -> String {
        self.d.ident(name)
    }

    fn query_expr(&self, q: &Query, e: &Expr) -> String {
        self.query_expr_with(q, e, &|_| None)
    }

    fn query_expr_with(&self, q: &Query, e: &Expr, named: &dyn Fn(&Expr) -> Option<String>) -> String {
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
            digits: &|t, c| self.p.digits[q.tables[t].rel][c],
            named,
            language: false,
        }
        .expr(e)
    }

    /// A condition on one row of a table
    fn row_expr(&self, r: RelId, e: &Expr) -> String {
        let cols = &self.p.rels[r].cols;
        Printer {
            d: self.d,
            col: &|_, c| self.ident(&cols[c].name),
            ty: &|_, c| cols[c].ty,
            digits: &|_, c| self.p.digits[r][c],
            named: &|_| None,
            language: false,
        }
        .expr(e)
    }

    /// The name used in SQL (the table in the database for a source, its own name for the others)
    pub fn physical(&self, r: RelId) -> String {
        match &self.p.rels[r].kind {
            RelKind::Source { table, csv: None, .. } => table.iter().map(|p| self.ident(p)).collect::<Vec<_>>().join("."),
            RelKind::Part { .. } => unreachable!("nothing refers to one of several SELECTs"),
            RelKind::Cte { .. } => self.ident(&self.p.rels[r].name),
            RelKind::Model { .. } | RelKind::Source { .. } => {
                let schema: String = self.schema.iter().flat_map(|s| s.split('.')).map(|s| self.ident(s) + ".").collect();
                schema + &self.ident(&self.p.rels[r].sql_name())
            }
        }
    }

    pub fn select_sql(&self, r: RelId) -> String {
        let rel = &self.p.rels[r];
        if let Some(written) = rel.full_join() {
            return self.query_sql(written, &rel.cols, &[]);
        }
        if let Some((parts, op)) = rel.parts() {
            let word = if op == SetOp::UnionAll { "union all" } else { self.d.set_op(op) };
            let places: Vec<_> = (0..rel.cols.len()).map(|c| digits::union_places(self.p, parts, c)).collect();
            let part = |x: &RelId| {
                let part = &self.p.rels[*x];
                self.query_sql(part.query().expect("a SELECT"), &part.cols, &places)
            };
            let parts: Vec<_> = parts.iter().map(part).collect();
            return parts.join(&format!("\n{word}\n"));
        }
        self.query_sql(rel.query().expect("a source has no SELECT"), &rel.cols, &[])
    }

    /// `places` has the decimal places that the values of each column must be converted to, if any
    fn query_sql(&self, q: &Query, cols: &[Col], places: &[Option<u32>]) -> String {
        // Calculate the keys of `group by` first if the dialect cannot find them inside other expressions
        let first = !self.d.finds_keys_in_expressions() && uses_keys(q);
        let mut keys = "group_keys".to_string();
        while q.tables.iter().any(|t| t.alias.eq_ignore_ascii_case(&keys)) {
            keys += "_";
        }
        let named = |e: &Expr| {
            let n = q.group_by.iter().position(|k| first && k == e && !matches!(k, Expr::Col(..)))?;
            Some(format!("{keys}.key_{}", n + 1))
        };
        let grouped = |e: &Expr| self.query_expr_with(q, e, &named);
        let items: Vec<_> = q
            .items
            .iter()
            .zip(cols)
            .zip(places.iter().chain(std::iter::repeat(&None)))
            .map(|((e, c), places)| {
                let value = if *e == Expr::Null {
                    self.d.null(c.ty)
                } else {
                    converted(self.d, e, grouped(e), *places)
                };
                format!("  {value} as {}", self.ident(&c.name))
            })
            .collect();
        let distinct = if q.distinct { " distinct" } else { "" };
        // Without QUALIFY in the dialect, an outer SELECT filters by the number
        let numbered = q.kept_number().filter(|_| !self.d.has_qualify()).map(|(number, _)| {
            let mut name = "row_number".to_string();
            while cols.iter().any(|c| c.name == name) {
                name += "_";
            }
            (grouped(number), self.ident(&name))
        });
        let mut s = match &numbered {
            Some((number, name)) => format!("select\n{},\n  {number} as {name}", items.join(",\n")),
            None => format!("select{distinct}\n{}", items.join(",\n")),
        };
        for t in q.tables.iter().filter(|t| !t.is_test()) {
            let kw = match t.join {
                None => "from",
                Some(JoinKind::Inner) => "join",
                Some(JoinKind::Left) => "left join",
                Some(JoinKind::Full) => "full join",
                Some(JoinKind::Cross) => "cross join",
                Some(JoinKind::Exists | JoinKind::NotExists) => unreachable!("left out above"),
            };
            s += &format!("\n{kw} {} as {}", self.physical(t.rel), self.ident(&t.alias));
            if let Some(on) = &t.on {
                s += &format!(" on {}", self.query_expr(q, on));
            }
        }
        if first {
            let keys_sql = q.group_by.iter().enumerate().filter(|(_, k)| !matches!(k, Expr::Col(..)));
            let keys_sql: Vec<_> = keys_sql
                .map(|(n, k)| format!("{} as key_{}", self.query_expr(q, k), n + 1))
                .collect();
            s += &format!("\ncross join unnest([struct({})]) as {keys}", keys_sql.join(", "));
        }
        let tests: Vec<_> = q.tables.iter().filter(|t| t.is_test()).map(|t| self.test_sql(q, t)).collect();
        let own = q.where_.as_ref().map(|w| match w {
            Expr::Bin(BinOp::Or, ..) if !tests.is_empty() => format!("({})", self.query_expr(q, w)),
            _ => self.query_expr(q, w),
        });
        let conditions: Vec<_> = own.into_iter().chain(tests).collect();
        if !conditions.is_empty() {
            s += &format!("\nwhere {}", conditions.join("\n  and "));
        }
        if !q.group_by.is_empty() {
            let keys: Vec<_> = q.group_by.iter().map(grouped).collect();
            s += &format!("\ngroup by {}", keys.join(", "));
        }
        if let Some(h) = &q.having {
            s += &format!("\nhaving {}", grouped(h));
        }
        match (&q.qualify, numbered) {
            (Some(Expr::Bin(op, _, n)), Some((_, name))) => {
                let names: Vec<_> = cols.iter().map(|c| format!("  {}", self.ident(&c.name))).collect();
                format!(
                    "select{distinct}\n{}\nfrom (\n  {}\n) as numbered\nwhere {name} {} {}",
                    names.join(",\n"),
                    s.replace('\n', "\n  "),
                    op.sql(),
                    self.query_expr(q, n)
                )
            }
            (Some(e), _) => s + &format!("\nqualify {}", grouped(e)),
            _ => s,
        }
    }

    /// An `exists` or `in`. sqpt has proven that `not in` means the same as `not exists` here
    fn test_sql(&self, q: &Query, t: &Table) -> String {
        let not = if t.join == Some(JoinKind::NotExists) { "not " } else { "" };
        let on =
            t.on.as_ref()
                .map_or(String::new(), |on| format!(" where {}", self.query_expr(q, on)));
        format!(
            "{not}exists (select 1 from {} as {}{on})",
            self.physical(t.rel),
            self.ident(&t.alias)
        )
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

    /// A SELECT statement with the values of a file
    fn file_sql(&self, r: RelId, file: &CsvFile) -> String {
        let rel = &self.p.rels[r];
        let RelKind::Source { digits, .. } = &rel.kind else {
            unreachable!("only sources have files")
        };
        let columns: Vec<_> = rel
            .cols
            .iter()
            .zip(digits)
            .map(|(c, digits)| (self.ident(&c.name), self.d.column_type(c.ty, *digits)))
            .collect();
        let items = |value: &dyn Fn(&str) -> String| {
            let items = columns
                .iter()
                .map(|(name, ty)| format!("  cast({} as {ty}) as {name}", value(name)));
            items.collect::<Vec<_>>().join(",\n")
        };
        // No column of a file can hide it
        let mut name = "sqpt_file".to_string();
        while rel.cols.iter().any(|c| c.name == name) {
            name += "_";
        }
        if file.rows.is_empty() {
            return format!(
                "select\n{}\nfrom (select 1 as one) as {name}\nwhere 1 = 0",
                items(&|_| "null".to_string())
            );
        }
        let value = |first: bool, c: usize, v: &Value| match v {
            // Gives the column its type even if it has no other value
            Value::Null if first => format!("cast(null as {})", columns[c].1),
            Value::Null => "null".into(),
            Value::Num(n) if rel.cols[c].ty == Type::Decimal => self.d.decimal(*n),
            Value::Num(n) => n.to_string(),
            Value::Text(s) => self.d.text_value(s),
            Value::Date(s) => format!("date '{s}'"),
            Value::Bool(b) => b.to_string(),
            Value::Float(_) | Value::Timestamp(_) | Value::TimestampTz(_) => unreachable!("not in a file"),
        };
        let row = |(i, row): (usize, &Vec<Value>)| {
            let values = row.iter().enumerate().map(|(c, v)| value(i == 0, c, v));
            values.collect::<Vec<_>>().join(", ")
        };
        let rows: Vec<String> = file.rows.iter().enumerate().map(row).collect();
        let items = items(&|name| name.to_string());
        format!("select\n{items}\nfrom {}", self.d.values(&columns, &rows, &name))
    }

    /// The start of a statement that can read these files without their tables. Use it with an `Emitter` without a schema
    pub fn with_files(&self, rels: &[RelId]) -> String {
        let files = rels.iter().filter_map(|r| Some((*r, self.p.rels[*r].csv()?)));
        let parts: Vec<_> = files
            .map(|(r, f)| format!("{} as (\n{}\n)", self.physical(r), self.file_sql(r, f)))
            .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("with {}\n", parts.join(",\n"))
        }
    }

    /// The SELECT statement of a model, or of a source with a file
    pub fn model_sql(&self, r: RelId) -> String {
        if let Some(f) = self.p.rels[r].csv() {
            return self.file_sql(r, f);
        }
        let RelKind::Model { ctes, .. } = &self.p.rels[r].kind else {
            panic!("not a model")
        };
        format!("{}{}", self.with_sql(ctes), self.select_sql(r))
    }

    /// In a project, a comment with the file of a source or model. It is inside the statement, because some databases remove the comments
    /// around it
    fn origin(&self, r: RelId) -> String {
        match self.p.files.get(self.p.rels[r].span.file) {
            Some(f) => format!("-- {NAME}: {}\n", f.replace(['\n', '\r'], " ")),
            None => String::new(),
        }
    }

    /// SQL that calculates a model without the views and tables of its upstream models
    pub fn calculation_sql(&self, r: RelId) -> String {
        let sql = Emitter { schema: None, ..*self };
        let models: Vec<_> = self
            .p
            .upstream(r)
            .into_iter()
            .filter(|x| self.p.rels[*x].is_created())
            .map(|x| format!("{} as (\n{}\n)", sql.physical(x), sql.model_sql(x)))
            .collect();
        format!("{}with {}\nselect * from {}", self.origin(r), models.join(",\n"), sql.physical(r))
    }

    /// SQL that creates the view or table, with the contracts as comments
    pub fn create_sql(&self, r: RelId) -> String {
        let rel = &self.p.rels[r];
        let mut s = String::new();
        for c in &rel.claims {
            s += &format!("-- {}\n", self.p.claim_text(r, c));
        }
        let (name, select) = (self.physical(r), self.origin(r) + &self.model_sql(r));
        if rel.is_created_as_table() {
            return s + &self.d.create_table(&name, &select);
        }
        s + &format!("create or replace view {name} as\n{select};\n")
    }
}

/// The first line of generated files. Only files with this line may be deleted.
pub fn header() -> String {
    format!("-- generated by {NAME}; do not edit")
}
