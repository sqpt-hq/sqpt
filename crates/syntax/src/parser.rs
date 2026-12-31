use crate::ast::*;
use crate::lexer::{Tok, Token, lex};
use crate::{Dec, Diagnostic, Result, Span};

/// Words that cannot be used as names.
const RESERVED: &[&str] = &[
    "select",
    "from",
    "where",
    "group",
    "by",
    "having",
    "with",
    "as",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "outer",
    "on",
    "and",
    "or",
    "not",
    "null",
    "is",
    "in",
    "between",
    "case",
    "when",
    "then",
    "else",
    "end",
    "distinct",
    "true",
    "false",
    "union",
    "intersect",
    "except",
    "order",
    "limit",
    "offset",
    "grain",
    "ensures",
    "tested",
    "because",
    "implies",
    "natural",
    "using",
    "exists",
    "like",
    "ilike",
    "window",
    "qualify",
    "all",
    "any",
    "some",
    "over",
    "filter",
    "lateral",
];

/// Parses one file. `file` is the number stored in the positions.
pub fn parse(file: usize, src: &str) -> Result<Vec<Item>> {
    let toks = lex(file, src)?;
    let mut p = Parser {
        src,
        toks,
        pos: 0,
        depth: 0,
    };
    let mut items = vec![];
    while p.peek().tok != Tok::Eof {
        items.push(p.item()?);
    }
    Ok(items)
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    depth: usize,
}

fn unsupported(word: &str) -> Option<&'static str> {
    Some(match word {
        "intersect" | "except" => "the set operations INTERSECT / EXCEPT are not supported",
        "order" => "ORDER BY is not supported. The rows of a model have no order",
        "limit" | "offset" => "LIMIT / OFFSET is not supported",
        "right" | "full" => "RIGHT / FULL JOIN is not supported",
        "natural" | "using" => "NATURAL JOIN / USING is not supported. Write the condition in ON",
        "over" | "window" | "qualify" => "the only supported window function is `row_number() over (...)`",
        "filter" => "FILTER on aggregates is not supported",
        "exists" | "any" | "some" => "subqueries are not supported. Give it a name with WITH",
        "like" | "ilike" => "LIKE is not supported",
        "lateral" => "LATERAL is not supported",
        _ => return None,
    })
}

impl Parser<'_> {
    fn peek(&self) -> &Token {
        &self.toks[self.pos]
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }
    fn next(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }
    fn at(&self, w: &str) -> bool {
        matches!(&self.peek().tok, Tok::Word(x) if x == w)
    }
    fn at_sym(&self, s: &str) -> bool {
        matches!(&self.peek().tok, Tok::Sym(x) if *x == s)
    }
    fn eat(&mut self, w: &str) -> bool {
        let y = self.at(w);
        if y {
            self.next();
        }
        y
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        let y = self.at_sym(s);
        if y {
            self.next();
        }
        y
    }
    fn unexpected<T>(&self, wanted: &str) -> Result<T> {
        let t = self.peek();
        let found = match &t.tok {
            Tok::Word(w) => {
                if let Some(m) = unsupported(w) {
                    return Err(Diagnostic::new(t.span, m));
                }
                format!("`{w}`")
            }
            Tok::Number(n) => format!("`{n}`"),
            Tok::Str(_) => "a string".into(),
            Tok::Sym(s) => format!("`{s}`"),
            Tok::Eof => "the end of the file".into(),
        };
        Err(Diagnostic::new(t.span, format!("expected {wanted}, but found {found}")))
    }
    fn expect(&mut self, w: &str) -> Result<Span> {
        if self.at(w) {
            Ok(self.next().span)
        } else {
            self.unexpected(&format!("`{w}`"))
        }
    }
    fn expect_sym(&mut self, s: &str) -> Result<Span> {
        if self.at_sym(s) {
            Ok(self.next().span)
        } else {
            self.unexpected(&format!("`{s}`"))
        }
    }
    fn ident(&mut self, what: &str) -> Result<Ident> {
        if let Tok::Word(w) = &self.peek().tok
            && !RESERVED.contains(&w.as_str())
        {
            let name = w.clone();
            let span = self.next().span;
            return Ok(Ident {
                name,
                raw: self.src[span.start..span.end].into(),
                span,
            });
        }
        if let Tok::Word(w) = &self.peek().tok
            && unsupported(w).is_none()
        {
            return Err(Diagnostic::new(
                self.peek().span,
                format!("expected {what}, but `{w}` is a reserved word"),
            ));
        }
        self.unexpected(what)
    }
    /// Whether a path such as `../raw/orders`, `./daily/orders` or `/raw/orders` starts here
    fn at_path(&self) -> bool {
        let dots = (0..2).take_while(|i| *self.peek_at(*i) == Tok::Sym(".")).count();
        *self.peek_at(dots) == Tok::Sym("/")
    }
    /// A name in the same directory, or the path of a name in another directory
    fn path(&mut self, what: &str) -> Result<Ident> {
        if !self.at_path() {
            let name = self.ident(what)?;
            if self.at_sym("/") && matches!(self.peek_at(1), Tok::Word(_)) {
                return Err(
                    Diagnostic::new(name.span.to(self.peek().span), "a path starts with `./`, `../` or `/`")
                        .note(format!("for a directory below this one, write `./{}/...`", name.raw)),
                );
            }
            return Ok(name);
        }
        let start = self.peek().span;
        let mut last = Span { end: start.start, ..start };
        loop {
            if self.at_sym(".") {
                for _ in 0..2 {
                    if self.at_sym(".") {
                        self.follows(last)?;
                        last = self.next().span;
                    }
                }
            } else if matches!(self.peek().tok, Tok::Word(_)) && *self.peek_at(1) == Tok::Sym("/") {
                // Directories can have the name of a reserved word
                self.follows(last)?;
                last = self.next().span;
            } else if !self.at_sym("/") || last.end != start.start {
                self.follows(last)?;
                last = self.ident(what)?.span;
                break;
            }
            self.follows(last)?;
            last = self.expect_sym("/")?;
        }
        let span = start.to(last);
        let raw = &self.src[span.start..span.end];
        Ok(Ident {
            name: raw.to_ascii_lowercase(),
            raw: raw.into(),
            span,
        })
    }
    /// The parts of a path must not have spaces between them, so that they do not look like a division
    fn follows(&self, last: Span) -> Result<()> {
        if self.peek().span.start == last.end {
            return Ok(());
        }
        Err(Diagnostic::new(last.to(self.peek().span), "a path cannot contain spaces"))
    }
    fn string(&mut self, what: &str) -> Result<String> {
        if let Tok::Str(s) = &self.peek().tok {
            let s = s.clone();
            self.next();
            return Ok(s);
        }
        self.unexpected(what)
    }
    fn ident_list(&mut self, what: &str) -> Result<Vec<Ident>> {
        let mut v = vec![self.ident(what)?];
        while self.eat_sym(",") {
            v.push(self.ident(what)?);
        }
        Ok(v)
    }

    fn item(&mut self) -> Result<Item> {
        if self.eat("source") {
            Ok(Item::Source(self.source()?))
        } else if self.eat("model") {
            Ok(Item::Model(self.model()?))
        } else if self.eat("function") {
            Ok(Item::Function(self.function()?))
        } else {
            self.unexpected("`source`, `model` or `function`")
        }
    }

    fn source(&mut self) -> Result<Source> {
        let name = self.ident("a source name")?;
        self.expect("from")?;
        let mut table = vec![self.ident("a table name")?];
        while self.eat_sym(".") {
            table.push(self.ident("a table name")?);
        }
        if table.len() > 3 {
            return Err(Diagnostic::new(
                table[0].span,
                "a table name can have at most three parts: `database.schema.table`",
            ));
        }
        self.expect_sym("(")?;
        let mut columns = vec![self.column_def()?];
        while self.eat_sym(",") {
            columns.push(self.column_def()?);
        }
        self.expect_sym(")")?;
        let mut descriptions = Descriptions::default();
        while self.description(&mut descriptions)? {}
        if !self.at("grain") {
            return Err(Diagnostic::new(name.span, format!("source `{}` has no grain", name.name))
                .note("declare what one row represents with `grain column`. If you do not know, write `grain unknown`"));
        }
        let start = self.next().span;
        let unknown =
            self.at("unknown") && (*self.peek_at(1) == Tok::Sym(";") || matches!(self.peek_at(1), Tok::Word(w) if w == "description"));
        let grain = if unknown {
            self.next();
            None
        } else {
            Some(self.ident_list("a grain column")?)
        };
        let grain_span = start.to(self.prev_span());
        while self.description(&mut descriptions)? {}
        self.expect_sym(";")?;
        Ok(Source {
            name,
            table,
            columns,
            grain,
            grain_span,
            descriptions,
        })
    }

    /// `float` is the type of divisions and avg, so it can be written only in functions
    fn ty(&mut self, what: &str, float: bool) -> Result<(Type, Span)> {
        let t = self.ident(what)?;
        let ty = match t.name.as_str() {
            "int" => Type::Int,
            "decimal" => Type::Decimal,
            "text" => Type::Text,
            "date" => Type::Date,
            "bool" => Type::Bool,
            "float" if float => Type::Float,
            o => {
                return Err(Diagnostic::new(t.span, format!("type `{o}` is not supported")).note(format!(
                    "the supported types are int / decimal / text / date / bool{}",
                    if float { " / float" } else { "" }
                )));
            }
        };
        if self.at_sym("(") {
            return Err(Diagnostic::new(
                self.peek().span,
                "precision and scale are not supported. Write just `decimal`",
            ));
        }
        Ok((ty, t.span))
    }

    fn function(&mut self) -> Result<Function> {
        let name = self.ident("a function name")?;
        self.expect_sym("(")?;
        let mut params = vec![];
        while !self.at_sym(")") {
            if !params.is_empty() {
                self.expect_sym(",")?;
            }
            let p = self.ident("a parameter name")?;
            params.push((p, self.ty("a parameter type", true)?.0));
            if self.at("not") || self.at("check") {
                return Err(Diagnostic::new(self.peek().span, "parameters cannot have `not null` or `check`")
                    .note("put conditions on parameters in a contract: `ensures condition implies result ...`"));
            }
        }
        self.expect_sym(")")?;
        self.expect("returns")?;
        let (returns, returns_span) = self.ty("a result type", true)?;
        let contract = self.contract()?;
        self.expect("as")?;
        if self.at("select") || self.at("with") {
            return Err(Diagnostic::new(
                self.peek().span,
                "a function can only contain a calculation that returns one value, not a `select`",
            ));
        }
        let body = self.expr()?;
        self.expect_sym(";")?;
        Ok(Function {
            name,
            params,
            returns,
            returns_span,
            contract,
            body,
        })
    }

    fn column_def(&mut self) -> Result<ColumnDef> {
        let name = self.ident("a column name")?;
        let ty = self.ty("a column type", false)?.0;
        let (mut not_null, mut check, mut references, mut description) = (None, None, None, None);
        loop {
            if self.at("not") && not_null.is_none() {
                let s = self.next().span;
                not_null = Some(s.to(self.expect("null")?));
            } else if self.at("check") && check.is_none() {
                self.next();
                self.expect_sym("(")?;
                check = Some(self.expr()?);
                self.expect_sym(")")?;
            } else if self.at("references") && references.is_none() {
                references = self.reference()?;
            } else if self.at("description") && description.is_none() {
                self.next();
                description = Some(self.description_text()?);
            } else {
                break;
            }
        }
        Ok(ColumnDef {
            name,
            ty,
            not_null,
            check,
            references,
            description,
        })
    }

    /// `references table [(column)]`, if it is there
    fn reference(&mut self) -> Result<Option<Reference>> {
        let start = self.peek().span;
        if !self.eat("references") {
            return Ok(None);
        }
        let table = self.path("the name of a source or model")?;
        let mut column = None;
        if self.eat_sym("(") {
            column = Some(self.ident("a column name")?);
            if self.at_sym(",") {
                return Err(Diagnostic::new(
                    self.peek().span,
                    "`references` with several columns is not supported",
                ));
            }
            self.expect_sym(")")?;
        }
        Ok(Some(Reference {
            table,
            column,
            span: start.to(self.prev_span()),
        }))
    }

    fn model(&mut self) -> Result<Model> {
        let name = self.ident("a model name")?;
        let mut table = None;
        if self.eat("materialization") {
            table = Some(self.at("table"));
            if !self.eat("table") && !self.eat("view") {
                return self.unexpected("`view` or `table`");
            }
        }
        let contract = self.contract()?;
        if self.at("materialization") {
            return Err(Diagnostic::new(
                self.peek().span,
                "write `materialization` only once, right after the model name",
            ));
        }
        self.expect("as")?;
        let query = self.query()?;
        self.expect_sym(";")?;
        Ok(Model {
            name,
            table,
            contract,
            query,
        })
    }

    fn because(&mut self) -> Result<String> {
        if !self.at("because") {
            return self.unexpected("a reason for `tested` (`because 'reason'`)");
        }
        self.next();
        let span = self.peek().span;
        let s = self.string("a string with the reason")?;
        if s.trim().is_empty() {
            return Err(Diagnostic::new(span, "the reason in `because` is empty"));
        }
        Ok(s)
    }

    /// `B`, `A implies B` or `column references table`
    fn claim(&mut self) -> Result<(Option<Expr>, Expr, Option<Reference>)> {
        let e = self.expr()?;
        if let Some(r) = self.reference()? {
            return Ok((None, e, Some(r)));
        }
        if !self.eat("implies") {
            return Ok((None, e, None));
        }
        let then = self.expr()?;
        if self.at("implies") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`implies` cannot be chained. Write separate contracts",
            ));
        }
        if self.at("references") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`references` cannot be used with `implies`. Rows where the column is NULL are not checked",
            ));
        }
        Ok((Some(e), then, None))
    }

    fn description_text(&mut self) -> Result<String> {
        let span = self.peek().span;
        let s = self.string("a string with the description")?;
        if s.trim().is_empty() {
            return Err(Diagnostic::new(span, "the description is empty"));
        }
        Ok(s)
    }

    /// Reads one `description`, if it is there
    fn description(&mut self, out: &mut Descriptions) -> Result<bool> {
        let start = self.peek().span;
        if !self.eat("description") {
            return Ok(false);
        }
        if matches!(self.peek().tok, Tok::Str(_)) {
            let text = self.description_text()?;
            if out.table.replace(text).is_some() {
                return Err(Diagnostic::new(start, "there are two descriptions of the same thing")
                    .note("to describe a column, write `description column 'text'`"));
            }
        } else {
            let column = self.ident("a string, or a column name")?;
            out.columns.push((column, self.description_text()?));
        }
        Ok(true)
    }

    fn contract(&mut self) -> Result<Contract> {
        let mut grain = None;
        let mut descriptions = Descriptions::default();
        let mut claims = vec![];
        loop {
            let start = self.peek().span;
            if self.description(&mut descriptions)? {
            } else if self.at("grain") {
                if grain.is_some() {
                    return Err(Diagnostic::new(start, "grain is declared twice"));
                }
                self.next();
                let columns = self.ident_list("a grain column")?;
                let tested = if self.at("tested") && *self.peek_at(1) == Tok::Word("because".into()) {
                    self.next();
                    Some(self.because()?)
                } else {
                    None
                };
                grain = Some(Grain {
                    columns,
                    tested,
                    span: start.to(self.prev_span()),
                });
            } else if self.eat("ensures") {
                let (when, expr, references) = self.claim()?;
                claims.push(Claim {
                    when,
                    expr,
                    references,
                    tested: None,
                    span: start.to(self.prev_span()),
                });
            } else if self.eat("tested") {
                let (when, expr, references) = self.claim()?;
                let reason = self.because()?;
                claims.push(Claim {
                    when,
                    expr,
                    references,
                    tested: Some(reason),
                    span: start.to(self.prev_span()),
                });
            } else {
                return Ok(Contract {
                    grain,
                    claims,
                    descriptions,
                });
            }
        }
    }

    fn query(&mut self) -> Result<Query> {
        let mut ctes = vec![];
        if self.eat("with") {
            if self.at("recursive") {
                return Err(Diagnostic::new(self.peek().span, "recursive WITH is not supported"));
            }
            loop {
                let name = self.ident("a CTE name")?;
                let contract = self.contract()?;
                self.expect("as")?;
                self.expect_sym("(")?;
                let body = self.body()?;
                self.expect_sym(")")?;
                ctes.push(Cte { name, contract, body });
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(Query { ctes, body: self.body()? })
    }

    fn body(&mut self) -> Result<Body> {
        let mut selects = vec![self.select()?];
        let mut kind = None;
        while self.at("union") {
            let span = self.next().span;
            let all = self.eat("all");
            if !all {
                self.eat("distinct");
            }
            if kind.is_some_and(|k| k != all) {
                return Err(
                    Diagnostic::new(span, "`union` and `union all` cannot be mixed in one list of SELECTs")
                        .note("move the SELECTs to combine first into a WITH"),
                );
            }
            kind = Some(all);
            selects.push(self.select()?);
        }
        Ok(Body {
            selects,
            all: kind.unwrap_or(true),
        })
    }

    fn select(&mut self) -> Result<Select> {
        if self.at("with") {
            return Err(Diagnostic::new(self.peek().span, "nested WITH is not supported"));
        }
        let start = self.expect("select")?;
        let distinct = self.eat("distinct");
        if distinct && self.at("on") {
            return Err(Diagnostic::new(self.peek().span, "DISTINCT ON is not supported"));
        }
        let mut items = vec![self.select_item()?];
        while self.eat_sym(",") {
            items.push(self.select_item()?);
        }
        self.expect("from")?;
        let from = self.table_ref()?;
        let mut joins = vec![];
        loop {
            let kind = if self.at("join") || self.at("inner") {
                self.eat("inner");
                JoinKind::Inner
            } else if self.eat("left") {
                self.eat("outer");
                JoinKind::Left
            } else if self.eat("cross") {
                JoinKind::Cross
            } else if self.at_sym(",") {
                return Err(Diagnostic::new(
                    self.peek().span,
                    "joining tables with a comma is not supported. Use JOIN",
                ));
            } else {
                break;
            };
            self.expect("join")?;
            let table = self.table_ref()?;
            let on = if kind == JoinKind::Cross {
                None
            } else {
                self.expect("on")?;
                Some(self.expr()?)
            };
            joins.push(Join { kind, table, on });
        }
        let where_ = if self.eat("where") { Some(self.expr()?) } else { None };
        let mut group_by = vec![];
        if self.eat("group") {
            self.expect("by")?;
            loop {
                if self.at("all") {
                    return Err(Diagnostic::new(self.peek().span, "GROUP BY ALL is not supported"));
                }
                if matches!(self.peek().tok, Tok::Number(_)) {
                    return Err(Diagnostic::new(
                        self.peek().span,
                        "GROUP BY with a position number is not supported. Write the column name",
                    ));
                }
                group_by.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let having = if self.eat("having") { Some(self.expr()?) } else { None };
        let span = start.to(self.prev_span());
        if !self.at_sym(")") && !self.at_sym(";") && !self.at("union") {
            return self.unexpected("the rest of the SELECT or its end (`;` or `)`)");
        }
        Ok(Select {
            distinct,
            items,
            from,
            joins,
            where_,
            group_by,
            having,
            span,
        })
    }

    fn select_item(&mut self) -> Result<SelectItem> {
        if self.at_sym("*") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`select *` is not supported. Write the column names",
            ));
        }
        let expr = self.expr()?;
        let alias = if self.eat("as") || matches!(&self.peek().tok, Tok::Word(w) if !RESERVED.contains(&w.as_str())) {
            Some(self.ident("a column alias")?)
        } else {
            None
        };
        Ok(SelectItem { expr, alias })
    }

    fn table_ref(&mut self) -> Result<TableRef> {
        if self.at_sym("(") {
            return Err(Diagnostic::new(
                self.peek().span,
                "subqueries are not supported. Give it a name with WITH",
            ));
        }
        let name = self.path("the name of a source / model / CTE")?;
        if self.at_sym(".") {
            return Err(
                Diagnostic::new(name.span.to(self.peek().span), "tables in the database cannot be used directly")
                    .note("declare it with `source name from schema.table (...)` and use that name"),
            );
        }
        if self.at_sym("(") {
            return Err(Diagnostic::new(name.span, "functions that return a table are not supported"));
        }
        let alias = if self.eat("as") || matches!(&self.peek().tok, Tok::Word(w) if !RESERVED.contains(&w.as_str())) {
            self.ident("a table alias")?
        } else {
            // Without the directories
            let last = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
            Ident {
                name: last(&name.name),
                raw: last(&name.raw),
                span: name.span,
            }
        };
        Ok(TableRef { name, alias })
    }

    // Precedence: or < and < not < comparison < + - < * / < unary minus

    fn expr(&mut self) -> Result<Expr> {
        self.depth += 1;
        if self.depth > 100 {
            return Err(Diagnostic::new(self.peek().span, "this expression is nested too deeply"));
        }
        let mut l = self.and()?;
        while self.eat("or") {
            l = bin(BinOp::Or, l, self.and()?);
        }
        self.depth -= 1;
        Ok(l)
    }

    fn and(&mut self) -> Result<Expr> {
        let mut l = self.not()?;
        while self.eat("and") {
            l = bin(BinOp::And, l, self.not()?);
        }
        Ok(l)
    }

    fn not(&mut self) -> Result<Expr> {
        let mut nots = vec![];
        while self.at("not") {
            nots.push(self.next().span);
        }
        let mut e = self.comparison()?;
        for s in nots.into_iter().rev() {
            e = Expr {
                span: s.to(e.span),
                kind: ExprKind::Not(Box::new(e)),
            };
        }
        Ok(e)
    }

    fn cmp_op(&self) -> Option<BinOp> {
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

    fn comparison(&mut self) -> Result<Expr> {
        let l = self.additive()?;
        let e = if let Some(op) = self.cmp_op() {
            self.next();
            bin(op, l, self.additive()?)
        } else if self.eat("is") {
            let negated = self.eat("not");
            if self.at("distinct") || self.at("true") || self.at("false") {
                return Err(Diagnostic::new(self.peek().span, "only `null` or `not null` can follow `is`"));
            }
            let end = self.expect("null")?;
            Expr {
                span: l.span.to(end),
                kind: ExprKind::IsNull {
                    expr: Box::new(l),
                    negated,
                },
            }
        } else {
            let negated =
                self.at("not") && matches!(self.peek_at(1), Tok::Word(w) if w == "in" || w == "between" || w == "like" || w == "ilike");
            if negated {
                self.next();
            }
            if self.eat("in") {
                self.expect_sym("(")?;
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
                let lo = self.additive()?;
                self.expect("and")?;
                let hi = self.additive()?;
                Expr {
                    span: l.span.to(hi.span),
                    kind: ExprKind::Between {
                        expr: Box::new(l),
                        lo: Box::new(lo),
                        hi: Box::new(hi),
                        negated,
                    },
                }
            } else if negated {
                return self.unexpected("`in` or `between`");
            } else {
                return Ok(l);
            }
        };
        if self.cmp_op().is_some() || self.at("is") || self.at("in") || self.at("between") {
            return Err(Diagnostic::new(self.peek().span, "comparisons cannot be chained. Add parentheses"));
        }
        Ok(e)
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut l = self.multiplicative()?;
        loop {
            let op = if self.eat_sym("+") {
                BinOp::Add
            } else if self.eat_sym("-") {
                BinOp::Sub
            } else {
                return Ok(l);
            };
            l = bin(op, l, self.multiplicative()?);
        }
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                BinOp::Mul
            } else if self.eat_sym("/") {
                BinOp::Div
            } else {
                return Ok(l);
            };
            l = bin(op, l, self.unary()?);
        }
    }

    fn unary(&mut self) -> Result<Expr> {
        let mut negs = vec![];
        while self.at_sym("-") {
            negs.push(self.next().span);
        }
        let mut e = self.primary()?;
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

    fn primary(&mut self) -> Result<Expr> {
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
                    return Err(Diagnostic::new(start, "subqueries are not supported. Give it a name with WITH"));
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
                "select" => {
                    return Err(Diagnostic::new(start, "subqueries are not supported. Give it a name with WITH"));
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
                _ if *self.peek_at(1) == Tok::Sym("(") && unsupported(&w).is_none() => {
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

    fn case(&mut self) -> Result<ExprKind> {
        let operand = if self.at("when") { None } else { Some(self.expr()?) };
        let mut whens = vec![];
        while self.eat("when") {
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
        }
        if whens.is_empty() {
            return self.unexpected("`when` ");
        }
        let else_ = if self.eat("else") { Some(Box::new(self.expr()?)) } else { None };
        self.expect("end")?;
        Ok(ExprKind::Case { whens, else_ })
    }

    /// The rest after `row_number(`
    fn row_number(&mut self) -> Result<ExprKind> {
        self.expect_sym(")")?;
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
        if self.at_sym(")") {
            return Err(Diagnostic::new(open.to(self.peek().span), "`row_number()` needs `order by`")
                .note("without an order, it is not fixed which row gets number 1"));
        }
        self.expect("order")?;
        self.expect("by")?;
        let mut order = vec![];
        loop {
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
            order.push(OrderKey { expr, desc, nulls_first });
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_sym(")")?;
        Ok(ExprKind::RowNumber { partition, order })
    }

    /// The rest of a call of a user-defined function, after the `(`
    fn args(&mut self, name: Ident) -> Result<ExprKind> {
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

    fn call(&mut self, name: &str, start: Span) -> Result<ExprKind> {
        if name == "row_number" {
            return self.row_number();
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
        if self.at("over") || self.at("filter") {
            return self.unexpected("");
        }
        Ok(ExprKind::Agg { func, distinct, arg })
    }
}

fn bin(op: BinOp, l: Expr, r: Expr) -> Expr {
    Expr {
        span: l.span.to(r.span),
        kind: ExprKind::Binary(op, Box::new(l), Box::new(r)),
    }
}

/// Whether it is a date from year 1 to 9999 in the form `YYYY-MM-DD`
pub fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return false;
    }
    let (y, m, d): (u32, u32, u32) = (s[..4].parse().unwrap(), s[5..7].parse().unwrap(), s[8..].parse().unwrap());
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 => 28 + leap as u32,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    y >= 1 && d >= 1 && d <= days
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(q: &str) -> String {
        let src = format!("model m grain id as {q};");
        parse(0, &src).expect_err(q).message
    }

    #[test]
    fn rejects_unsupported_syntax() {
        for (q, want) in [
            ("select id from a intersect select id from b", "set operations"),
            (
                "select id from a union select id from b union all select id from c",
                "cannot be mixed",
            ),
            ("select id from a order by id", "ORDER BY"),
            ("select id from a limit 1", "LIMIT"),
            ("select id from a right join b on a.id = b.id", "RIGHT"),
            ("select id from a full join b on a.id = b.id", "RIGHT"),
            ("select id from a natural join b", "NATURAL"),
            ("select id from a join b using (id)", "USING"),
            ("select id from a, b", "comma"),
            ("select id from (select id from a) x", "subqueries"),
            ("select id from a where id in (select id from b)", "subqueries"),
            ("select id from a where exists (select id from b)", "subqueries"),
            ("select sum(id) over (partition by id) as s from a", "window function"),
            ("select sum(id) filter (where id > 1) as s from a", "FILTER"),
            ("select k from a group by 1", "position number"),
            ("select k from a group by all", "ALL"),
            ("select * from a", "select *"),
            ("select a.* from a", "column names"),
            ("select distinct on (k) k from a", "DISTINCT ON"),
            ("select k from raw.a", "source"),
            ("select k from a where k like 'x'", "LIKE"),
            ("select k from a where k not like 'x'", "LIKE"),
            ("select k from a where k = 1 = 2", "chained"),
            ("select k from a where k is true", "is"),
            ("select k from {{ name }}", "templates are not supported"),
            ("select \"k\" from a", "quoted"),
            ("select k from a where d = date '2025-02-29'", "date"),
            ("select k || 'x' as k from a", "character"),
            ("select k % 2 as k from a", "character"),
            ("select 1e5 as k from a", "number"),
            ("select k::int as k from a", "character"),
            ("with recursive x as (select k from a) select k from x", "recursive"),
        ] {
            let m = err(q);
            let p = parse(0, &format!("model m grain id as {q};")).unwrap_err();
            assert!(m.contains(want) || p.notes.iter().any(|n| n.contains(want)), "{q}: {m}");
        }
    }

    #[test]
    fn paths() {
        let parse = |s: &str| super::parse(0, &format!("model m grain id as {s};"));
        let from = |s: &str| {
            let Item::Model(m) = parse(&format!("select id from {s}")).unwrap().remove(0) else {
                panic!("not a model")
            };
            let t = m.query.body.selects[0].from.clone();
            (t.name.name, t.alias.name)
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(from("../Sources/orders"), pair("../sources/orders", "orders"));
        assert_eq!(from("/a/orders as o"), pair("/a/orders", "o"));
        assert_eq!(from("./group/../../x"), pair("./group/../../x", "x"));
        for ok in ["a / b", "a/b", "a / ../f/g(b) / 2", "/f/g(a)/b", "../f/g()", "a/ /*c*/ b"] {
            parse(&format!("select {ok} as x from t")).unwrap_or_else(|e| panic!("{ok}: {}", e.message));
        }
        for (bad, want) in [
            ("a/b", "a path starts with"),
            ("../ a/b", "cannot contain spaces"),
            (".. /a/b", "cannot contain spaces"),
            ("../a /b", "cannot contain spaces"),
            ("../a//b", "expected"),
            (".../a", "expected"),
            ("../a/", "expected"),
            ("../..", "expected"),
            ("../a/select", "reserved word"),
        ] {
            let e = parse(&format!("select id from {bad}")).expect_err(bad);
            assert!(e.message.contains(want), "{bad}: {}", e.message);
        }
        assert!(
            parse("select ../a/b as x from t")
                .unwrap_err()
                .message
                .contains("to call a function")
        );
    }

    #[test]
    fn tested_requires_reason() {
        assert!(parse(0, "model m grain id tested x > 0 as select id from a;").is_err());
        assert!(parse(0, "model m grain id tested x > 0 because '' as select id from a;").is_err());
        assert!(
            parse(
                0,
                "model m grain id tested because 'r' tested x > 0 because 'q' as select id from a;"
            )
            .is_ok()
        );
    }

    #[test]
    fn precedence_and_spans() {
        let src = "model m grain id as select id from a where not x = 1 or y - 1 - 2 < 3 and z is null;";
        let Item::Model(m) = &parse(0, src).unwrap()[0] else { panic!() };
        let w = m.query.body.selects[0].where_.as_ref().unwrap();
        assert_eq!(&src[w.span.start..w.span.end], "not x = 1 or y - 1 - 2 < 3 and z is null");
        let ExprKind::Binary(BinOp::Or, l, r) = &w.kind else { panic!() };
        assert!(matches!(l.kind, ExprKind::Not(_)));
        let ExprKind::Binary(BinOp::And, l, _) = &r.kind else { panic!() };
        let ExprKind::Binary(BinOp::Lt, l, _) = &l.kind else { panic!() };
        assert_eq!(&src[l.span.start..l.span.end], "y - 1 - 2");
    }
}
