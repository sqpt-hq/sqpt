mod expr;

use crate::ast::*;
use crate::lexer::{Tok, Token, lex};
use crate::time::{Part, Unit, check_zone, parse_timestamp, parse_timestamptz};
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
        links: 0,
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
    /// The operators so far in the outermost expression. Each can make it one level deeper
    links: usize,
}

/// SQL that is not supported: what is wrong, and what to write instead
fn unsupported(word: &str) -> Option<(&'static str, Option<&'static str>)> {
    const TOP: &str =
        "for the first 10 rows, write `qualify row_number() over (order by amount desc) <= 10`. Otherwise, sort where the result is shown";
    Some(match word {
        "order" => ("ORDER BY is not supported. The rows of a model have no order", Some(TOP)),
        "limit" | "offset" => ("LIMIT / OFFSET is not supported. The rows of a model have no order", Some(TOP)),
        "right" => ("RIGHT JOIN is not supported. Swap the two tables and use a LEFT JOIN", None),
        "natural" => ("NATURAL JOIN is not supported. Write the columns with USING", None),
        "over" => (
            "OVER can only follow an aggregate function, `row_number`, `rank`, `dense_rank`, `lag` or `lead`",
            None,
        ),
        "window" => ("WINDOW is not supported. Write the rows in each OVER", None),
        "filter" => ("FILTER can only follow an aggregate function", None),
        "any" | "some" => ("subqueries are not supported. Give it a name with WITH", None),
        "lateral" => ("LATERAL is not supported", None),
        _ => return None,
    })
}

fn instead(span: Span, (message, note): (&str, Option<&str>)) -> Diagnostic {
    let d = Diagnostic::new(span, message);
    match note {
        Some(n) => d.note(n),
        None => d,
    }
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
                    return Err(instead(t.span, m));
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
        let (mut table, mut file) = (vec![], None);
        if matches!(self.peek().tok, Tok::Str(_)) {
            let path = self.string("a file")?;
            file = Some((path, self.prev_span()));
        } else {
            table.push(self.ident("a table name, or a file such as 'foods.csv'")?);
            while self.eat_sym(".") {
                table.push(self.ident("a table name")?);
            }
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
            file,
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
            "timestamp" => Type::Timestamp,
            "timestamptz" => Type::TimestampTz,
            "bool" => Type::Bool,
            "float" if float => Type::Float,
            o => {
                let same = match o {
                    "integer" | "bigint" | "smallint" | "tinyint" | "int64" | "int4" | "int8" | "hugeint" => Some("int"),
                    "numeric" | "number" | "bignumeric" | "float" | "double" | "real" | "float64" | "float8" => Some("decimal"),
                    "varchar" | "string" | "char" | "character" | "nvarchar" | "uuid" => Some("text"),
                    "datetime" | "timestamp_ntz" => Some("timestamp"),
                    "timestamp_tz" | "timestamp_ltz" => Some("timestamptz"),
                    "boolean" => Some("bool"),
                    _ => None,
                };
                let d = Diagnostic::new(t.span, format!("type `{o}` is not supported"));
                return Err(match same {
                    Some(same) => d.note(format!("write `{same}`")),
                    None => d.note(format!(
                        "the supported types are int / decimal / text / date / timestamp / timestamptz / bool{}",
                        if float { " / float" } else { "" }
                    )),
                });
            }
        };
        if self.at_sym("(") {
            return Err(Diagnostic::new(
                self.peek().span,
                format!("the number of digits is not supported here. Write just `{}`", ty.name()),
            )
            .note("only a `decimal` column of a source can have it, such as `decimal(12, 2)`"));
        }
        if ty == Type::Timestamp && (self.at("with") || self.at("without")) {
            return Err(Diagnostic::new(
                self.peek().span,
                "write `timestamptz` for a timestamp with time zone, and `timestamp` for one without",
            ));
        }
        Ok((ty, t.span))
    }

    /// The number of digits after `decimal`
    fn digits(&mut self) -> Result<(u32, u32)> {
        let start = self.expect_sym("(")?;
        let number = |p: &mut Self| match &p.peek().tok {
            Tok::Number(n) => {
                let n = n.parse::<u32>().ok();
                p.next();
                Ok(n)
            }
            _ => p.unexpected("a number of digits"),
        };
        let all = number(self)?;
        let places = if self.eat_sym(",") { number(self)? } else { Some(0) };
        let end = self.expect_sym(")")?;
        match (all, places) {
            (Some(all @ 1..=38), Some(places @ 0..=18)) if places <= all => Ok((all, places)),
            _ => Err(Diagnostic::new(
                start.to(end),
                "write the number of digits and how many of them are decimal places, such as `decimal(12, 2)`",
            )
            .note("at most 38 digits, and at most 18 decimal places")),
        }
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
        let (ty, digits) = if self.at("decimal") && *self.peek_at(1) == Tok::Sym("(") {
            self.next();
            (Type::Decimal, Some(self.digits()?))
        } else {
            (self.ty("a column type", false)?.0, None)
        };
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
                references = self.reference("references")?;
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
            digits,
            not_null,
            check,
            references,
            description,
        })
    }

    /// `references table [(column)]` or `covers table [(column)]`, if it is there
    fn reference(&mut self, word: &str) -> Result<Option<Reference>> {
        let start = self.peek().span;
        if !self.eat(word) {
            return Ok(None);
        }
        let table = self.path("the name of a source or model")?;
        let mut column = None;
        if self.eat_sym("(") {
            column = Some(self.ident("a column name")?);
            if self.at_sym(",") {
                return Err(Diagnostic::new(
                    self.peek().span,
                    format!("`{word}` with several columns is not supported"),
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

    /// `B`, `A implies B`, `column references table`, `column covers table` or `all table where condition`, without `tested` and the final position
    fn claim(&mut self) -> Result<Claim> {
        if self.at("unique") || self.at("primary") {
            return Err(Diagnostic::new(self.peek().span, "a contract cannot start with this word")
                .note("to say that a column has no duplicates, write `grain order_id` before the other contracts"));
        }
        if self.at("references") || self.at("covers") {
            return Err(Diagnostic::new(
                self.peek().span,
                "write the column first, such as `customer_id references customers`",
            ));
        }
        if self.at("not") && *self.peek_at(1) == Tok::Word("null".into()) {
            return Err(Diagnostic::new(
                self.peek().span,
                "write the column first, such as `customer_id is not null`",
            ));
        }
        let claim = |when, expr: Expr, references, all| Claim {
            when,
            span: expr.span,
            expr,
            references,
            covers: false,
            all,
            tested: None,
        };
        if self.eat("all") {
            let table = self.path("the name of a table in FROM")?;
            let span = table.span;
            let cond = if self.eat("where") {
                self.expr()?
            } else {
                Expr {
                    kind: ExprKind::Bool(true),
                    span,
                }
            };
            return Ok(claim(None, cond, None, Some(table)));
        }
        let e = self.expr()?;
        if let Some(r) = self.reference("references")? {
            return Ok(claim(None, e, Some(r), None));
        }
        if let Some(r) = self.reference("covers")? {
            return Ok(Claim {
                covers: true,
                ..claim(None, e, Some(r), None)
            });
        }
        if self.at("not") {
            return Err(Diagnostic::new(self.peek().span, "write `is not null` in a contract"));
        }
        if self.at_sym(",") {
            return Err(Diagnostic::new(self.peek().span, "contracts are not separated by commas")
                .note("write `ensures` before each one, or combine conditions with `and`"));
        }
        if !self.eat("implies") {
            return Ok(claim(None, e, None, None));
        }
        let then = self.expr()?;
        if self.at("implies") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`implies` cannot be chained. Write separate contracts",
            ));
        }
        if self.at("covers") {
            return Err(Diagnostic::new(self.peek().span, "`covers` cannot be used with `implies`"));
        }
        if self.at("references") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`references` cannot be used with `implies`. Rows where the column is NULL are not checked",
            ));
        }
        Ok(claim(Some(e), then, None, None))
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
                let claim = self.claim()?;
                claims.push(Claim {
                    span: start.to(self.prev_span()),
                    ..claim
                });
            } else if self.eat("tested") {
                let claim = self.claim()?;
                let reason = self.because()?;
                claims.push(Claim {
                    tested: Some(reason),
                    span: start.to(self.prev_span()),
                    ..claim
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
        while self.at_set_op() {
            let span = self.peek().span;
            let union = self.at("union");
            let mut op = match () {
                _ if union => SetOp::Union,
                _ if self.at("except") => SetOp::Except,
                _ => SetOp::Intersect,
            };
            self.next();
            if self.at("all") {
                if !union {
                    return Err(Diagnostic::new(
                        span.to(self.peek().span),
                        format!("`{0} all` is not supported. Use `{0}`, which also removes duplicates", op.name()),
                    ));
                }
                self.next();
                op = SetOp::UnionAll;
            } else {
                self.eat("distinct");
            }
            if let Some(k) = kind.filter(|k| *k != op) {
                let name = |op: SetOp| if op == SetOp::UnionAll { "union all" } else { op.name() };
                return Err(Diagnostic::new(
                    span,
                    format!("`{}` and `{}` cannot be mixed in one list of SELECTs", name(k), name(op)),
                )
                .note("move the SELECTs to combine first into a WITH"));
            }
            kind = Some(op);
            selects.push(self.select()?);
        }
        Ok(Body {
            selects,
            op: kind.unwrap_or(SetOp::UnionAll),
        })
    }

    fn at_set_op(&self) -> bool {
        self.at("union") || self.at("except") || self.at("intersect")
    }

    fn select(&mut self) -> Result<Select> {
        if self.at("with") {
            return Err(Diagnostic::new(self.peek().span, "nested WITH is not supported"));
        }
        let start = self.expect("select")?;
        let distinct = self.eat("distinct");
        if distinct && self.at("on") {
            return Err(Diagnostic::new(self.peek().span, "DISTINCT ON is not supported").note(
                "to keep one row for each customer, write `qualify row_number() over (partition by customer_id order by day desc) = 1`",
            ));
        }
        let mut items = vec![self.select_item()?];
        while self.at_sym(",") {
            let comma = self.next().span;
            if self.at("from") {
                return Err(Diagnostic::new(comma, "there is a comma after the last column. Remove it"));
            }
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
            } else if self.eat("full") {
                self.eat("outer");
                JoinKind::Full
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
            let (mut on, mut using) = (None, vec![]);
            if kind == JoinKind::Cross {
            } else if self.eat("using") {
                self.expect_sym("(")?;
                using = self.ident_list("a column name")?;
                self.expect_sym(")")?;
            } else if self.eat("on") {
                on = Some(self.expr()?);
            } else {
                return self.unexpected("`on` or `using`");
            }
            joins.push(Join { kind, table, on, using });
        }
        let where_ = if self.eat("where") { Some(self.expr()?) } else { None };
        let mut group_by = vec![];
        if self.eat("group") {
            self.expect("by")?;
            loop {
                if self.at("all") {
                    return Err(Diagnostic::new(
                        self.peek().span,
                        "GROUP BY ALL is not supported. Write the column names",
                    ));
                }
                if let Tok::Number(n) = &self.peek().tok {
                    let d = Diagnostic::new(
                        self.peek().span,
                        "GROUP BY with a position number is not supported. Write the column name",
                    );
                    let item = n.parse::<usize>().ok().and_then(|n| items.get(n.checked_sub(1)?));
                    let name = item.and_then(|i: &SelectItem| match &i.expr.kind {
                        _ if i.alias.is_some() => i.alias.as_ref(),
                        ExprKind::Column { name, .. } => Some(name),
                        _ => None,
                    });
                    return Err(match name {
                        Some(name) => d.note(format!("column {n} is `{}`", name.name)),
                        None => d,
                    });
                }
                group_by.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let having = if self.eat("having") { Some(self.expr()?) } else { None };
        let qualify = if self.eat("qualify") { Some(self.expr()?) } else { None };
        let span = start.to(self.prev_span());
        if !self.at_sym(")") && !self.at_sym(";") && !self.at_set_op() {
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
            qualify,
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
        let named = self.eat("as");
        if named
            && let Tok::Word(w) = &self.peek().tok
            && RESERVED.contains(&w.as_str())
        {
            return Err(Diagnostic::new(
                self.peek().span,
                format!("`{w}` is a reserved word, so it cannot be the name of a column"),
            ));
        }
        let alias = if named || matches!(&self.peek().tok, Tok::Word(w) if !RESERVED.contains(&w.as_str())) {
            Some(self.ident("a column alias")?)
        } else {
            None
        };
        Ok(SelectItem { expr, alias })
    }

    fn table_ref(&mut self) -> Result<TableRef> {
        if self.at_sym("(") {
            return Err(
                Diagnostic::new(self.peek().span, "subqueries are not supported. Give it a name with WITH")
                    .note("write `with totals grain customer_id as (select ...) select ... from totals`"),
            );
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

    /// The rest of `(select ...)` in an `exists` or `in`, after the opening parenthesis
    fn subquery(&mut self) -> Result<Subquery> {
        const NOTE: &str = "move the rest into a WITH, and read that here";
        self.expect("select")?;
        // Repeated rows make no difference
        self.eat("distinct");
        let item = if self.eat_sym("*") { None } else { Some(self.expr()?) };
        if self.at_sym(",") {
            return Err(Diagnostic::new(
                self.peek().span,
                "a SELECT in `exists` or `in` has only one column",
            ));
        }
        self.expect("from")?;
        let table = self.table_ref()?;
        let where_ = if self.eat("where") { Some(self.expr()?) } else { None };
        if !self.at_sym(")") {
            return match &self.peek().tok {
                Tok::Word(_) | Tok::Sym(",") => {
                    Err(Diagnostic::new(self.peek().span, "a SELECT in `exists` or `in` can only have one table and a WHERE").note(NOTE))
                }
                _ => self.unexpected("`where` or `)`"),
            };
        }
        Ok(Subquery { item, table, where_ })
    }

    // Precedence: or < and < not < comparison < + - < * / < unary minus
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

    /// Long chains would use up the stack, also in the steps after the parser
    #[test]
    fn limits_long_expressions() {
        // Tests have a smaller stack than the command
        let thread = std::thread::Builder::new().stack_size(64 << 20).spawn(long_expressions);
        thread.unwrap().join().unwrap();
    }

    fn long_expressions() {
        let deep = "this expression is nested too deeply";
        let long = "this expression is too long";
        for (before, repeated, after, want) in [
            ("", "(", "k = 1", deep),
            ("", "not ", "k = 1", deep),
            ("", "- ", "k = 1", deep),
            ("", "k = 1 or ", "k = 1", long),
            ("", "k = 1 and ", "k = 1", long),
            ("", "k + ", "k = 1", long),
            ("", "k * ", "k = 1", long),
            ("", "k % ", "k = 1", long),
            ("", "s || ", "s = 'a'", long),
            ("t", " at time zone 'UTC'", " = t", long),
        ] {
            let q = format!("select id from a where {before}{}{after}", repeated.repeat(30_000));
            assert_eq!(err(&q), want, "{repeated}");
        }
        // Each expression and each branch of a `case` has its own limit
        let when = vec!["when k + 1 = 2 or not k = 3 then 1"; 400].join(" ");
        let items = vec![format!("case {when} end as x"); 3].join(", ");
        assert!(parse(0, &format!("model m grain id as select id, {items} from a;")).is_ok());
    }

    #[test]
    fn rejects_unsupported_syntax() {
        for (q, want) in [
            (
                "select id from a intersect all select id from b",
                "`intersect all` is not supported",
            ),
            ("select id from a except all select id from b", "`except all` is not supported"),
            ("select id from a union select id from b except select id from c", "cannot be mixed"),
            ("select string_agg(x) as s from a", "expected `,`"),
            ("select string_agg(x, y order by x) as s from a", "the text to put between"),
            ("select string_agg(x, ',') as s from a", "needs `order by`"),
            (
                "select string_agg(x, ',' order by x) over () as s from a",
                "cannot be used with `over`",
            ),
            (
                "select id from a union select id from b union all select id from c",
                "cannot be mixed",
            ),
            ("select id from a order by id", "ORDER BY"),
            ("select id from a limit 1", "LIMIT"),
            ("select id from a right join b on a.id = b.id", "RIGHT"),
            ("select id from a full outer b on a.id = b.id", "expected `join`"),
            ("select id from a natural join b", "NATURAL"),
            ("select id from a join b using id", "expected `(`"),
            ("select id from a join b using ()", "a column name"),
            ("select id from a cross join b using (id)", "expected"),
            ("select id from a, b", "comma"),
            ("select id from (select id from a) x", "subqueries"),
            ("select id from a where id = (select id from b)", "subqueries"),
            ("select id from a where id in (select id, k from b)", "one column"),
            ("select id from a where id in (select id from b join c on b.id = c.id)", "one table"),
            ("select id from a where exists (select 1 from b group by k)", "one table"),
            ("select id from a where exists (select 1 from b union select 1 from c)", "one table"),
            ("select id from a where exists (1)", "expected `select`"),
            ("select id from a where exists id", "expected `(`"),
            ("select abs(id) over (partition by id) as s from a", "OVER can only follow"),
            ("select sum(id) over w as s from a", "expected `(`"),
            ("select sum(id) over (k) as s from a", "expected `order`"),
            ("select sum(id) over (order by) as s from a", "expected"),
            ("select sum(distinct id) over () as s from a", "`distinct`"),
            ("select sum(id) over (rows 1 preceding) as s from a", "expected `order`"),
            ("select sum(id) over (order by k range 1 preceding) as s from a", "only `rows"),
            ("select sum(id) over (order by k rows 1) as s from a", "expected `preceding`"),
            ("select sum(id) over (order by k rows 1.5 preceding) as s from a", "whole number"),
            (
                "select sum(id) over (order by k rows between current row and 1 preceding) as s from a",
                "wrong order",
            ),
            (
                "select sum(id) over (order by k rows unbounded following) as s from a",
                "wrong order",
            ),
            ("select rank() over () as s from a", "needs `order by`"),
            ("select rank() over (order by k rows 1 preceding) as s from a", "cannot have `rows`"),
            ("select lag(id, 0) over (order by k) as s from a", "at least 1"),
            ("select lag(id, k) over (order by k) as s from a", "a number of rows"),
            ("select lag(id) as s from a", "expected `over`"),
            ("select abs(id) filter (where id > 1) as s from a", "FILTER"),
            ("select sum(id) filter (id > 1) as s from a", "expected `where`"),
            ("select k from a group by 1", "position number"),
            ("select k from a group by all", "ALL"),
            ("select * from a", "select *"),
            ("select a.* from a", "column names"),
            ("select distinct on (k) k from a", "DISTINCT ON"),
            ("select k from raw.a", "source"),
            ("select k from a where k like j", "a text with a pattern"),
            ("select k from a where k like 'x' like 'y'", "chained"),
            ("select k from a where k like 'x' escape 'ab'", "one of"),
            ("select k from a where k like 'x' escape '%'", "one of"),
            ("select k from a where k is distinct from 1 = 2", "chained"),
            ("select k from a where k is distinct 1", "expected `from`"),
            ("select k from a where k = 1 = 2", "chained"),
            ("select k from a where k is true", "is"),
            ("select k from {{ name }}", "templates are not supported"),
            ("select \"k\" from a", "quoted"),
            ("select k from a where d = date '2025-02-29'", "date"),
            ("select extract(dow from d) as k from a", "does not support `dow`"),
            ("select 1e5 as k from a", "number"),
            ("select k::int as k from a", "write `cast(value as date)`"),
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
