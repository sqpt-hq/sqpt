//! Built-in functions that calculate one value from values of the same row.

use super::*;
use crate::eval::{PatternPart, constant, pattern_parts};

/// The most decimal places, and the most digits before the decimal point, that `round` can be asked for
const MAX_PLACES: i64 = 9;

/// What to write instead of functions that people may look for
pub(super) fn instead(name: &str) -> Option<&'static str> {
    Some(match name {
        "concat" => "write `a || b`. Databases disagree about NULL in `concat`",
        "ifnull" | "nvl" | "isnull" => "write `coalesce(a, b)`",
        "if" | "iff" | "iif" => "write `case when condition then a else b end`",
        "mod" => "write `a % b`",
        "substr" | "left" => "write `substring(text, start, length)`",
        "datediff" | "date_diff" => "subtract the dates: `a - b` is the number of days",
        "year" => "write `extract(year from date)`",
        "day" => "write `extract(day from date)`",
        "quarter" => "write `extract(quarter from date)`",
        "month" | "date_part" | "datepart" => "write `extract(month from date)`",
        "dayofweek" | "weekday" => "write `extract(isodow from date)`, which is 1 for Monday",
        "dateadd" | "date_add" => "write `date + 1`, or `interval` for months",
        "now" | "getdate" | "curdate" | "sysdate" => "write `today('Asia/Tokyo')`",
        "ceil" | "ceiling" | "floor" => "only `round` is supported",
        "trunc" | "truncate" => "write `round(number)`, or `date_trunc('month', day)` for a date",
        "date" => "write `cast(value as date)`. For a `timestamptz`, write `cast(value at time zone 'Asia/Tokyo' as date)`",
        "to_date" | "parse_date" | "str_to_date" | "strptime" => "write `cast(value as date)`, for a text such as '2026-01-31'",
        "to_char" | "strftime" | "format_date" | "date_format" => {
            "keep the date, and format it where it is shown. For the start of the month, write `date_trunc('month', day)`"
        }
        "safe_divide" | "div0" | "div0null" => "write `a / nullif(b, 0)`, which is NULL where `b` is 0",
        "countif" | "count_if" => "write `count(*) filter (where condition)`",
        "sumif" | "sum_if" => "write `sum(amount) filter (where condition)`",
        "group_concat" | "listagg" => "write `string_agg(name, ', ' order by name)`",
        "power" | "pow" => "for a square, write `a * a`",
        "concat_ws" => "write `a || ', ' || b`",
        "bool_or" | "logical_or" | "boolor_agg" => "write `max(condition)`. True is larger than false",
        "bool_and" | "logical_and" | "booland_agg" | "every" => "write `min(condition)`. False is smaller than true",
        "any_value" | "arbitrary" => "write `min(value)`, which is the same on each run",
        "first" | "last" | "max_by" | "min_by" | "arg_max" | "arg_min" | "argmax" | "argmin" => {
            "to keep one row for each customer, write `qualify row_number() over (partition by customer_id order by day desc) = 1`"
        }
        _ => return None,
    })
}

fn wrong_type(e: &ast::Expr, name: &str, wants: &str, t: Type) -> Diagnostic {
    Diagnostic::new(e.span, format!("`{name}` needs {wants}, but this is {}", t.name()))
}

impl Scope<'_> {
    /// None if `name` is not a built-in function
    pub(super) fn scalar(&self, span: Span, name: &str, args: &[ast::Expr]) -> Result<Option<(Expr, Option<Type>)>> {
        let count = |min: usize, max: usize, form: &str| {
            if (min..=max).contains(&args.len()) {
                return Ok(());
            }
            Err(Diagnostic::new(span, format!("wrong number of arguments for `{name}`")).note(format!("write `{form}`")))
        };
        let (f, v, t) = match name {
            "nullif" => {
                count(2, 2, "nullif(a, b)")?;
                let ((x, t), (y, u)) = (self.typed(&args[0])?, self.typed(&args[1])?);
                same_kind(&args[0], t, &args[1], u)?;
                let equal = Expr::Bin(BinOp::Eq, Box::new(x.clone()), Box::new(y));
                let e = Expr::Case(vec![(equal, Expr::Null)], Some(Box::new(x)));
                // The first argument is in it twice, so nested calls grow quickly
                check_size(&e, span)?;
                return Ok(Some((e, Some(t))));
            }
            "lower" | "upper" | "trim" | "||" => {
                if name != "||" {
                    count(1, 1, &format!("{name}(text)"))?;
                }
                let mut v = vec![];
                for a in args {
                    let (x, t) = self.typed(a)?;
                    if t != Type::Text {
                        let d = wrong_type(a, name, "a text", t);
                        return Err(match t {
                            Type::Int | Type::Date => d.note("convert it with `cast(... as text)`"),
                            _ => d,
                        });
                    }
                    match x {
                        // One list for `a || b || c`
                        Expr::Func(Func::Concat, inner) if name == "||" => v.extend(inner),
                        x => v.push(x),
                    }
                }
                let f = match name {
                    "lower" => Func::Lower,
                    "upper" => Func::Upper,
                    "trim" => Func::Trim,
                    _ => Func::Concat,
                };
                (f, v, Type::Text)
            }
            "substring" => {
                count(2, 3, "substring(text, start, length)")?;
                let (x, t) = self.typed(&args[0])?;
                if t != Type::Text {
                    return Err(wrong_type(&args[0], name, "a text", t));
                }
                let start = whole(&args[1], 1, i32::MAX as i64, "the start in `substring`")
                    .map_err(|d| d.note("the first character is 1. Databases disagree about other starts"))?;
                let len = args
                    .get(2)
                    .map(|a| whole(a, 0, i32::MAX as i64, "the length in `substring`"))
                    .transpose()?;
                (Func::Substring(start, len), vec![x], Type::Text)
            }
            "round" => {
                count(1, 2, "round(number, 2)")?;
                let (x, t) = self.numeric(&args[0])?;
                let places = args
                    .get(1)
                    .map_or(Ok(0), |a| whole(a, -MAX_PLACES, MAX_PLACES, "the number of decimal places"))?;
                match t {
                    Type::Float => {
                        return Err(
                            Diagnostic::new(args[0].span, "`round` cannot be used for the result of a division or `avg`")
                                .note("databases round floating-point values in different ways: 2.5 becomes 2 or 3")
                                .note("round where the number is shown, or keep the two numbers of the division in columns of their own"),
                        );
                    }
                    Type::Int if places >= 0 => return Ok(Some((x, Some(t)))),
                    Type::Int => {
                        let x = Expr::Cast {
                            x: Box::new(x),
                            from: Type::Int,
                            to: Type::Decimal,
                            strict: Strict(None),
                        };
                        (Func::Round(places), vec![x], Type::Decimal)
                    }
                    _ => (Func::Round(places), vec![x], t),
                }
            }
            "abs" => {
                count(1, 1, "abs(number)")?;
                let (x, t) = self.numeric(&args[0])?;
                (Func::Abs, vec![x], t)
            }
            "greatest" | "least" => {
                count(2, usize::MAX, &format!("{name}(a, b)"))?;
                let (v, t) = self.unify_all(args.iter())?;
                let t = t.ok_or_else(|| null_only(span))?;
                if t == Type::Bool {
                    return Err(Diagnostic::new(span, format!("`{name}` does not support bool"))
                        .note("write `or` for the greatest, and `and` for the least"));
                }
                (if name == "greatest" { Func::Greatest } else { Func::Least }, v, t)
            }
            "%" => {
                let (x, t) = self.typed(&args[0])?;
                if t != Type::Int {
                    return Err(Diagnostic::new(args[0].span, format!("`%` needs an int, but this is {}", t.name())));
                }
                let n = whole(&args[1], i64::MIN, i64::MAX, "the number after `%`")?;
                if n == 0 {
                    return Err(Diagnostic::new(args[1].span, "`%` cannot divide by 0"));
                }
                (Func::Remainder(n), vec![x], Type::Int)
            }
            _ => return Ok(None),
        };
        Ok(Some((folded(Expr::Func(f, v), t), Some(t))))
    }

    pub(super) fn extract(&self, part: Part, e: &ast::Expr) -> Result<(Expr, Option<Type>)> {
        let (x, t) = self.typed(e)?;
        let what = format!("`extract({} from ...)`", part.name());
        match t {
            Type::Timestamp | Type::Date => {}
            Type::TimestampTz => {
                return Err(
                    Diagnostic::new(e.span, format!("{what} needs a date or timestamp, but this is timestamptz"))
                        .note("the result would depend on the time zone of the connection")
                        .note("convert the timestamptz first, such as `ordered_at at time zone 'Asia/Tokyo'`"),
                );
            }
            _ => {
                return Err(Diagnostic::new(
                    e.span,
                    format!("{what} needs a date or timestamp, but this is {}", t.name()),
                ));
            }
        }
        Ok((folded(Expr::Func(Func::Extract(part), vec![x]), Type::Int), Some(Type::Int)))
    }

    /// The number of days from one date to another
    pub(super) fn days_between(&self, x: Expr, y: Expr) -> (Expr, Option<Type>) {
        (folded(Expr::Func(Func::Days, vec![x, y]), Type::Int), Some(Type::Int))
    }
}

impl Scope<'_> {
    /// `text like 'pattern'`, or `ilike` if `any_case` is true
    pub(super) fn like(&self, e: &ast::Expr, (pattern, span): (&str, Span), escape: Option<char>, any_case: bool) -> Result<Expr> {
        let name = if any_case { "ilike" } else { "like" };
        let (mut x, t) = self.typed(e)?;
        if t != Type::Text {
            return Err(wrong_type(e, name, "a text", t));
        }
        if escape.is_none() && pattern.contains('\\') {
            return Err(
                Diagnostic::new(span, format!("a pattern for `{name}` cannot contain `\\` without `escape`"))
                    .note("PostgreSQL treats it as a special character, and DuckDB as an ordinary one")
                    .note("to look for `%` or `_`, write `like '100!%' escape '!'`")
                    .note("to look for `\\`, add `escape '!'`"),
            );
        }
        let mut pattern = Expr::Str(pattern.into());
        if any_case {
            // Only ASCII letters have the same lower case in all databases
            let lower = |x| folded(Expr::Func(Func::Lower, vec![x]), Type::Text);
            (x, pattern) = (lower(x), lower(pattern));
        }
        let Expr::Str(form) = &pattern else {
            return Err(Diagnostic::new(span, "a pattern for `ilike` can only have letters from a to z")
                .note("databases have different rules for the upper and lower case of other letters. Use `like` for them"));
        };
        let Some(parts) = pattern_parts(form, escape) else {
            let c = escape.unwrap_or_default();
            return Err(Diagnostic::new(
                span,
                format!("in this pattern, `{c}` must be followed by `%`, `_` or `{c}`"),
            ));
        };
        // Without `%` and `_`, it is an ordinary comparison, which the proofs know more about
        let exact: Option<String> = parts
            .iter()
            .map(|p| if let PatternPart::Char(c) = p { Some(*c) } else { None })
            .collect();
        if let Some(s) = exact {
            return Ok(Expr::Bin(BinOp::Eq, Box::new(x), Box::new(Expr::Str(s))));
        }
        Ok(folded(Expr::Func(Func::Like(escape), vec![x, pattern]), Type::Bool))
    }
}

/// A function of constants is a constant too
fn folded(e: Expr, t: Type) -> Expr {
    let Expr::Func(_, v) = &e else { return e };
    if v.iter().all(Expr::is_const) {
        return constant(&e, t).unwrap_or(e);
    }
    e
}

/// A whole number that is written as a constant
fn whole(e: &ast::Expr, min: i64, max: i64, what: &str) -> Result<i64> {
    if let ExprKind::Number { value, decimal: false } = &e.kind
        && let Ok(n) = value.to_string().parse::<i64>()
        && (min..=max).contains(&n)
    {
        return Ok(n);
    }
    let range = match (min, max) {
        (i64::MIN, _) => String::new(),
        (_, m) if m == i32::MAX as i64 => format!(" of {min} or more"),
        _ => format!(" from {min} to {max}"),
    };
    Err(Diagnostic::new(
        e.span,
        format!("{what} must be a whole number{range}, written as a constant"),
    ))
}
