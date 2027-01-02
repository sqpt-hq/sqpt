//! Shows expressions and contracts as they are written in the language, for people.

use super::*;

/// The dialect-independent form used in errors and contracts
fn display(e: &Expr, col: &dyn Fn(usize, usize) -> String, ty: &dyn Fn(usize, usize) -> Type) -> String {
    Printer {
        d: &DuckDb,
        col,
        ty,
        digits: &|_, _| unreachable!("only for SQL"),
        named: &|_| None,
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

    pub(super) fn reference_text(&self, column: &str, t: RelId, c: usize) -> String {
        format!("{column} references {} ({})", self.rels[t].name, self.rels[t].cols[c].name)
    }

    fn kind_text(&self, r: RelId, kind: &ClaimKind) -> String {
        let cols = &self.rels[r].cols;
        let show = |e: &Expr| self.condition_text(r, e);
        match kind {
            ClaimKind::Grain(g) => format!("grain {}", g.iter().map(|i| cols[*i].name.clone()).collect::<Vec<_>>().join(", ")),
            ClaimKind::SumEq(i, t, j) => {
                format!(
                    "sum({}) = sum({}.{})",
                    cols[*i].name, self.rels[*t].name, self.rels[*t].cols[*j].name
                )
            }
            ClaimKind::References(i, t, j) => self.reference_text(&cols[*i].name, *t, *j),
            ClaimKind::Covers(i, t, j) => format!("{} covers {} ({})", cols[*i].name, self.rels[*t].name, self.rels[*t].cols[*j].name),
            ClaimKind::All(t, None) => format!("all {}", self.rels[*t].name),
            ClaimKind::All(t, Some(e)) => format!("all {} where {}", self.rels[*t].name, self.condition_text(*t, e)),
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
