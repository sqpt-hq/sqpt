//! Expressions, from the operators that bind the least to those that bind the most.

use super::*;

/// The most months in an `interval`
const MAX_MONTHS: i64 = 1_200;
const MAX_DEPTH: usize = 100;
/// The most operators in one expression. Without a limit, a long chain such as `a or b or c` would use up the stack
const MAX_LINKS: usize = 500;

impl Parser<'_> {
    pub(super) fn expr(&mut self) -> Result<Expr> {
        if self.depth == 0 {
            self.links = 0;
        }
        self.deeper()?;
        let mut l = self.and()?;
        while self.eat("or") {
            self.link()?;
            l = bin(BinOp::Or, l, self.and()?);
        }
        self.depth -= 1;
        Ok(l)
    }

    fn deeper(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diagnostic::new(self.peek().span, "this expression is nested too deeply"));
        }
        Ok(())
    }

    /// Counts an operator
    fn link(&mut self) -> Result<()> {
        self.links += 1;
        if self.links > MAX_LINKS {
            return Err(Diagnostic::new(self.prev_span(), "this expression is too long").note(format!(
                "at most {MAX_LINKS} operators. For many values, write `status in ('a', 'b')`, or split it with a WITH"
            )));
        }
        Ok(())
    }

    pub(super) fn and(&mut self) -> Result<Expr> {
        let mut l = self.not()?;
        while self.eat("and") {
            self.link()?;
            l = bin(BinOp::And, l, self.not()?);
        }
        Ok(l)
    }

    pub(super) fn not(&mut self) -> Result<Expr> {
        let mut nots = vec![];
        while self.at("not") {
            self.deeper()?;
            nots.push(self.next().span);
        }
        let mut e = self.comparison()?;
        self.depth -= nots.len();
        for s in nots.into_iter().rev() {
            e = Expr {
                span: s.to(e.span),
                kind: ExprKind::Not(Box::new(e)),
            };
        }
        Ok(e)
    }

    pub(super) fn cmp_op(&self) -> Option<BinOp> {
        let Tok::Sym(s) = self.peek().tok else { return None };
        Some(match s {
            "=" => BinOp::Eq,
            "<>" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            _ => return None,
        })
    }

    pub(super) fn comparison(&mut self) -> Result<Expr> {
        let l = self.concat()?;
        let e = if let Some(op) = self.cmp_op() {
            self.next();
            bin(op, l, self.concat()?)
        } else if self.eat("is") {
            let negated = self.eat("not");
            if self.at("true") || self.at("false") {
                return Err(Diagnostic::new(
                    self.peek().span,
                    "only `null`, `not null` or `distinct from` can follow `is`",
                ));
            }
            if self.eat("distinct") {
                self.expect("from")?;
                let b = self.concat()?;
                Expr {
                    span: l.span.to(b.span),
                    kind: ExprKind::Distinct {
                        a: Box::new(l),
                        b: Box::new(b),
                        negated,
                    },
                }
            } else {
                let end = self.expect("null")?;
                Expr {
                    span: l.span.to(end),
                    kind: ExprKind::IsNull {
                        expr: Box::new(l),
                        negated,
                    },
                }
            }
        } else {
            let negated =
                self.at("not") && matches!(self.peek_at(1), Tok::Word(w) if w == "in" || w == "between" || w == "like" || w == "ilike");
            if negated {
                self.next();
            }
            if self.eat("in") {
                self.expect_sym("(")?;
                if self.at("select") {
                    let query = Box::new(self.subquery()?);
                    let end = self.expect_sym(")")?;
                    return Ok(Expr {
                        span: l.span.to(end),
                        kind: ExprKind::InQuery {
                            expr: Box::new(l),
                            query,
                            negated,
                        },
                    });
                }
                let mut list = vec![self.expr()?];
                while self.eat_sym(",") {
                    list.push(self.expr()?);
                }
                let end = self.expect_sym(")")?;
                Expr {
                    span: l.span.to(end),
                    kind: ExprKind::In {
                        expr: Box::new(l),
                        list,
                        negated,
                    },
                }
            } else if self.eat("between") {
                let lo = self.concat()?;
                self.expect("and")?;
                let hi = self.concat()?;
                Expr {
                    span: l.span.to(hi.span),
                    kind: ExprKind::Between {
                        expr: Box::new(l),
                        lo: Box::new(lo),
                        hi: Box::new(hi),
                        negated,
                    },
                }
            } else if self.at("like") || self.at("ilike") {
                self.like(l, negated)?
            } else if negated {
                return self.unexpected("`in`, `between` or `like`");
            } else {
                return Ok(l);
            }
        };
        if self.cmp_op().is_some() || self.at("is") || self.at("in") || self.at("between") || self.at("like") || self.at("ilike") {
            return Err(Diagnostic::new(self.peek().span, "comparisons cannot be chained. Add parentheses"));
        }
        Ok(e)
    }

    /// The rest after the text in `text like 'pattern'`
    fn like(&mut self, expr: Expr, negated: bool) -> Result<Expr> {
        let any_case = self.next().tok == Tok::Word("ilike".into());
        let pattern_span = self.peek().span;
        let pattern = self.string("a text with a pattern, such as '%@example.com'")?;
        let mut escape = None;
        if self.eat("escape") {
            let span = self.peek().span;
            let s = self.string("a character, such as '!'")?;
            let mut chars = s.chars();
            escape = chars.next().filter(|c| "!#$^~|=".contains(*c) && chars.next().is_none());
            if escape.is_none() {
                return Err(Diagnostic::new(span, "the character after `escape` must be one of ! # $ ^ ~ | ="));
            }
        }
        Ok(Expr {
            span: expr.span.to(self.prev_span()),
            kind: ExprKind::Like {
                expr: Box::new(expr),
                pattern,
                pattern_span,
                escape,
                any_case,
                negated,
            },
        })
    }

    fn concat(&mut self) -> Result<Expr> {
        let mut l = self.additive()?;
        while self.at_sym("||") {
            let op = self.next().span;
            self.link()?;
            let r = self.additive()?;
            l = operator("||", op, l, r);
        }
        Ok(l)
    }

    pub(super) fn additive(&mut self) -> Result<Expr> {
        let mut l = self.multiplicative()?;
        loop {
            let op = if self.eat_sym("+") {
                BinOp::Add
            } else if self.eat_sym("-") {
                BinOp::Sub
            } else {
                return Ok(l);
            };
            self.link()?;
            l = bin(op, l, self.multiplicative()?);
        }
    }

    pub(super) fn multiplicative(&mut self) -> Result<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                BinOp::Mul
            } else if self.eat_sym("/") {
                BinOp::Div
            } else if self.at_sym("%") {
                let op = self.next().span;
                self.link()?;
                l = operator("%", op, l, self.unary()?);
                continue;
            } else {
                return Ok(l);
            };
            self.link()?;
            l = bin(op, l, self.unary()?);
        }
    }

    pub(super) fn unary(&mut self) -> Result<Expr> {
        let mut negs = vec![];
        while self.at_sym("-") {
            self.deeper()?;
            negs.push(self.next().span);
        }
        let mut e = self.operand()?;
        self.depth -= negs.len();
        for s in negs.into_iter().rev() {
            let span = s.to(e.span);
            e = match e.kind {
                // A negative constant is treated as a constant
                ExprKind::Number { value, decimal } => {
                    let value = value.neg().ok_or_else(|| Diagnostic::new(span, "this number is too large"))?;
                    Expr {
                        kind: ExprKind::Number { value, decimal },
                        span,
                    }
                }
                kind => Expr {
                    kind: ExprKind::Neg(Box::new(Expr { kind, span: e.span })),
                    span,
                },
            };
        }
        Ok(e)
    }

    /// A value, and any number of `at time zone 'zone'`
    fn operand(&mut self) -> Result<Expr> {
        let mut e = self.primary()?;
        let word = |p: &Self, n: usize, w: &str| matches!(p.peek_at(n), Tok::Word(x) if x == w);
        while self.at("at") && word(self, 1, "time") && word(self, 2, "zone") {
            for _ in 0..3 {
                self.next();
            }
            self.link()?;
            let zone = self.zone()?;
            e = Expr {
                span: e.span.to(self.prev_span()),
                kind: ExprKind::AtZone { expr: Box::new(e), zone },
            };
        }
        Ok(e)
    }

    /// The text after `interval`
    fn months(&mut self) -> Result<i64> {
        let span = self.peek().span;
        let text = self.string("a number of months or years")?;
        let mut words = text.split_whitespace();
        let (n, unit) = (words.next().and_then(|n| n.parse::<i64>().ok()), words.next().unwrap_or(""));
        let unit = unit.to_ascii_lowercase();
        let size = match unit.trim_end_matches('s') {
            "month" => 1,
            "year" => 12,
            "day" | "week" => {
                return Err(Diagnostic::new(span, "an `interval` can only have months or years")
                    .note("for days, write the number itself, such as `day + 7` or `today('Asia/Tokyo') - 7`"));
            }
            "hour" | "minute" | "second" => {
                return Err(Diagnostic::new(span, "an `interval` can only have months or years"));
            }
            _ => 0,
        };
        match n.filter(|n| (1..=MAX_MONTHS / size.max(1)).contains(n)) {
            Some(n) if size > 0 && words.next().is_none() => Ok(n * size),
            _ => Err(Diagnostic::new(
                span,
                "write a number of months or years, such as `interval '1 month'` or `interval '2 years'`",
            )
            .note(format!("at most {MAX_MONTHS} months"))),
        }
    }

    fn zone(&mut self) -> Result<String> {
        let start = self.peek().span;
        let zone = self.string("a time zone, such as 'Asia/Tokyo'")?;
        if let Err(near) = check_zone(&zone) {
            let e = Diagnostic::new(start, format!("there is no time zone '{zone}'"));
            return Err(match near {
                Some(z) => e.note(format!("did you mean '{z}'?")),
                None => e.note("write an area and a city, such as 'Asia/Tokyo', or 'UTC'. Abbreviations and offsets are not supported"),
            });
        }
        Ok(zone)
    }

    /// `timestamp '...'` or `timestamptz '...'`
    fn timestamp(&mut self, name: &str, start: Span) -> Result<ExprKind> {
        let s = self.string("a timestamp")?;
        let (value, form) = if name == "timestamp" {
            (parse_timestamp(&s).map(ExprKind::Timestamp), "YYYY-MM-DD hh:mm:ss")
        } else {
            (parse_timestamptz(&s).map(ExprKind::TimestampTz), "YYYY-MM-DD hh:mm:ss+09:00")
        };
        value.ok_or_else(|| {
            let e = Diagnostic::new(
                start.to(self.prev_span()),
                format!("write a time that exists, in the form `{name} '{form}'`"),
            );
            let e = e.note("the seconds can have up to 6 decimal places");
            if name == "timestamptz" {
                e.note("the offset from UTC is required, because the time would otherwise depend on the settings of the connection")
            } else {
                e
            }
        })
    }

    pub(super) fn primary(&mut self) -> Result<Expr> {
        let t = self.peek().clone();
        let start = t.span;
        let kind = match t.tok {
            Tok::Number(n) => {
                self.next();
                let value = Dec::parse(&n).ok_or_else(|| Diagnostic::new(start, "numbers can have at most 18 digits"))?;
                ExprKind::Number {
                    value,
                    decimal: n.contains('.'),
                }
            }
            Tok::Str(s) => {
                self.next();
                ExprKind::Str(s)
            }
            Tok::Sym("(") => {
                self.next();
                if self.at("select") || self.at("with") {
                    return Err(
                        Diagnostic::new(start, "subqueries are not supported here. Give it a name with WITH")
                            .note("to use one value in every row, such as a total, join it with CROSS JOIN")
                            .note("only `exists (select ...)` and `in (select ...)` can be used, in WHERE"),
                    );
                }
                let mut e = self.expr()?;
                let end = self.expect_sym(")")?;
                e.span = start.to(end);
                return Ok(e);
            }
            Tok::Word(w) => match w.as_str() {
                "true" | "false" => {
                    self.next();
                    ExprKind::Bool(w == "true")
                }
                "null" => {
                    self.next();
                    ExprKind::Null
                }
                "case" => {
                    self.next();
                    self.case()?
                }
                "exists" => {
                    self.next();
                    self.expect_sym("(")?;
                    let query = self.subquery()?;
                    self.expect_sym(")")?;
                    ExprKind::Exists(Box::new(query))
                }
                "select" => {
                    return Err(
                        Diagnostic::new(start, "subqueries are not supported here. Give it a name with WITH")
                            .note("to use one value in every row, such as a total, join it with CROSS JOIN")
                            .note("only `exists (select ...)` and `in (select ...)` can be used, in WHERE"),
                    );
                }
                "date" if matches!(self.peek_at(1), Tok::Str(_)) => {
                    self.next();
                    let s = self.string("a date")?;
                    if !valid_date(&s) {
                        return Err(Diagnostic::new(
                            start.to(self.prev_span()),
                            "write a date that exists, in the form `date 'YYYY-MM-DD'`",
                        ));
                    }
                    ExprKind::Date(s)
                }
                "interval" if matches!(self.peek_at(1), Tok::Str(_)) => {
                    self.next();
                    ExprKind::Months(self.months()?)
                }
                "current_date" | "current_timestamp" => {
                    return Err(Diagnostic::new(start, format!("`{w}` is not supported"))
                        .note("the date depends on the time zone, so write `today('Asia/Tokyo')`"));
                }
                "timestamp" | "timestamptz" if matches!(self.peek_at(1), Tok::Str(_)) => {
                    self.next();
                    self.timestamp(&w, start)?
                }
                _ if *self.peek_at(1) == Tok::Sym("(") && (w == "right" || unsupported(&w).is_none()) => {
                    self.next();
                    self.next();
                    self.call(&w, start)?
                }
                _ => {
                    let name = self.ident("an expression")?;
                    if self.eat_sym(".") {
                        if self.at_sym("*") {
                            return Err(Diagnostic::new(self.peek().span, "`*` is not supported. Write the column names"));
                        }
                        let col = self.ident("a column name")?;
                        if self.at_sym(".") {
                            return Err(Diagnostic::new(
                                self.peek().span,
                                "write a column as `column` or `table_alias.column`",
                            ));
                        }
                        ExprKind::Column {
                            table: Some(name),
                            name: col,
                        }
                    } else {
                        ExprKind::Column { table: None, name }
                    }
                }
            },
            Tok::Sym("." | "/") if self.at_path() => {
                let name = self.path("a name")?;
                if self.eat_sym("(") {
                    self.args(name)?
                } else if self.eat_sym(".") {
                    ExprKind::Column {
                        table: Some(name),
                        name: self.ident("a column name")?,
                    }
                } else {
                    return self.unexpected("`(` to call a function, or `.` and a column");
                }
            }
            _ => return self.unexpected("an expression"),
        };
        Ok(Expr {
            kind,
            span: start.to(self.prev_span()),
        })
    }

    pub(super) fn case(&mut self) -> Result<ExprKind> {
        let operand = if self.at("when") { None } else { Some(self.expr()?) };
        let mut whens = vec![];
        // The branches are next to each other, so only the longest one counts
        let (before, mut longest) = (self.links, self.links);
        while self.eat("when") {
            self.links = before;
            let mut cond = self.expr()?;
            if let Some(o) = &operand {
                let span = cond.span;
                cond = Expr {
                    kind: ExprKind::Binary(BinOp::Eq, Box::new(o.clone()), Box::new(cond)),
                    span,
                };
            }
            self.expect("then")?;
            whens.push((cond, self.expr()?));
            longest = longest.max(self.links);
        }
        self.links = longest;
        if whens.is_empty() {
            return self.unexpected("`when` ");
        }
        let else_ = if self.eat("else") { Some(Box::new(self.expr()?)) } else { None };
        self.expect("end")?;
        Ok(ExprKind::Case { whens, else_ })
    }

    /// The rest after `date_trunc(`
    fn trunc(&mut self) -> Result<ExprKind> {
        let start = self.peek().span;
        let name = self.string("a unit, such as 'month'")?;
        let Some(unit) = Unit::ALL.into_iter().find(|u| u.name() == name) else {
            let units = Unit::ALL.map(|u| format!("'{}'", u.name())).join(", ");
            return Err(Diagnostic::new(start, format!("`date_trunc` does not support '{name}'")).note(format!("the units are {units}")));
        };
        self.expect_sym(",")?;
        let expr = Box::new(self.expr()?);
        self.expect_sym(")")?;
        Ok(ExprKind::Trunc { unit, expr })
    }

    /// The rest after `extract(`
    fn extract(&mut self) -> Result<ExprKind> {
        let name = self.ident("a part, such as `month`")?;
        let Some(part) = Part::ALL.into_iter().find(|p| p.name() == name.name) else {
            let parts = Part::ALL.map(|p| format!("`{}`", p.name())).join(", ");
            let e =
                Diagnostic::new(name.span, format!("`extract` does not support `{}`", name.name)).note(format!("the parts are {parts}"));
            return Err(if ["dow", "dayofweek", "weekday"].contains(&name.name.as_str()) {
                e.note("`isodow` is 1 for Monday and 7 for Sunday. Databases count `dow` in different ways")
            } else {
                e
            });
        };
        self.expect("from")?;
        let expr = Box::new(self.expr()?);
        self.expect_sym(")")?;
        Ok(ExprKind::Extract { part, expr })
    }

    /// The rest after `row_number(`, `rank(`, `dense_rank(`, `lag(` or `lead(`
    fn window_call(&mut self, name: &str) -> Result<ExprKind> {
        let func = match name {
            "row_number" => WindowFunc::RowNumber,
            "rank" | "dense_rank" => WindowFunc::Rank { dense: name != "rank" },
            _ => {
                let expr = self.expr()?;
                let mut by = 1;
                let mut default = None;
                if self.eat_sym(",") {
                    by = self.rows_away("a number of rows, at least 1")?;
                    if by == 0 {
                        return Err(Diagnostic::new(
                            self.toks[self.pos - 1].span,
                            format!("`{name}` needs at least 1 row"),
                        ));
                    }
                    if self.eat_sym(",") {
                        default = Some(self.expr()?);
                    }
                }
                let by = if name == "lag" { -by } else { by };
                WindowFunc::Shift { expr, by, default }
            }
        };
        self.expect_sym(")")?;
        self.over(func, name)
    }

    /// A number of rows in a window
    fn rows_away(&mut self, wanted: &str) -> Result<i64> {
        let Tok::Number(n) = &self.peek().tok else {
            return self.unexpected(wanted);
        };
        let n = n.parse().ok().filter(|n| *n <= 1_000_000);
        let n = n.ok_or_else(|| Diagnostic::new(self.peek().span, "the number of rows must be a whole number up to 1000000"))?;
        self.next();
        Ok(n)
    }

    /// `unbounded preceding`, `6 preceding`, `current row` and so on. None has no limit
    fn bound(&mut self, last: bool) -> Result<Option<i64>> {
        let start = self.peek().span;
        if self.eat("current") {
            self.expect("row")?;
            return Ok(Some(0));
        }
        let n = if self.eat("unbounded") {
            None
        } else {
            Some(self.rows_away("`unbounded`, `current row` or a number of rows")?)
        };
        let after = self.eat("following");
        if !after {
            self.expect("preceding")?;
        }
        if n.is_none() && after != last {
            return Err(Diagnostic::new(
                start,
                "these rows are in the wrong order. Write the earlier row first",
            ));
        }
        Ok(n.map(|n| if after { n } else { -n }))
    }

    fn order_key(&mut self) -> Result<OrderKey> {
        let expr = self.expr()?;
        let desc = self.eat("desc");
        if !desc {
            self.eat("asc");
        }
        let nulls_first = self.eat("nulls") && {
            let first = self.eat("first");
            if !first {
                self.expect("last")?;
            }
            first
        };
        Ok(OrderKey { expr, desc, nulls_first })
    }

    /// `over (...)` after the function `name`
    fn over(&mut self, func: WindowFunc, name: &str) -> Result<ExprKind> {
        self.expect("over")?;
        let open = self.expect_sym("(")?;
        let mut partition = vec![];
        if self.eat("partition") {
            self.expect("by")?;
            partition.push(self.expr()?);
            while self.eat_sym(",") {
                partition.push(self.expr()?);
            }
        }
        let aggregate = matches!(func, WindowFunc::Agg { .. });
        if !aggregate && self.at_sym(")") {
            return Err(Diagnostic::new(open.to(self.peek().span), format!("`{name}()` needs `order by`"))
                .note("without an order, it is not fixed which row comes first"));
        }
        let mut order = vec![];
        if !self.at_sym(")") {
            self.expect("order")?;
            self.expect("by")?;
            order.push(self.order_key()?);
            while self.eat_sym(",") {
                order.push(self.order_key()?);
            }
        }
        let start = self.peek().span;
        let mut frame = None;
        if self.at("range") || self.at("groups") {
            return Err(Diagnostic::new(start, "only `rows between ... and ...` is supported here")
                .note("without it, a running total adds all rows up to the current one and those with the same order, which is `range between unbounded preceding and current row`"));
        }
        if self.eat("rows") {
            let (from, to) = if self.eat("between") {
                let from = self.bound(false)?;
                self.expect("and")?;
                (from, self.bound(true)?)
            } else {
                (self.bound(false)?, Some(0))
            };
            let span = start.to(self.toks[self.pos - 1].span);
            if !aggregate {
                return Err(Diagnostic::new(span, format!("`{name}()` cannot have `rows`")));
            }
            if from.zip(to).is_some_and(|(a, b)| a > b) {
                return Err(Diagnostic::new(
                    span,
                    "these rows are in the wrong order. Write the earlier row first",
                ));
            }
            frame = Some(Frame { from, to });
        }
        self.expect_sym(")")?;
        // All rows, so the order does not matter
        if frame == Some(Frame { from: None, to: None }) {
            (frame, order) = (None, vec![]);
        }
        Ok(ExprKind::Window(Box::new(Window {
            func,
            partition,
            order,
            frame,
        })))
    }

    /// The rest of a call of a user-defined function, after the `(`
    pub(super) fn args(&mut self, name: Ident) -> Result<ExprKind> {
        let mut args = vec![];
        while !self.at_sym(")") {
            if !args.is_empty() {
                self.expect_sym(",")?;
            }
            args.push(self.expr()?);
        }
        self.expect_sym(")")?;
        if self.at("over") || self.at("filter") {
            return self.unexpected("");
        }
        Ok(ExprKind::Call { name, args })
    }

    fn filter(&mut self) -> Result<Option<Expr>> {
        if !self.eat("filter") {
            return Ok(None);
        }
        self.expect_sym("(")?;
        self.expect("where")?;
        let filter = self.expr()?;
        self.expect_sym(")")?;
        Ok(Some(filter))
    }

    fn string_agg(&mut self, start: Span) -> Result<ExprKind> {
        let distinct = self.eat("distinct");
        let arg = self.expr()?;
        self.expect_sym(",")?;
        let Tok::Str(separator) = self.peek().tok.clone() else {
            return self.unexpected("the text to put between the values, such as `', '`");
        };
        self.next();
        if self.at_sym(")") {
            return Err(Diagnostic::new(
                start.to(self.peek().span),
                "`string_agg` needs `order by`, such as `string_agg(name, ', ' order by name)`",
            )
            .note("without an order, the result can change on each run even if the data is the same"));
        }
        self.expect("order")?;
        self.expect("by")?;
        let mut order = vec![self.order_key()?];
        while self.eat_sym(",") {
            order.push(self.order_key()?);
        }
        self.expect_sym(")")?;
        let filter = self.filter()?;
        if self.at("over") {
            return Err(Diagnostic::new(self.peek().span, "`string_agg` cannot be used with `over`")
                .note("use it with GROUP BY in a WITH, and join the result"));
        }
        Ok(ExprKind::StringAgg(Box::new(StringAgg {
            distinct,
            arg,
            separator,
            order,
            filter,
        })))
    }

    pub(super) fn call(&mut self, name: &str, start: Span) -> Result<ExprKind> {
        if matches!(name, "row_number" | "rank" | "dense_rank" | "lag" | "lead") {
            return self.window_call(name);
        }
        let func = match name {
            "sum" => AggFunc::Sum,
            "count" => AggFunc::Count,
            "min" => AggFunc::Min,
            "max" => AggFunc::Max,
            "avg" => AggFunc::Avg,
            "coalesce" => {
                let mut v = vec![self.expr()?];
                while self.eat_sym(",") {
                    v.push(self.expr()?);
                }
                self.expect_sym(")")?;
                return Ok(ExprKind::Coalesce(v));
            }
            "string_agg" => return self.string_agg(start),
            "date_trunc" => return self.trunc(),
            "extract" => return self.extract(),
            "today" => {
                let zone = self.zone()?;
                self.expect_sym(")")?;
                return Ok(ExprKind::Today(zone));
            }
            "start_of_day" => {
                let expr = Box::new(self.expr()?);
                self.expect_sym(",")?;
                let zone = self.zone()?;
                self.expect_sym(")")?;
                return Ok(ExprKind::StartOfDay { expr, zone });
            }
            "cast" | "try_cast" => {
                let expr = Box::new(self.expr()?);
                self.expect("as")?;
                let (ty, _) = self.ty("a type", false)?;
                self.expect_sym(")")?;
                return Ok(ExprKind::Cast {
                    expr,
                    ty,
                    safe: name == "try_cast",
                });
            }
            _ => {
                return self.args(Ident {
                    name: name.into(),
                    raw: self.src[start.start..start.end].into(),
                    span: start,
                });
            }
        };
        let (distinct, arg) = if func == AggFunc::Count && self.eat_sym("*") {
            (false, None)
        } else {
            (self.eat("distinct"), Some(Box::new(self.expr()?)))
        };
        self.expect_sym(")")?;
        let filter = self.filter()?.map(Box::new);
        if self.at("over") {
            if distinct {
                return Err(Diagnostic::new(start.to(self.peek().span), "`distinct` cannot be used with `over`")
                    .note("remove the duplicates in a WITH first"));
            }
            let (arg, filter) = (arg.map(|x| *x), filter.map(|x| *x));
            return self.over(WindowFunc::Agg { func, arg, filter }, name);
        }
        if self.at("filter") {
            return self.unexpected("");
        }
        Ok(ExprKind::Agg {
            func,
            distinct,
            arg,
            filter,
        })
    }
}

/// An operator that is a function to the rest of the program
fn operator(name: &str, at: Span, l: Expr, r: Expr) -> Expr {
    Expr {
        span: l.span.to(r.span),
        kind: ExprKind::Call {
            name: Ident {
                name: name.into(),
                raw: name.into(),
                span: at,
            },
            args: vec![l, r],
        },
    }
}

fn bin(op: BinOp, l: Expr, r: Expr) -> Expr {
    Expr {
        span: l.span.to(r.span),
        kind: ExprKind::Binary(op, Box::new(l), Box::new(r)),
    }
}
