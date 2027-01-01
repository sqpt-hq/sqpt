//! Contracts, and the forms of them that can be proven.

use super::*;

impl Builder<'_> {
    pub(super) fn contract(
        &mut self,
        c: &ast::Contract,
        cols: &[Col],
        ctes: &[RelId],
    ) -> std::result::Result<Vec<Claim>, Option<Diagnostic>> {
        let mut out = vec![];
        if let Some(g) = &c.grain {
            out.push(Claim {
                kind: ClaimKind::Grain(columns(&g.columns, cols)?),
                tested: g.tested.clone(),
                span: g.span,
            });
        }
        for cl in &c.claims {
            if let Some(table) = &cl.all {
                let t = self.lookup(table, ctes)?;
                no_agg(&cl.expr, "`all`")?;
                let rel = &self.program.rels[t];
                let scope = Scope {
                    tables: vec![(rel.short_name().to_string(), &rel.cols)],
                    fns: &self.fns,
                    args: None,
                    merged: vec![],
                    either: vec![],
                    unnamed: None,
                    windows: false,
                    given: Given::none(),
                };
                let cond = scope.boolean(&cl.expr, "`where`")?.0;
                no_strict_cast(&cond, cl.expr.span, "a contract")?;
                out.push(Claim {
                    kind: ClaimKind::All(t, Some(cond).filter(|c| *c != Expr::Bool(true))),
                    tested: cl.tested.clone(),
                    span: cl.span,
                });
                continue;
            }
            if let Some(x) = &cl.references {
                let word = if cl.covers { "covers" } else { "references" };
                let ExprKind::Column { table: None, name } = &cl.expr.kind else {
                    return Err(Some(Diagnostic::new(
                        cl.expr.span,
                        format!("write a column of the result before `{word}`"),
                    )));
                };
                let i = column(name, cols)?;
                let t = self.lookup(&x.table, ctes)?;
                let (t, j) = self.referenced(x, t, cols[i].ty, word)?;
                out.push(Claim {
                    kind: if cl.covers {
                        ClaimKind::Covers(i, t, j)
                    } else {
                        ClaimKind::References(i, t, j)
                    },
                    tested: cl.tested.clone(),
                    span: cl.span,
                });
                continue;
            }
            for e in ast_conjuncts(&cl.expr) {
                let mut kind = self.claim(e, cols, ctes)?;
                if let Some(a) = &cl.when {
                    if matches!(kind, ClaimKind::SumEq(..)) {
                        return Err(Some(Diagnostic::new(
                            e.span,
                            "`implies` can only be used with conditions on single rows",
                        )));
                    }
                    no_agg(a, "`implies`")?;
                    let scope = Scope {
                        tables: vec![(String::new(), cols)],
                        fns: &self.fns,
                        args: None,
                        merged: vec![],
                        either: vec![],
                        unnamed: None,
                        windows: false,
                        given: Given::none(),
                    };
                    let when = scope.boolean(a, "the left side of `implies`")?.0;
                    no_strict_cast(&when, a.span, "a contract")?;
                    kind = ClaimKind::Implies(when, Box::new(kind));
                }
                out.push(Claim {
                    kind,
                    tested: cl.tested.clone(),
                    span: if cl.when.is_some() { cl.span } else { e.span },
                });
            }
        }
        Ok(out)
    }

    /// `all table` says something about the first table in FROM
    pub(super) fn check_all(&self, claims: &[Claim], body: &Body) -> Result<()> {
        for c in claims {
            let ClaimKind::All(t, _) = c.kind else { continue };
            let name = &self.program.rels[t].name;
            let q = match body {
                Body::Select(q) => q,
                Body::Set { op, .. } => {
                    return Err(Diagnostic::new(c.span, format!("`all` cannot be used with `{}`", op.name()))
                        .note("write the contract on each SELECT, by giving it a name with WITH"));
                }
                Body::Full { .. } => {
                    return Err(Diagnostic::new(c.span, "`all` cannot be used with a FULL JOIN")
                        .note("to say that no value is missing, use `covers`, such as `id covers orders`"));
                }
            };
            if q.tables[0].rel != t {
                return Err(Diagnostic::new(
                    c.span,
                    format!(
                        "`all {name}` needs `{name}` to be the first table in FROM, but this query starts with `{}`",
                        self.program.rels[q.tables[0].rel].name
                    ),
                )
                .note("write the contract on the query that reads the table"));
            }
            if q.having.is_some() {
                return Err(Diagnostic::new(c.span, "`all` cannot be used with HAVING, which removes groups")
                    .note("group in a WITH that has this contract, and filter in the next SELECT"));
            }
            if q.qualify.is_some() {
                return Err(Diagnostic::new(c.span, "`all` cannot be used with QUALIFY, which removes rows")
                    .note("write the contract on a WITH that reads the table, and use QUALIFY in the next SELECT"));
            }
        }
        Ok(())
    }

    pub(super) fn claim(&mut self, e: &ast::Expr, cols: &[Col], ctes: &[RelId]) -> std::result::Result<ClaimKind, Option<Diagnostic>> {
        if let ExprKind::Binary(BinOp::Eq, a, b) = &e.kind
            && let (Some(l), Some(r)) = (sum_of(a), sum_of(b))
        {
            // The source is written `table.column`, the output without a table name. They can be on either side
            let (out, base) = if l.0.is_none() { (l, r) } else { (r, l) };
            let (None, Some(t)) = (out.0, base.0) else {
                return Err(Some(Diagnostic::new(
                    e.span,
                    "write a contract on totals as `sum(output_column) = sum(source_table.column)`",
                )));
            };
            let i = column(out.1, cols)?;
            let rel = self.lookup(t, ctes)?;
            let j = column(base.1, &self.program.rels[rel].cols)?;
            for (ty, n) in [(cols[i].ty, out.1), (self.program.rels[rel].cols[j].ty, base.1)] {
                if !matches!(ty, Type::Int | Type::Decimal) {
                    return Err(Some(Diagnostic::new(
                        n.span,
                        format!(
                            "a contract on totals needs int or decimal columns, but `{}` is {}",
                            n.name,
                            ty.name()
                        ),
                    )));
                }
            }
            return Ok(ClaimKind::SumEq(i, rel, j));
        }
        if has_agg(e) {
            return Err(Some(
                Diagnostic::new(e.span, "this kind of contract on aggregates is not supported")
                    .note("the supported form is `sum(output_column) = sum(source_table.column)`")
                    .note("for other totals, calculate them in a model, and write a contract on its columns"),
            ));
        }
        let scope = Scope {
            tables: vec![(String::new(), cols)],
            fns: &self.fns,
            args: None,
            merged: vec![],
            either: vec![],
            unnamed: None,
            windows: false,
            given: Given::none(),
        };
        let (x, _) = scope.boolean(e, "a contract")?;
        no_strict_cast(&x, e.span, "a contract")?;
        Ok(classify(&x, cols).unwrap_or(ClaimKind::Row(x)))
    }
}

/// The simple forms, which say something about one column
fn classify(x: &Expr, cols: &[Col]) -> Option<ClaimKind> {
    match x {
        Expr::IsNull(e, negated) => match &**e {
            Expr::Col(_, c) => Some(if *negated { ClaimKind::NotNull(*c) } else { ClaimKind::IsNull(*c) }),
            _ => None,
        },
        // The form that allows NULL. The two parts can be in either order
        Expr::Bin(BinOp::Or, a, b) => {
            let (null, cmp) = if matches!(**a, Expr::IsNull(..)) { (a, b) } else { (b, a) };
            let Expr::IsNull(n, false) = &**null else { return None };
            match (&**n, classify(cmp, cols)?) {
                (Expr::Col(_, c), ClaimKind::Cmp(d, op, v)) if *c == d => Some(ClaimKind::NullOr(d, op, v)),
                (Expr::Col(_, c), ClaimKind::OneOf { col, values, null: false }) if *c == col => {
                    Some(ClaimKind::OneOf { col, values, null: true })
                }
                _ => None,
            }
        }
        Expr::In(x, l, false) if l.iter().all(Expr::is_const) => match **x {
            Expr::Col(_, col) if cols[col].ty != Type::Float => Some(ClaimKind::OneOf {
                col,
                values: l.clone(),
                null: false,
            }),
            _ => None,
        },
        // `=` on values other than numbers is the same as `in` with one value
        Expr::Bin(BinOp::Eq, a, b) if b.is_const() && !matches!(**b, Expr::Num { .. }) => match **a {
            Expr::Col(_, col) => Some(ClaimKind::OneOf {
                col,
                values: vec![(**b).clone()],
                null: false,
            }),
            _ => None,
        },
        Expr::Bin(BinOp::Eq, a, b) if a.is_const() && !matches!(**a, Expr::Num { .. }) => match **b {
            Expr::Col(_, col) => Some(ClaimKind::OneOf {
                col,
                values: vec![(**a).clone()],
                null: false,
            }),
            _ => None,
        },
        Expr::Bin(op, a, b) if op.is_comparison() && *op != BinOp::Ne => {
            let (c, op, v) = match (&**a, &**b) {
                (Expr::Col(_, c), Expr::Num { value, .. }) => (*c, *op, *value),
                (Expr::Num { value, .. }, Expr::Col(_, c)) => (*c, op.flip(), *value),
                _ => return None,
            };
            cols[c].ty.is_numeric().then_some(ClaimKind::Cmp(c, op, v))
        }
        _ => None,
    }
}

fn sum_of(e: &ast::Expr) -> Option<(Option<&ast::Ident>, &ast::Ident)> {
    match &e.kind {
        ExprKind::Agg {
            func: ast::AggFunc::Sum,
            distinct: false,
            arg: Some(a),
            filter: None,
        } => match &a.kind {
            ExprKind::Column { table, name } => Some((table.as_ref(), name)),
            _ => None,
        },
        _ => None,
    }
}

fn ast_conjuncts(e: &ast::Expr) -> Vec<&ast::Expr> {
    match &e.kind {
        ExprKind::Binary(BinOp::And, a, b) => [ast_conjuncts(a), ast_conjuncts(b)].concat(),
        _ => vec![e],
    }
}
