//! Writes plain SQL. `Dialect` handles the differences between dialects.

use crate::NAME;
use crate::dialect::{Dialect, DuckDb};
use crate::eval::convert_constant;
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Span};

/// Turns expressions into SQL
struct Printer<'a> {
    d: &'a dyn Dialect,
    /// How to write a column
    col: &'a dyn Fn(usize, usize) -> String,
    ty: &'a dyn Fn(usize, usize) -> Type,
    /// Whether to write expressions as in a `.sqpt` file, for messages
    language: bool,
}

impl Printer<'_> {
    fn number(&self, value: Dec, decimal: bool) -> String {
        if decimal || !value.is_int() {
            self.d.decimal(value)
        } else {
            value.to_string()
        }
    }

    /// Adds parentheses if necessary
    fn sub(&self, x: &Expr) -> String {
        let bare = match x {
            Expr::Num { value, .. } => !value.is_negative(),
            Expr::Bin(BinOp::Div, ..) | Expr::Neg(_) | Expr::Not(_) | Expr::Bin(..) => false,
            Expr::IsNull(..) | Expr::In(..) | Expr::Between(..) => false,
            _ => true,
        };
        if bare { self.expr(x) } else { format!("({})", self.expr(x)) }
    }

    fn list(&self, l: &[Expr]) -> String {
        l.iter().map(|x| self.expr(x)).collect::<Vec<_>>().join(", ")
    }

    fn expr(&self, e: &Expr) -> String {
        let not = |n: bool| if n { "not " } else { "" };
        match e {
            Expr::Col(t, c) => (self.col)(*t, *c),
            Expr::Num { value, decimal } => self.number(*value, *decimal),
            Expr::Str(s) => self.d.string(s),
            Expr::Date(d) => format!("date '{d}'"),
            Expr::Bool(b) => b.to_string(),
            Expr::Null => "null".into(),
            Expr::Neg(x) => format!("-{}", self.sub(x)),
            Expr::Not(x) => format!("not {}", self.sub(x)),
            Expr::Bin(BinOp::Div, a, b) if self.d.float_type().is_some() => {
                let f = self.d.float_type().unwrap();
                format!("cast({} as {f}) / cast({} as {f})", self.expr(a), self.expr(b))
            }
            Expr::Bin(op, a, b) => {
                // No parentheses for the left side of the same and / or, or for comparisons inside and / or
                let logical = !op.is_arith() && !op.is_comparison();
                let side = |x: &Expr, left: bool| match x {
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
            Expr::Coalesce(l) => format!("coalesce({})", self.list(l)),
            Expr::Case(w, els) => {
                let mut s = "case".to_string();
                for (c, v) in w {
                    s += &format!(" when {} then {}", self.expr(c), self.expr(v));
                }
                if let Some(x) = els {
                    s += &format!(" else {}", self.expr(x));
                }
                s + " end"
            }
            Expr::RowNumber { partition, order } => {
                let mut s = "row_number() over (".to_string();
                if !partition.is_empty() {
                    s += &format!("partition by {} ", self.list(partition));
                }
                // The position of NULLs differs between dialects, so always write it
                let key = |o: &Order| {
                    let (desc, nulls) = (if o.desc { " desc" } else { "" }, if o.nulls_first { "first" } else { "last" });
                    format!("{}{desc} nulls {nulls}", self.expr(&o.expr))
                };
                s + &format!("order by {})", order.iter().map(key).collect::<Vec<_>>().join(", "))
            }
            Expr::Agg(_, _, None) => "count(*)".into(),
            Expr::Agg(f, distinct, Some(a)) => {
                let is_bool = || a.ty(&self.ty) == Some(Type::Bool);
                let name = match (f, self.d.bool_min_max()) {
                    (AggFunc::Min, Some((min, _))) if is_bool() => min,
                    (AggFunc::Max, Some((_, max))) if is_bool() => max,
                    _ => f.name(),
                };
                // distinct does not change min / max, so leave it out
                let distinct = if *distinct && !matches!(f, AggFunc::Min | AggFunc::Max) {
                    "distinct "
                } else {
                    ""
                };
                let s = format!("{name}({distinct}{})", self.expr(a));
                match self.d.float_type() {
                    Some(t) if *f == AggFunc::Avg => format!("cast({s} as {t})"),
                    _ => s,
                }
            }
        }
    }
}

/// The dialect-independent form used in errors and contracts
fn display(e: &Expr, col: &dyn Fn(usize, usize) -> String, ty: &dyn Fn(usize, usize) -> Type) -> String {
    Printer {
        d: &DuckDb,
        col,
        ty,
        language: true,
    }
    .expr(e)
}

impl Program {
    /// Shows an expression in a query, with columns as `alias.column`
    pub fn show(&self, q: &Query, e: &Expr) -> String {
        let col = |t: usize, c: usize| {
            let name = &self.rels[q.tables[t].rel].cols[c].name;
            // Function parameters have no table name
            if q.tables[t].alias.is_empty() {
                name.clone()
            } else {
                format!("{}.{name}", q.tables[t].alias)
            }
        };
        display(e, &col, &self.query_col_ty(q))
    }

    /// Shows a condition on the columns of one table
    pub fn condition_text(&self, r: RelId, e: &Expr) -> String {
        let cols = &self.rels[r].cols;
        display(e, &|_, c| cols[c].name.clone(), &|_, c| cols[c].ty)
    }

    fn reference_text(&self, column: &str, t: RelId, c: usize) -> String {
        format!("{column} references {} ({})", self.rels[t].name, self.rels[t].cols[c].name)
    }

    fn kind_text(&self, r: RelId, kind: &ClaimKind) -> String {
        let cols = &self.rels[r].cols;
        let show = |e: &Expr| display(e, &|_, c| cols[c].name.clone(), &|_, c| cols[c].ty);
        match kind {
            ClaimKind::Grain(g) => format!("grain {}", g.iter().map(|i| cols[*i].name.clone()).collect::<Vec<_>>().join(", ")),
            ClaimKind::SumEq(i, t, j) => {
                format!(
                    "sum({}) = sum({}.{})",
                    cols[*i].name, self.rels[*t].name, self.rels[*t].cols[*j].name
                )
            }
            ClaimKind::References(i, t, j) => self.reference_text(&cols[*i].name, *t, *j),
            ClaimKind::Implies(a, k) => format!("{} implies {}", show(a), self.kind_text(r, k)),
            k => show(&k.row_condition().expect("a contract on single rows")),
        }
    }

    /// Shows a contract as it is written in the language
    pub fn claim_text(&self, r: RelId, c: &Claim) -> String {
        let body = self.kind_text(r, &c.kind);
        let grain = matches!(c.kind, ClaimKind::Grain(_));
        let s = match &c.tested {
            Some(why) if grain => format!("{body} tested because {}", DuckDb.string(why)),
            Some(why) => format!("tested {body} because {}", DuckDb.string(why)),
            None if grain => body,
            None => format!("ensures {body}"),
        };
        s.replace(['\n', '\r'], " ")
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
            language: false,
        }
        .expr(e)
    }

    /// The name used in SQL (the table in the database for a source, its own name for the others)
    pub fn physical(&self, r: RelId) -> String {
        match &self.p.rels[r].kind {
            RelKind::Source { table, .. } => table.iter().map(|p| self.ident(p)).collect::<Vec<_>>().join("."),
            RelKind::Part { .. } => unreachable!("nothing refers to a SELECT in a union"),
            RelKind::Cte { .. } => self.ident(&self.p.rels[r].name),
            RelKind::Model { .. } => {
                let schema: String = self.schema.iter().flat_map(|s| s.split('.')).map(|s| self.ident(s) + ".").collect();
                schema + &self.ident(&self.p.rels[r].sql_name())
            }
        }
    }

    pub fn select_sql(&self, r: RelId) -> String {
        let rel = &self.p.rels[r];
        if let Some((parts, all)) = rel.union() {
            let word = if all { "union all" } else { self.d.union_distinct() };
            let parts: Vec<_> = parts.iter().map(|x| self.select_sql(*x)).collect();
            return parts.join(&format!("\n{word}\n"));
        }
        let q = rel.query().expect("a source has no SELECT");
        let items: Vec<_> = q
            .items
            .iter()
            .zip(&rel.cols)
            .map(|(e, c)| {
                let value = if *e == Expr::Null {
                    self.d.null(c.ty)
                } else {
                    self.query_expr(q, e)
                };
                format!("  {value} as {}", self.ident(&c.name))
            })
            .collect();
        let mut s = format!("select{}\n{}", if q.distinct { " distinct" } else { "" }, items.join(",\n"));
        for t in &q.tables {
            let kw = match t.join {
                None => "from",
                Some(JoinKind::Inner) => "join",
                Some(JoinKind::Left) => "left join",
                Some(JoinKind::Cross) => "cross join",
            };
            s += &format!("\n{kw} {} as {}", self.physical(t.rel), self.ident(&t.alias));
            if let Some(on) = &t.on {
                s += &format!(" on {}", self.query_expr(q, on));
            }
        }
        if let Some(w) = &q.where_ {
            s += &format!("\nwhere {}", self.query_expr(q, w));
        }
        if !q.group_by.is_empty() {
            let keys: Vec<_> = q.group_by.iter().map(|k| self.query_expr(q, k)).collect();
            s += &format!("\ngroup by {}", keys.join(", "));
        }
        if let Some(h) = &q.having {
            s += &format!("\nhaving {}", self.query_expr(q, h));
        }
        s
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

    /// The SELECT statement of a model
    pub fn model_sql(&self, r: RelId) -> String {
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
            .filter(|x| matches!(self.p.rels[*x].kind, RelKind::Model { .. }))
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
        if rel.is_materialized() {
            return s + &self.d.create_table(&name, &select);
        }
        s + &format!("create or replace view {name} as\n{select};\n")
    }

    /// SQL that returns the rows that violate a contract (0 rows means it passes). `owner` is the model that has the CTEs
    pub fn claim_test_sql(&self, owner: RelId, r: RelId, kind: &ClaimKind) -> String {
        let with = match &self.p.rels[owner].kind {
            RelKind::Model { ctes, .. } if owner != r || kind.other().is_some_and(|t| ctes.contains(&t)) => self.with_sql(ctes),
            _ => String::new(),
        };
        let cols = &self.p.rels[r].cols;
        let from = self.physical(r);
        // Rows where the condition is NULL are violations too
        let is_true = |e: &Expr| format!("coalesce({}, false)", self.row_expr(r, e));
        let body = match kind {
            ClaimKind::Grain(g) => {
                let g = g.iter().map(|i| self.ident(&cols[*i].name)).collect::<Vec<_>>().join(", ");
                format!("select {g}, count(*) as row_count from {from} group by {g} having count(*) > 1")
            }
            ClaimKind::SumEq(i, t, j) => format!(
                "select * from (\n  select\n    (select sum({}) from {from}) as actual,\n    (select sum({}) from {}) as expected\n) as t\nwhere actual is distinct from expected",
                self.ident(&cols[*i].name),
                self.ident(&self.p.rels[*t].cols[*j].name),
                self.physical(*t)
            ),
            ClaimKind::References(i, t, j) => {
                let c = self.ident(&cols[*i].name);
                format!(
                    "select * from {from} as v where v.{c} is not null and not exists (select 1 from {} as r where r.{} = v.{c})",
                    self.physical(*t),
                    self.ident(&self.p.rels[*t].cols[*j].name)
                )
            }
            _ => {
                let cond = match kind.row_condition().expect("a contract on single rows") {
                    // A condition that is never NULL is written as it is
                    e @ Expr::IsNull(..) => format!("not ({})", self.row_expr(r, &e)),
                    e => format!("not {}", is_true(&e)),
                };
                let when = kind.when().map_or(String::new(), |a| format!("{} and ", is_true(a)));
                format!("select * from {from} where {when}{cond}")
            }
        };
        format!("{with}{body}")
    }

    /// SQL that checks the contracts of a model, including its CTEs: the `tested` ones, or all others
    pub fn claim_tests(&self, r: RelId, tested: bool) -> Vec<ClaimTest> {
        let rel = &self.p.rels[r];
        let RelKind::Model { ctes, .. } = &rel.kind else {
            return vec![];
        };
        let mut out = vec![];
        for &x in ctes.iter().chain([&r]) {
            let owner = if x == r {
                rel.name.clone()
            } else {
                format!("{}__{}", rel.name, self.p.rels[x].name)
            };
            for (n, c) in self.p.rels[x]
                .claims
                .iter()
                .enumerate()
                .filter(|(_, c)| c.tested.is_some() == tested)
            {
                out.push(ClaimTest {
                    owner: owner.clone(),
                    number: n + 1,
                    text: self.p.claim_text(x, c),
                    sql: self.origin(r) + &self.claim_test_sql(r, x, &c.kind),
                    span: c.span,
                });
            }
        }
        out
    }

    /// SQL that checks the declarations of a source, which the proofs assume. The type checks come first
    pub fn source_tests(&self, r: RelId) -> Vec<SourceTest> {
        let rel = &self.p.rels[r];
        let RelKind::Source {
            table,
            grain,
            not_null,
            checks,
            references,
            ..
        } = &rel.kind
        else {
            return vec![];
        };
        let from = self.physical(r);
        let mut out = vec![];
        for c in &rel.cols {
            let sql = self.d.type_test(table, &from, &self.ident(&c.name), c.ty);
            out.push(SourceTest {
                name: format!("{}_type", c.name),
                text: format!("{} {}", c.name, c.ty.name()),
                sql,
                is_type: true,
                violated: None,
            });
        }
        if let Some(g) = grain {
            let k = ClaimKind::Grain(g.clone());
            let text = self.p.claim_text(
                r,
                &Claim {
                    kind: k.clone(),
                    tested: None,
                    span: rel.span,
                },
            );
            out.push(SourceTest {
                name: "grain".into(),
                text,
                sql: self.claim_test_sql(r, r, &k),
                is_type: false,
                violated: None,
            });
        }
        for (i, c) in rel.cols.iter().enumerate() {
            if not_null[i] {
                let is_set = Expr::IsNull(Box::new(Expr::Col(0, i)), true);
                let violated = format!("not ({})", self.row_expr(r, &is_set));
                out.push(SourceTest {
                    name: format!("{}_not_null", c.name),
                    text: format!("{} not null", c.name),
                    sql: format!("select * from {from} where {violated}"),
                    is_type: false,
                    violated: Some(violated),
                });
            }
        }
        for (i, x) in references.iter().enumerate() {
            if let Some((t, j)) = x {
                out.push(SourceTest {
                    name: format!("{}_references", rel.cols[i].name),
                    text: self.p.reference_text(&rel.cols[i].name, *t, *j),
                    sql: self.claim_test_sql(r, r, &ClaimKind::References(i, *t, *j)),
                    is_type: false,
                    violated: None,
                });
            }
        }
        for (i, e) in checks.iter().enumerate() {
            let text = display(e, &|_, c| rel.cols[c].name.clone(), &|_, c| rel.cols[c].ty).replace(['\n', '\r'], " ");
            // Like a CHECK constraint, check is violated only when it is false (NULL passes)
            let violated = format!("not ({})", self.row_expr(r, e));
            out.push(SourceTest {
                name: format!("check_{}", i + 1),
                text: format!("check ({text})"),
                sql: format!("select * from {from} where {violated}"),
                is_type: false,
                violated: Some(violated),
            });
        }
        for t in &mut out {
            t.sql.insert_str(0, &self.origin(r));
        }
        out
    }

    /// SQL that does all tests of a source that look at single rows, reading the table only once. None if there are fewer than two.
    /// It returns 0 rows if all pass. Otherwise it returns one row with the number of violations of each, in the same order as the tests
    pub fn combined_source_test(&self, r: RelId, tests: &[SourceTest]) -> Option<String> {
        let tests: Vec<_> = tests.iter().filter_map(|t| Some((&t.name, t.violated.as_ref()?))).collect();
        if tests.len() < 2 {
            return None;
        }
        // A name that is too long would be cut, and could then be the same as another
        let fits = tests.iter().all(|(n, _)| n.len() <= self.d.max_name());
        let names: Vec<_> = (1..)
            .zip(&tests)
            .map(|(i, (n, _))| self.ident(&if fits { n.to_string() } else { format!("test_{i}") }))
            .collect();
        let counts: Vec<_> = names
            .iter()
            .zip(&tests)
            .map(|(n, (_, violated))| format!("    count(case when {violated} then 1 end) as {n}"))
            .collect();
        Some(format!(
            "{}select * from (\n  select\n{}\n  from {}\n) as t\nwhere {} > 0",
            self.origin(r),
            counts.join(",\n"),
            self.physical(r),
            names.join(" + ")
        ))
    }
}

/// SQL that checks one declaration of a source (0 rows means it passes)
pub struct SourceTest {
    pub name: String,
    /// The declaration as written
    pub text: String,
    pub sql: String,
    pub is_type: bool,
    /// For a test that looks at single rows, the condition that is true for a violation
    pub violated: Option<String>,
}

/// SQL that checks one contract (0 rows means it passes)
pub struct ClaimTest {
    /// The name of the model, or `model__cte` for a contract of a CTE
    pub owner: String,
    /// The position of the contract in its table
    pub number: usize,
    pub text: String,
    pub sql: String,
    pub span: Span,
}

/// The first line of generated files. Only files with this line may be deleted.
pub fn header() -> String {
    format!("-- generated by {NAME}; do not edit")
}
