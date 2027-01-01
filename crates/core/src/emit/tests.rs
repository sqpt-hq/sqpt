//! SQL that checks declarations and contracts on the real data.

use super::*;

/// SQL that checks one declaration of a source (0 rows means it passes)
pub struct SourceTest {
    pub name: String,
    /// The declaration as written
    pub text: String,
    pub sql: String,
    pub is_type: bool,
    /// For a test that looks at single rows, the condition that is true for a violation
    pub violated: Option<String>,
    /// The other table that it reads
    pub other: Option<RelId>,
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

impl Emitter<'_> {
    /// SQL that returns the rows that violate a contract (0 rows means it passes). `owner` is the model that has the CTEs
    pub fn claim_test_sql(&self, owner: RelId, r: RelId, kind: &ClaimKind) -> String {
        let with = match &self.p.rels[owner].kind {
            // The query is written again, with all tables that it reads
            RelKind::Model { ctes, .. } if matches!(kind, ClaimKind::All(..)) => self.with_sql(ctes),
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
            ClaimKind::All(t, cond) => {
                let other = &self.p.rels[*t].cols;
                let q = self.p.rels[r].query().expect("not a union").used_rows(other.len());
                let names = other.iter().map(|c| self.ident(&c.name)).collect::<Vec<_>>().join(", ");
                let filter = cond.as_ref().map_or(String::new(), |c| format!(" where {}", self.row_expr(*t, c)));
                format!(
                    "select {names}, case when sum(sqpt_count) < 0 then 'missing' else 'extra' end as row_problem from (\n  select {names}, 1 as sqpt_count from (\n    {}\n  ) as used_rows\n  union all\n  select {names}, -1 as sqpt_count from {}{filter}\n) as compared\ngroup by {names}\nhaving sum(sqpt_count) <> 0",
                    self.query_sql(&q, other, &[]).replace('\n', "\n    "),
                    self.physical(*t)
                )
            }
            ClaimKind::References(i, t, j) => {
                let c = self.ident(&cols[*i].name);
                format!(
                    "select * from {from} as v where v.{c} is not null and not exists (select 1 from {} as r where r.{} = v.{c})",
                    self.physical(*t),
                    self.ident(&self.p.rels[*t].cols[*j].name)
                )
            }
            ClaimKind::Covers(i, t, j) => {
                let c = self.ident(&self.p.rels[*t].cols[*j].name);
                format!(
                    "select * from {} as v where v.{c} is not null and not exists (select 1 from {from} as r where r.{} = v.{c})",
                    self.physical(*t),
                    self.ident(&cols[*i].name)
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

    /// SQL that checks the declarations of a source, which the proofs assume. The type checks come first.
    /// For a source with a file, only the declarations that were not already compared with the file
    pub fn source_tests(&self, r: RelId) -> Vec<SourceTest> {
        let rel = &self.p.rels[r];
        let RelKind::Source {
            table,
            csv,
            grain,
            not_null,
            checks,
            references,
            digits,
        } = &rel.kind
        else {
            return vec![];
        };
        let from = self.physical(r);
        let mut out = vec![];
        let in_database = csv.is_none();
        for (i, c) in rel.cols.iter().enumerate().filter(|_| in_database) {
            let sql = self.d.type_test(table, &from, &self.ident(&c.name), c.ty, digits[i]);
            out.push(SourceTest {
                name: format!("{}_type", c.name),
                text: format!("{} {}", c.name, rel.type_text(i)),
                sql,
                is_type: true,
                violated: None,
                other: None,
            });
        }
        if let Some(g) = grain.as_ref().filter(|_| in_database) {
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
                other: None,
            });
        }
        for (i, c) in rel.cols.iter().enumerate() {
            if not_null[i] && in_database {
                let is_set = Expr::IsNull(Box::new(Expr::Col(0, i)), true);
                let violated = format!("not ({})", self.row_expr(r, &is_set));
                out.push(SourceTest {
                    name: format!("{}_not_null", c.name),
                    text: format!("{} not null", c.name),
                    sql: format!("select * from {from} where {violated}"),
                    is_type: false,
                    violated: Some(violated),
                    other: None,
                });
            }
        }
        for (i, x) in references.iter().enumerate() {
            if let Some((t, j)) = x
                && (in_database || self.p.rels[*t].csv().is_none())
            {
                out.push(SourceTest {
                    name: format!("{}_references", rel.cols[i].name),
                    text: self.p.reference_text(&rel.cols[i].name, *t, *j),
                    sql: self.claim_test_sql(r, r, &ClaimKind::References(i, *t, *j)),
                    is_type: false,
                    violated: None,
                    other: Some(*t),
                });
            }
        }
        let decided = |i: &usize| csv.as_ref().is_some_and(|f| !f.undecided.contains(i));
        for (i, e) in checks.iter().enumerate().filter(|(i, _)| !decided(i)) {
            let text = self.p.condition_text(r, e).replace(['\n', '\r'], " ");
            // Like a CHECK constraint, check is violated only when it is false (NULL passes)
            let violated = format!("not ({})", self.row_expr(r, e));
            out.push(SourceTest {
                name: format!("check_{}", i + 1),
                text: format!("check ({text})"),
                sql: format!("select * from {from} where {violated}"),
                is_type: false,
                violated: Some(violated),
                other: None,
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
