//! Finds what a dialect cannot express with the same meaning, and results that it may change.

use super::*;
use crate::digits;

/// Whether this dialect can express SQL with the same meaning as the proofs
pub fn check(p: &Program, d: &dyn Dialect, schema: Option<&str>) -> Vec<Diagnostic> {
    let mut errors = vec![];
    let too_many_places = |rel: &Rel, what: String| {
        Diagnostic::new(
            rel.span,
            format!("`{}`, {what}: the values can have too many decimal places for {} to combine them", rel.name, d.name()),
        )
        .note("round them first, such as `round(price * rate, 4)`")
        .note("or declare the digits of the columns in the source, such as `price decimal(12, 2)`. Without them, a column can have 9 decimal places")
    };
    let target = schema.or(d.default_schema());
    let split = p.parts_of_full_joins();
    for (_, rel) in p.rels.iter().enumerate().filter(|(r, _)| !split.contains(r)) {
        let mut exprs: Vec<&Expr> = vec![];
        for c in &rel.claims {
            for e in &c.kind.conditions() {
                errors.extend(problems(e, d).into_iter().map(|m| Diagnostic::new(c.span, m)));
            }
        }
        if matches!(rel.kind, RelKind::Model { .. }) && rel.sql_name().len() > d.max_name() {
            errors.push(Diagnostic::new(
                rel.span,
                format!(
                    "model `{}`: {} names can have at most {} bytes",
                    rel.sql_name(),
                    d.name(),
                    d.max_name()
                ),
            ));
        }
        if rel.full_join().is_none()
            && let Some((parts, op)) = rel.parts()
            && d.wide_decimal(0).is_some()
            && let Some(c) = digits::union_has_too_many(p, parts)
        {
            errors.push(too_many_places(
                rel,
                format!("column `{}` of the `{}`", rel.cols[c].name, op.name()),
            ));
        }
        match &rel.kind {
            RelKind::Source { table, checks, .. } => {
                for c in rel.cols.iter().filter(|c| !d.supports(c.ty)) {
                    let m = format!("column `{}` of source `{}`: {}", c.name, rel.name, type_error(d, c.ty));
                    errors.push(Diagnostic::new(rel.span, m));
                }
                for m in checks.iter().flat_map(|e| problems(e, d)) {
                    errors.push(Diagnostic::new(rel.span, format!("check of source `{}`: {m}", rel.name)));
                }
                if d.requires_schema() && table.len() < 2 {
                    errors.push(
                        Diagnostic::new(
                            rel.span,
                            format!("{} needs a dataset name for the table of source `{}`", d.name(), rel.name),
                        )
                        .note("write `source name from dataset.table (...)`"),
                    );
                }
                let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
                if let [.., s, t] = &table[..]
                    && target.is_some_and(|x| same(x, s))
                    && let Some(m) = p
                        .rels
                        .iter()
                        .find(|m| matches!(m.kind, RelKind::Model { .. }) && same(&m.sql_name(), t))
                {
                    errors.push(Diagnostic::new(
                        m.span,
                        format!(
                            "the output of model `{}` would have the same name as the table of source `{}`, {s}.{t}",
                            m.name, rel.name
                        ),
                    ));
                }
            }
            _ => {
                // For a union, the SELECTs in it are checked instead
                let Some(query) = rel.written() else { continue };
                exprs.extend(query.exprs());
                for e in exprs {
                    if d.wide_decimal(0).is_some() && digits::has_too_many(e, &|t, c| p.digits[query.tables[t].rel][c]) {
                        errors.push(too_many_places(rel, format!("`{}`", p.show(query, e))));
                    }
                    for m in problems(e, d) {
                        errors.push(Diagnostic::new(rel.span, format!("`{}`, `{}`: {m}", rel.name, p.show(query, e))));
                    }
                }
            }
        }
    }
    errors
}

fn scale_error(d: &dyn Dialect) -> String {
    format!(
        "{} decimals have at most {} decimal places, so this constant cannot be represented exactly",
        d.name(),
        d.max_scale()
    )
}

fn type_error(d: &dyn Dialect, ty: Type) -> String {
    format!("the type {} is not supported for {} yet", ty.name(), d.name())
}

fn problems(e: &Expr, d: &dyn Dialect) -> Vec<String> {
    let mut v: Vec<String> = e.children().into_iter().flat_map(|c| problems(c, d)).collect();
    match e {
        Expr::Num { value, .. } if value.scale() > d.max_scale() => v.push(scale_error(d)),
        // The rest is different there, such as `greatest` with NULL
        Expr::Func(f, _)
            if !d.supports(Type::Timestamp) && !matches!(f, Func::Lower | Func::Upper | Func::Concat | Func::Abs | Func::Substring(..)) =>
        {
            let what = match f {
                Func::Trim => "`trim`",
                Func::Round(_) => "`round`",
                Func::Greatest => "`greatest`",
                Func::Least => "`least`",
                Func::Remainder(_) => "`%`",
                Func::Extract(_) => "`extract`",
                Func::Like(_) => "`like`",
                _ => "subtracting dates",
            };
            v.push(format!("{what} is not supported for {} yet", d.name()));
        }
        Expr::Trunc(..) | Expr::Today(_) | Expr::AddDays(..) | Expr::AddMonths(..) | Expr::StartOfDay(..)
            if !d.supports(Type::Timestamp) =>
        {
            let what = match e {
                Expr::Trunc(..) => "`date_trunc`",
                Expr::Today(_) => "`today`",
                Expr::StartOfDay(..) => "`start_of_day`",
                Expr::AddMonths(..) => "`interval`",
                _ => "adding days to a date",
            };
            v.push(format!("{what} is not supported for {} yet", d.name()));
        }
        Expr::Timestamp(_) if !d.supports(Type::Timestamp) => v.push(type_error(d, Type::Timestamp)),
        Expr::TimestampTz(_) if !d.supports(Type::TimestampTz) => v.push(type_error(d, Type::TimestampTz)),
        _ => {}
    }
    v
}

/// Places where the results may differ in this dialect even though the contracts hold
pub fn warnings(p: &Program, d: &dyn Dialect) -> Vec<Diagnostic> {
    let Some(scale) = d.product_scale() else { return vec![] };
    let mut out = vec![];
    let split = p.parts_of_full_joins();
    for (_, rel) in p.rels.iter().enumerate().filter(|(r, _)| !split.contains(r)) {
        let Some(q) = rel.written() else { continue };
        let ty = p.query_col_ty(q);
        let rounds = |e: &&Expr| rounded_product(e, &ty);
        let mut places: Vec<String> = q
            .items
            .iter()
            .zip(&rel.cols)
            .filter(|(e, _)| rounds(e))
            .map(|(_, c)| format!("the values of column `{}`", c.name))
            .collect();
        places.extend(
            q.conditions()
                .filter(rounds)
                .map(|e| format!("the rows decided by `{}`", p.show(q, e))),
        );
        if !places.is_empty() {
            out.push(
                Diagnostic::new(
                    rel.span,
                    format!("on {}, some results of `{}` may change: {}", d.name(), rel.name, places.join(", ")),
                )
                .note(format!("the product of two decimals may be rounded to {scale} decimal places"))
                .note("proven contracts still hold, because the proofs take this rounding into account"),
            );
        }
    }
    out
}

/// Whether it contains a product of two decimals
fn rounded_product(e: &Expr, ty: &impl Fn(usize, usize) -> Type) -> bool {
    let decimal = |x: &Expr| x.ty(ty) == Some(Type::Decimal);
    matches!(e, Expr::Bin(BinOp::Mul, a, b) if decimal(a) && decimal(b)) || e.children().into_iter().any(|c| rounded_product(c, ty))
}
