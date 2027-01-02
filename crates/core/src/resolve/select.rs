//! SELECTs, and how `union` and similar combine them.

use super::*;

/// An output column of a SELECT. If the type is None, the column is only `null`
struct Output {
    name: String,
    ty: Option<Type>,
    span: Span,
}

/// The position of the first `select` keyword instead of the whole SELECT
fn keyword(select: Span) -> Span {
    Span {
        end: select.start + "select".len(),
        ..select
    }
}

/// Finds a column that is neither a GROUP BY key nor aggregated
fn ungrouped(e: &Expr, keys: &[Expr]) -> Option<(usize, usize)> {
    if keys.contains(e) || matches!(e, Expr::Agg(..) | Expr::StringAgg(_)) {
        return None;
    }
    if let Expr::Col(t, c) = e {
        return Some((*t, *c));
    }
    e.children().into_iter().find_map(|x| ungrouped(x, keys))
}

/// A table in FROM or a join
struct Joined<'a> {
    table: &'a ast::TableRef,
    /// None for the first table
    join: Option<JoinKind>,
    on: Option<&'a ast::Expr>,
    using: &'a [ast::Ident],
}

/// The columns of SELECTs that are combined. They must have the same names, and types that fit together
fn combined(b: &ast::Body, selects: &[(Query, Vec<Output>)]) -> Result<Vec<Col>> {
    // Columns are matched by position. Different names often mean a wrong order
    let first = &selects[0].1;
    let op = b.op.name();
    for (k, (_, cols)) in selects.iter().enumerate().skip(1) {
        if cols.len() != first.len() {
            return Err(Diagnostic::new(
                keyword(b.selects[k].span),
                format!(
                    "the SELECTs in this {op} have different numbers of columns: SELECT 1 has {}, but SELECT {} has {}",
                    first.len(),
                    k + 1,
                    cols.len()
                ),
            ));
        }
        if let Some((c, want)) = cols.iter().zip(first).find(|(c, want)| c.name != want.name) {
            return Err(Diagnostic::new(
                c.span,
                format!(
                    "the SELECTs in this {op} have different column names: where SELECT 1 has `{}`, SELECT {} has `{}`",
                    want.name,
                    k + 1,
                    c.name
                ),
            )
            .note(format!(
                "{op} matches columns by position, not by name. Use the same order, or give them the same name with `as`"
            )));
        }
    }
    let mut out = vec![];
    for i in 0..first.len() {
        let mut ty = None;
        for (_, cols) in selects {
            ty = unify(ty, cols[i].ty).map_err(|()| {
                Diagnostic::new(
                    cols[i].span,
                    format!(
                        "column `{}` has different types in this {op}: {} and {} cannot be combined",
                        cols[i].name,
                        ty.map_or("", Type::name),
                        cols[i].ty.map_or("", Type::name)
                    ),
                )
            })?;
        }
        out.push(Col {
            name: first[i].name.clone(),
            ty: ty.ok_or_else(|| null_only(first[i].span))?,
        });
    }
    Ok(out)
}

impl Builder<'_> {
    pub(super) fn body(&mut self, owner: &str, b: &ast::Body, ctes: &[RelId]) -> std::result::Result<(Body, Vec<Col>), Option<Diagnostic>> {
        let mut selects = vec![];
        for s in &b.selects {
            selects.push(self.select(s, ctes)?);
        }
        let out = combined(b, &selects)?;
        let op = b.op.name();
        let full = selects.iter().position(|(q, _)| q.has_full_join());
        if let Some(k) = full.filter(|_| selects.len() > 1) {
            return Err(Some(
                Diagnostic::new(
                    keyword(b.selects[k].span),
                    format!("a SELECT with a FULL JOIN cannot be used directly in `{op}`"),
                )
                .note("give it a name with WITH"),
            ));
        }
        if selects.len() == 1 {
            let written = Box::new(selects.remove(0).0);
            if full.is_none() {
                return Ok((Body::Select(written), out));
            }
            let split = full::split(&written, 0, &self.program.query_col_ty(&written));
            let select = b.selects[0].span;
            let parts = [split.left, split.rest].map(|query| self.part(format!("{owner} (FULL JOIN)"), select, out.clone(), query));
            return Ok((Body::Full { written, parts }, out));
        }
        if matches!(b.op, SetOp::Except | SetOp::Intersect)
            && let Some(i) = out.iter().position(|c| c.ty == Type::Float)
        {
            return Err(Some(
                Diagnostic::new(
                    selects[0].1[i].span,
                    format!("`{op}` cannot compare floating-point values, such as `{}`", out[i].name),
                )
                .note("because of rounding errors, results of division and avg that should be equal can differ"),
            ));
        }
        let mut parts = vec![];
        for (k, ((query, cols), s)) in selects.into_iter().zip(&b.selects).enumerate() {
            let cols = cols.into_iter().zip(&out).map(|(c, o)| Col {
                name: c.name,
                // A column that is only `null` gets the type of the combined column
                ty: c.ty.unwrap_or(o.ty),
            });
            parts.push(self.part(format!("{owner} (SELECT {})", k + 1), s.span, cols.collect(), query));
        }
        Ok((Body::Set { parts, op: b.op }, out))
    }

    /// Adds one of the SELECTs that a body combines as a table of its own
    fn part(&mut self, name: String, select: Span, cols: Vec<Col>, query: Query) -> RelId {
        self.push(Rel {
            name,
            span: keyword(select),
            cols,
            kind: RelKind::Part { query },
            claims: vec![],
            docs: Docs::default(),
        })
    }

    fn select(&mut self, s: &ast::Select, ctes: &[RelId]) -> std::result::Result<(Query, Vec<Output>), Option<Diagnostic>> {
        let first = Joined {
            table: &s.from,
            join: None,
            on: None,
            using: &[],
        };
        let joins = s.joins.iter().map(|j| Joined {
            table: &j.table,
            join: Some(j.kind),
            on: j.on.as_ref(),
            using: &j.using,
        });
        let mut joined = vec![];
        for t in std::iter::once(first).chain(joins) {
            joined.push((self.lookup(&t.table.name, ctes)?, t));
        }
        // Each `exists` and `in` becomes a table that only tests the rows, and the rest stays in WHERE
        let (mut tests, mut rest) = (vec![], vec![]);
        for e in s.where_.iter().flat_map(conjuncts) {
            match Test::find(e) {
                Some(t) => tests.push((self.lookup(&t.query.table.name, ctes)?, t)),
                None => rest.push(e),
            }
        }
        let names = s.items.iter().filter_map(|i| Some(i.alias.as_ref()?.name.as_str()));
        let mut scope = Scope {
            given: Given::Later(names.collect()),
            ..Scope::new(&self.fns, vec![])
        };
        let mut tables = vec![];
        for (rel, t) in joined {
            tables.push(scope.join(t, rel, &self.program.rels[rel].cols)?);
        }
        let mut where_ = vec![];
        for e in rest {
            no_agg(e, "WHERE")?;
            where_.push(scope.boolean(e, "WHERE")?.0);
        }
        for (rel, t) in &tests {
            tables.push(scope.test(t, *rel, &self.program.rels[*rel].cols, tables.len())?);
        }
        let (items, cols) = scope.outputs(&s.items)?;
        let given: Vec<_> = cols
            .iter()
            .zip(&items)
            .filter_map(|(c, e)| Some((c.name.clone(), e.clone(), c.ty?)))
            .collect();
        scope.given = Given::Known(&given);
        let group_by = scope.group_by(&s.group_by)?;
        let having = s.having.as_ref().map(|e| scope.boolean(e, "HAVING").map(|x| x.0)).transpose()?;
        let named: Vec<_> = cols.iter().map(|c| c.name.clone()).zip(items.iter().cloned()).collect();
        let qualify = s.qualify.as_ref().map(|e| scope.qualify(e, &named)).transpose()?;
        let q = Query {
            distinct: s.distinct,
            items,
            tables,
            where_: all_of(where_),
            group_by,
            having,
            qualify,
        };
        check_full_join(s, &q)?;
        if q.is_aggregate() {
            scope.check_grouped(s, &q)?;
        }
        Ok((q, cols))
    }
}

impl<'a> Scope<'a> {
    /// Adds the next table, and resolves its `on` and `using`
    fn join(&mut self, t: Joined, rel: RelId, cols: &'a [Col]) -> Result<Table> {
        let Joined { table: t, join, on, using } = t;
        if self.tables.iter().any(|(a, _)| *a == t.alias.name) {
            return Err(Diagnostic::new(
                t.alias.span,
                format!("table name `{}` is used twice. Give one of them an alias", t.alias.name),
            ));
        }
        if join == Some(JoinKind::Full) && self.tables.len() > 1 {
            return Err(
                Diagnostic::new(t.name.span, "a FULL JOIN must be the first join of a SELECT").note("do the joins before it in a WITH")
            );
        }
        // The columns of the earlier tables that `using` means
        let left = using.iter().map(|n| self.column(None, n)).collect::<Result<Vec<_>>>()?;
        self.tables.push((t.alias.name.clone(), cols));
        let mut equal = vec![];
        for (n, (x, ty)) in using.iter().zip(left) {
            let (y, other) = self.column(Some(&t.alias), n)?;
            let at = ast::Expr {
                kind: ExprKind::Null,
                span: n.span,
            };
            let known = |t: Option<Type>| t.expect("a column has a type");
            scope::same_kind(&at, known(ty), &at, known(other))?;
            if join == Some(JoinKind::Full) {
                // Either table can have no row
                let at = |e: &Expr| e.columns()[0];
                self.either.push((at(&x), at(&y)));
            }
            self.merged.extend(y.columns());
            equal.push(Expr::Bin(BinOp::Eq, Box::new(x), Box::new(y)));
        }
        let equal = all_of(equal);
        let ast_on = on;
        let on = match on {
            None if equal.is_some() => equal,
            None => None,
            Some(e) => {
                no_agg(e, "ON")?;
                Some(self.boolean(e, "ON")?.0)
            }
        };
        if join == Some(JoinKind::Full) && !on.iter().flat_map(Expr::conjuncts).all(|e| full::sides(e).is_some()) {
            return Err(Diagnostic::new(
                ast_on.map_or(t.name.span, |e| e.span),
                "the ON of a FULL JOIN can only have `=` between a value of each table, joined with `and`",
            )
            .note("PostgreSQL cannot do other FULL JOINs")
            .note(
                "to filter the rows of one table, do it in a WITH first. In ON, the other rows would stay in the result without a match",
            ));
        }
        Ok(Table {
            rel,
            alias: t.alias.name.clone(),
            span: t.name.span.to(t.alias.span),
            join,
            on,
            not_in: None,
        })
    }

    /// The output columns, and how they are calculated
    fn outputs(&mut self, list: &[ast::SelectItem]) -> Result<(Vec<Expr>, Vec<Output>)> {
        let mut items = vec![];
        let mut cols: Vec<Output> = vec![];
        self.windows = true;
        for it in list {
            let (e, ty) = match &it.expr.kind {
                // The type may come from the other SELECTs in a union
                ExprKind::Null => (Expr::Null, None),
                _ => self.typed(&it.expr).map(|(e, t)| (e, Some(t)))?,
            };
            let name = match (&it.alias, &it.expr.kind) {
                (Some(a), _) => a,
                (None, ExprKind::Column { name, .. }) => name,
                _ => {
                    return Err(Diagnostic::new(it.expr.span, "a calculated column needs a name. Add `as name`"));
                }
            };
            if cols.iter().any(|c| c.name == name.name) {
                return Err(Diagnostic::new(name.span, format!("output column `{}` appears twice", name.name)));
            }
            cols.push(Output {
                name: name.name.clone(),
                ty,
                span: it.expr.span,
            });
            items.push(e);
        }
        self.windows = false;
        Ok((items, cols))
    }

    fn group_by(&self, keys: &[ast::Expr]) -> Result<Vec<Expr>> {
        let mut group_by = vec![];
        for e in keys {
            no_agg(e, "GROUP BY")?;
            let k = self.typed(e)?.0;
            if k.has_agg() || !k.windows().is_empty() {
                return Err(Diagnostic::new(
                    e.span,
                    "GROUP BY cannot use the result of an aggregate or of a function with `over`",
                ));
            }
            if k.columns().is_empty() {
                return Err(Diagnostic::new(e.span, "GROUP BY cannot contain a constant"));
            }
            group_by.push(k);
        }
        Ok(group_by)
    }

    /// In a query with groups, a column must be a key of the groups or in an aggregate
    fn check_grouped(&self, s: &ast::Select, q: &Query) -> Result<()> {
        let windows = s.items.iter().find_map(|i| find_window(&i.expr));
        if let Some(span) = windows.or(s.qualify.as_ref().map(|q| q.span)) {
            return Err(grouped_window(span));
        }
        for (e, a) in q
            .items
            .iter()
            .zip(&s.items)
            .map(|(e, a)| (e, &a.expr))
            .chain(q.having.iter().zip(&s.having))
        {
            if let Some((t, c)) = ungrouped(e, &q.group_by) {
                let name = format!("{}.{}", self.tables[t].0, self.tables[t].1[c].name);
                let d = Diagnostic::new(a.span, format!("`{name}` is neither in GROUP BY nor aggregated"));
                return Err(if q.group_by.is_empty() {
                    d.note("an aggregate makes one row of all rows. For a total next to each row, write `sum(amount) over ()`")
                } else {
                    d.note(format!(
                        "add it to GROUP BY, or choose one value of each group, such as `max({name})`"
                    ))
                });
            }
        }
        Ok(())
    }
}

/// What a SELECT with a FULL JOIN cannot do, because it is written as two SELECTs
fn check_full_join(s: &ast::Select, q: &Query) -> Result<()> {
    if q.has_full_join()
        && (q.distinct || q.is_aggregate() || s.items.iter().any(|i| find_window(&i.expr).is_some()) || q.qualify.is_some())
    {
        return Err(Diagnostic::new(
            s.joins[0].table.name.span,
            "a SELECT with a FULL JOIN cannot have GROUP BY, aggregates, DISTINCT, `over` or QUALIFY",
        )
        .note("join in a WITH, and do the rest in the next SELECT"));
    }
    Ok(())
}
