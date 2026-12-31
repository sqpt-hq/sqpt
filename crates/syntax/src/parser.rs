use crate::ast::*;
use crate::lexer::{Tok, Token, lex};
use crate::{Dec, Diagnostic, Result, Span};

/// 名前に使えない単語。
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

/// 1ファイルを構文解析する。`file` は位置情報に入る番号。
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
        "intersect" | "except" => "集合演算の INTERSECT / EXCEPT には対応していません",
        "order" => "ORDER BY には対応していません。モデルの行に順序はありません",
        "limit" | "offset" => "LIMIT / OFFSET には対応していません",
        "right" | "full" => "RIGHT / FULL JOIN には対応していません",
        "natural" | "using" => "NATURAL JOIN / USING には対応していません。ON に条件を書いてください",
        "over" | "window" | "qualify" => "ウィンドウ関数は `row_number() over (...)` だけに対応しています",
        "filter" => "集計の FILTER には対応していません",
        "exists" | "any" | "some" => "サブクエリには対応していません。WITH で名前を付けてください",
        "like" | "ilike" => "LIKE には対応していません",
        "lateral" => "LATERAL には対応していません",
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
            Tok::Str(_) => "文字列".into(),
            Tok::Sym(s) => format!("`{s}`"),
            Tok::Eof => "ファイルの終わり".into(),
        };
        Err(Diagnostic::new(t.span, format!("{wanted}が必要ですが、{found} があります")))
    }
    fn expect(&mut self, w: &str) -> Result<Span> {
        if self.at(w) {
            Ok(self.next().span)
        } else {
            self.unexpected(&format!("`{w}` "))
        }
    }
    fn expect_sym(&mut self, s: &str) -> Result<Span> {
        if self.at_sym(s) {
            Ok(self.next().span)
        } else {
            self.unexpected(&format!("`{s}` "))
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
                format!("{what}が必要ですが、予約語 `{w}` があります"),
            ));
        }
        self.unexpected(what)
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
            self.unexpected("`source` か `model` か `function` ")
        }
    }

    fn source(&mut self) -> Result<Source> {
        let name = self.ident("source の名前")?;
        self.expect("from")?;
        let mut table = vec![self.ident("実テーブルの名前")?];
        while self.eat_sym(".") {
            table.push(self.ident("実テーブルの名前")?);
        }
        if table.len() > 3 {
            return Err(Diagnostic::new(
                table[0].span,
                "実テーブルの名前は `データベース.スキーマ.表` までです",
            ));
        }
        self.expect_sym("(")?;
        let mut columns = vec![self.column_def()?];
        while self.eat_sym(",") {
            columns.push(self.column_def()?);
        }
        self.expect_sym(")")?;
        if !self.at("grain") {
            return Err(Diagnostic::new(name.span, format!("source `{}` に grain がありません", name.name))
                .note("1行が何を表すかを `grain 列` で書いてください。不明なら `grain unknown` と書きます"));
        }
        let start = self.next().span;
        let unknown = self.at("unknown") && *self.peek_at(1) == Tok::Sym(";");
        let grain = if unknown {
            self.next();
            None
        } else {
            Some(self.ident_list("grain の列名")?)
        };
        let grain_span = start.to(self.prev_span());
        self.expect_sym(";")?;
        Ok(Source {
            name,
            table,
            columns,
            grain,
            grain_span,
        })
    }

    /// `float` は割り算と avg の結果の型なので、関数だけで書ける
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
                return Err(Diagnostic::new(t.span, format!("型 `{o}` には対応していません")).note(format!(
                    "使える型は int / decimal / text / date / bool{} です",
                    if float { " / float" } else { "" }
                )));
            }
        };
        if self.at_sym("(") {
            return Err(Diagnostic::new(
                self.peek().span,
                "型の桁数の指定には対応していません。`decimal` とだけ書いてください",
            ));
        }
        Ok((ty, t.span))
    }

    fn function(&mut self) -> Result<Function> {
        let name = self.ident("関数の名前")?;
        self.expect_sym("(")?;
        let mut params = vec![];
        while !self.at_sym(")") {
            if !params.is_empty() {
                self.expect_sym(",")?;
            }
            let p = self.ident("引数の名前")?;
            params.push((p, self.ty("引数の型", true)?.0));
            if self.at("not") || self.at("check") {
                return Err(Diagnostic::new(self.peek().span, "引数に `not null` や `check` は書けません")
                    .note("引数の条件は、契約に `ensures 条件 implies result ...` の形で書いてください"));
            }
        }
        self.expect_sym(")")?;
        self.expect("returns")?;
        let (returns, returns_span) = self.ty("結果の型", true)?;
        let contract = self.contract()?;
        self.expect("as")?;
        if self.at("select") || self.at("with") {
            return Err(Diagnostic::new(
                self.peek().span,
                "関数には、1つの値を返す計算式だけを書けます。`select` は書けません",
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
        let name = self.ident("列名")?;
        let ty = self.ty("列の型", false)?.0;
        let (mut not_null, mut check) = (None, None);
        loop {
            if self.at("not") && not_null.is_none() {
                let s = self.next().span;
                not_null = Some(s.to(self.expect("null")?));
            } else if self.at("check") && check.is_none() {
                self.next();
                self.expect_sym("(")?;
                check = Some(self.expr()?);
                self.expect_sym(")")?;
            } else {
                break;
            }
        }
        Ok(ColumnDef { name, ty, not_null, check })
    }

    fn model(&mut self) -> Result<Model> {
        let name = self.ident("model の名前")?;
        let materialized = self.eat("materialized");
        let contract = self.contract()?;
        if self.at("materialized") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`materialized` は、model の名前のすぐ後に1回だけ書いてください",
            ));
        }
        self.expect("as")?;
        let query = self.query()?;
        self.expect_sym(";")?;
        Ok(Model {
            name,
            materialized,
            contract,
            query,
        })
    }

    fn because(&mut self) -> Result<String> {
        if !self.at("because") {
            return self.unexpected("`tested` には理由（`because '理由'`）");
        }
        self.next();
        let span = self.peek().span;
        let s = self.string("理由の文字列")?;
        if s.trim().is_empty() {
            return Err(Diagnostic::new(span, "`because` の理由が空です"));
        }
        Ok(s)
    }

    /// `B` または `A implies B`
    fn claim(&mut self) -> Result<(Option<Expr>, Expr)> {
        let e = self.expr()?;
        if !self.eat("implies") {
            return Ok((None, e));
        }
        let then = self.expr()?;
        if self.at("implies") {
            return Err(Diagnostic::new(
                self.peek().span,
                "`implies` を続けて書くことはできません。契約を分けてください",
            ));
        }
        Ok((Some(e), then))
    }

    fn contract(&mut self) -> Result<Contract> {
        let mut grain = None;
        let mut claims = vec![];
        loop {
            let start = self.peek().span;
            if self.at("grain") {
                if grain.is_some() {
                    return Err(Diagnostic::new(start, "grain が2回書かれています"));
                }
                self.next();
                let columns = self.ident_list("grain の列名")?;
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
                let (when, expr) = self.claim()?;
                claims.push(Claim {
                    when,
                    expr,
                    tested: None,
                    span: start.to(self.prev_span()),
                });
            } else if self.eat("tested") {
                let (when, expr) = self.claim()?;
                let reason = self.because()?;
                claims.push(Claim {
                    when,
                    expr,
                    tested: Some(reason),
                    span: start.to(self.prev_span()),
                });
            } else {
                return Ok(Contract { grain, claims });
            }
        }
    }

    fn query(&mut self) -> Result<Query> {
        let mut ctes = vec![];
        if self.eat("with") {
            if self.at("recursive") {
                return Err(Diagnostic::new(self.peek().span, "再帰する WITH には対応していません"));
            }
            loop {
                let name = self.ident("CTE の名前")?;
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
                    Diagnostic::new(span, "`union` と `union all` は、同じ SELECT の並びに混ぜられません")
                        .note("先につなぐ方を WITH に分けてください"),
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
            return Err(Diagnostic::new(self.peek().span, "WITH の入れ子には対応していません"));
        }
        let start = self.expect("select")?;
        let distinct = self.eat("distinct");
        if distinct && self.at("on") {
            return Err(Diagnostic::new(self.peek().span, "DISTINCT ON には対応していません"));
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
                    "カンマによる結合には対応していません。JOIN を使ってください",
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
                    return Err(Diagnostic::new(self.peek().span, "GROUP BY ALL には対応していません"));
                }
                if matches!(self.peek().tok, Tok::Number(_)) {
                    return Err(Diagnostic::new(
                        self.peek().span,
                        "番号による GROUP BY には対応していません。列名を書いてください",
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
            return self.unexpected("SELECT の続きか、終わり（`;` または `)`）");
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
                "`select *` には対応していません。列名を書いてください",
            ));
        }
        let expr = self.expr()?;
        let alias = if self.eat("as") || matches!(&self.peek().tok, Tok::Word(w) if !RESERVED.contains(&w.as_str())) {
            Some(self.ident("列の別名")?)
        } else {
            None
        };
        Ok(SelectItem { expr, alias })
    }

    fn table_ref(&mut self) -> Result<TableRef> {
        if self.at_sym("(") {
            return Err(Diagnostic::new(
                self.peek().span,
                "サブクエリには対応していません。WITH で名前を付けてください",
            ));
        }
        let name = self.ident("source / model / CTE の名前")?;
        if self.at_sym(".") {
            return Err(Diagnostic::new(name.span.to(self.peek().span), "実テーブルは直接参照できません")
                .note("`source 名前 from スキーマ.表 (...)` で宣言し、その名前で参照してください"));
        }
        if self.at_sym("(") {
            return Err(Diagnostic::new(name.span, "表を返す関数には対応していません"));
        }
        let alias = if self.eat("as") || matches!(&self.peek().tok, Tok::Word(w) if !RESERVED.contains(&w.as_str())) {
            self.ident("表の別名")?
        } else {
            name.clone()
        };
        Ok(TableRef { name, alias })
    }

    // 優先順位: or < and < not < 比較 < + - < * / < 単項マイナス

    fn expr(&mut self) -> Result<Expr> {
        self.depth += 1;
        if self.depth > 100 {
            return Err(Diagnostic::new(self.peek().span, "式の入れ子が深すぎます"));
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
                return Err(Diagnostic::new(
                    self.peek().span,
                    "`is` の後に書けるのは `null` か `not null` だけです",
                ));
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
                return self.unexpected("`in` か `between` ");
            } else {
                return Ok(l);
            }
        };
        if self.cmp_op().is_some() || self.at("is") || self.at("in") || self.at("between") {
            return Err(Diagnostic::new(
                self.peek().span,
                "比較を続けて書くことはできません。括弧を付けてください",
            ));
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
                // 負の定数は定数として扱う
                ExprKind::Number { value, decimal } => {
                    let value = value.neg().ok_or_else(|| Diagnostic::new(span, "数値が大きすぎます"))?;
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
                let value = Dec::parse(&n).ok_or_else(|| Diagnostic::new(start, "数値は18桁までです"))?;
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
                    return Err(Diagnostic::new(
                        start,
                        "サブクエリには対応していません。WITH で名前を付けてください",
                    ));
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
                    return Err(Diagnostic::new(
                        start,
                        "サブクエリには対応していません。WITH で名前を付けてください",
                    ));
                }
                "date" if matches!(self.peek_at(1), Tok::Str(_)) => {
                    self.next();
                    let s = self.string("日付")?;
                    if !valid_date(&s) {
                        return Err(Diagnostic::new(
                            start.to(self.prev_span()),
                            "日付は `date 'YYYY-MM-DD'` の形で、実在する日を書いてください",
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
                    let name = self.ident("式")?;
                    if self.eat_sym(".") {
                        if self.at_sym("*") {
                            return Err(Diagnostic::new(self.peek().span, "`*` には対応していません。列名を書いてください"));
                        }
                        let col = self.ident("列名")?;
                        if self.at_sym(".") {
                            return Err(Diagnostic::new(self.peek().span, "列は `列` か `表の別名.列` の形で書いてください"));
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
            _ => return self.unexpected("式"),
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

    /// `row_number(` の続き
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
            return Err(
                Diagnostic::new(open.to(self.peek().span), "`row_number()` には `order by` が必要です")
                    .note("並び順がないと、どの行が1番になるか決まりません"),
            );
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
            _ => {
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
                let name = Ident {
                    name: name.into(),
                    raw: self.src[start.start..start.end].into(),
                    span: start,
                };
                return Ok(ExprKind::Call { name, args });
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

fn valid_date(s: &str) -> bool {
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
            ("select id from a intersect select id from b", "集合演算"),
            (
                "select id from a union select id from b union all select id from c",
                "混ぜられません",
            ),
            ("select id from a order by id", "ORDER BY"),
            ("select id from a limit 1", "LIMIT"),
            ("select id from a right join b on a.id = b.id", "RIGHT"),
            ("select id from a full join b on a.id = b.id", "RIGHT"),
            ("select id from a natural join b", "NATURAL"),
            ("select id from a join b using (id)", "USING"),
            ("select id from a, b", "カンマ"),
            ("select id from (select id from a) x", "サブクエリ"),
            ("select id from a where id in (select id from b)", "サブクエリ"),
            ("select id from a where exists (select id from b)", "サブクエリ"),
            ("select sum(id) over (partition by id) as s from a", "ウィンドウ"),
            ("select sum(id) filter (where id > 1) as s from a", "FILTER"),
            ("select k from a group by 1", "番号"),
            ("select k from a group by all", "ALL"),
            ("select * from a", "select *"),
            ("select a.* from a", "列名"),
            ("select distinct on (k) k from a", "DISTINCT ON"),
            ("select k from raw.a", "source"),
            ("select k from a where k like 'x'", "LIKE"),
            ("select k from a where k not like 'x'", "LIKE"),
            ("select k from a where k = 1 = 2", "続けて"),
            ("select k from a where k is true", "is"),
            ("select k from {{ ref('a') }}", "Jinja"),
            ("select \"k\" from a", "引用符"),
            ("select k from a where d = date '2025-02-29'", "日付"),
            ("select k || 'x' as k from a", "文字"),
            ("select k % 2 as k from a", "文字"),
            ("select 1e5 as k from a", "数値"),
            ("select k::int as k from a", "文字"),
            ("with recursive x as (select k from a) select k from x", "再帰"),
        ] {
            let m = err(q);
            let p = parse(0, &format!("model m grain id as {q};")).unwrap_err();
            assert!(m.contains(want) || p.notes.iter().any(|n| n.contains(want)), "{q}: {m}");
        }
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
