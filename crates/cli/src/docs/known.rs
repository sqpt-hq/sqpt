//! What is known about tables and columns, in plain words

use super::catalog::*;
use super::lineage::inputs;
use crate::report;
use sqpt_core::ir::*;
use sqpt_core::prove::{Deps, Outcome, Proof};
use sqpt_syntax::Dec;
use sqpt_syntax::ast::BinOp;
use sqpt_syntax::time::format_timestamp;
use std::collections::BTreeSet;

pub(super) fn tests(p: &Program, deps: &Deps) -> Vec<String> {
    deps.iter()
        .map(|(r, n)| format!("{}: {}", report::full_name(p, *r), p.claim_text(*r, &p.rels[*r].claims[*n])))
        .collect()
}

pub(super) fn from_deps(p: &Program, deps: &Deps, r: RelId) -> Status {
    let source = p.rels[r].is_source();
    match deps.iter().next() {
        _ if source => Status::Declared,
        None => Status::Proven,
        // A test of this table is the statement itself, not a condition for it
        Some((t, n)) if *t == r && deps.len() == 1 => Status::Tested(p.rels[r].claims[*n].tested.clone().unwrap_or_default()),
        Some(_) => Status::Conditional(tests(p, deps)),
    }
}

pub(super) fn compared(op: BinOp, v: Dec) -> String {
    match op {
        BinOp::Ge => format!("at least {v}"),
        BinOp::Gt => format!("more than {v}"),
        BinOp::Le => format!("at most {v}"),
        BinOp::Lt => format!("less than {v}"),
        _ => format!("{v}"),
    }
}

/// Constants as people write them, without the quotes of SQL
pub(super) fn constants(values: &[Expr]) -> String {
    let one = |v: &Expr| match v {
        Expr::Str(s) if s.is_empty() => "an empty text".to_string(),
        Expr::Str(s) | Expr::Date(s) => s.clone(),
        Expr::Timestamp(t) => format_timestamp(*t),
        Expr::TimestampTz(t) => format!("{}+00:00", format_timestamp(*t)),
        Expr::Num { value, .. } => value.to_string(),
        Expr::Bool(b) => b.to_string(),
        _ => unreachable!("constants only"),
    };
    values.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// A contract in plain words
pub(super) fn words(p: &Program, r: RelId, k: &ClaimKind) -> String {
    let name = |c: usize| p.rels[r].cols[c].name.as_str();
    match k {
        ClaimKind::Grain(g) => one_row(&g.iter().map(|c| name(*c).to_string()).collect::<Vec<_>>()),
        ClaimKind::NotNull(c) => format!("{} always has a value", name(*c)),
        ClaimKind::IsNull(c) => format!("{} has no value (NULL)", name(*c)),
        ClaimKind::Cmp(c, op, v) => format!("{} always has a value, which is {}", name(*c), compared(*op, *v)),
        ClaimKind::NullOr(c, op, v) => format!("{} is {}, or has no value (NULL)", name(*c), compared(*op, *v)),
        ClaimKind::OneOf { col, values, null } => {
            let one = if values.len() > 1 { "one of: " } else { "" };
            let null = if *null { ", or has no value (NULL)" } else { "" };
            format!("{} is {one}{}{null}", name(*col), constants(values))
        }
        ClaimKind::Implies(a, k) => format!("Where {}: {}", p.condition_text(r, a), words(p, r, k)),
        ClaimKind::SumEq(c, t, j) => format!("The total of {} is the same as the total of {}", name(*c), column_name(p, (*t, *j))),
        ClaimKind::References(c, t, j) => format!("Every value of {} exists in {}", name(*c), column_name(p, (*t, *j))),
        ClaimKind::Covers(c, t, j) => format!("{} has every value of {}", name(*c), column_name(p, (*t, *j))),
        ClaimKind::All(t, None) => format!("Uses every row of {}, each once", p.rels[*t].name),
        ClaimKind::All(t, Some(e)) => format!(
            "Uses every row of {} where {}, each once, and no others",
            p.rels[*t].name,
            p.condition_text(*t, e)
        ),
        ClaimKind::Row(e) => format!("In every row: {}", p.condition_text(r, e)),
    }
}

pub fn one_row(grain: &[String]) -> String {
    format!("One row for each {}", grain.join(" and "))
}

/// The columns that a contract is about
pub(super) fn mentioned(k: &ClaimKind) -> Vec<usize> {
    match k {
        ClaimKind::SumEq(c, ..) | ClaimKind::References(c, ..) | ClaimKind::Covers(c, ..) => vec![*c],
        ClaimKind::Implies(a, k) => a.columns().into_iter().map(|c| c.1).chain(mentioned(k)).collect(),
        k => k.row_condition().map_or(vec![], |e| e.columns().into_iter().map(|c| c.1).collect()),
    }
}

/// All columns that the value of a column passes through or is calculated from
pub(super) fn ancestors(p: &Program, x: Column) -> BTreeSet<Column> {
    let (mut out, mut stack) = (BTreeSet::new(), vec![x]);
    while let Some(x) = stack.pop() {
        for y in inputs(p, x.0, x.1) {
            if out.insert(y) {
                stack.push(y);
            }
        }
    }
    out
}

/// What the proofs know about a column, with or without a contract
pub(super) fn known(p: &Program, proof: &Proof, r: RelId, c: usize) -> Vec<Statement> {
    let k = proof.known(r, c);
    let mut out = vec![];
    let mut say = |text: String, deps: &Deps| {
        out.push(Statement {
            text,
            code: String::new(),
            status: from_deps(p, deps, r),
        })
    };
    if let Some(d) = k.not_null {
        say("Always has a value".into(), d);
    }
    let few = |v: &[Expr]| v.len() <= 20 && !(v.len() == 2 && matches!(v[0], Expr::Bool(_)));
    match k.values {
        Some((v, d)) if v.is_empty() => say("Never has a value (always NULL)".into(), d),
        Some((v, d)) if few(v) => say(
            if v.len() == 1 {
                format!("Always {}", constants(v))
            } else {
                format!("One of: {}", constants(v))
            },
            d,
        ),
        _ => {
            let bound = |b: Option<(Dec, bool)>, (all, some)| b.map(|(v, excluded)| compared(if excluded { some } else { all }, v));
            let both: Vec<_> = [bound(k.lo, (BinOp::Ge, BinOp::Gt)), bound(k.hi, (BinOp::Le, BinOp::Lt))]
                .into_iter()
                .flatten()
                .collect();
            if let (Some((lo, false)), Some((hi, false))) = (k.lo, k.hi)
                && lo == hi
            {
                say(format!("Always {lo}"), k.range_deps);
            } else if !both.is_empty() {
                let mut s = both.join(" and ");
                s[..1].make_ascii_uppercase();
                say(s, k.range_deps);
            }
        }
    }
    // The lineage already says that a value comes from another table
    let mut seen = ancestors(p, (r, c));
    for (to, d) in k.references {
        if is_table(p, to.0) && *to != (r, c) && seen.insert(*to) {
            say(format!("Every value exists in {}", column_name(p, *to)), d);
        }
    }
    out
}

/// A statement about a table, to repeat at these columns
pub(super) struct About {
    pub(super) columns: Vec<usize>,
    pub(super) statement: Statement,
}

pub(super) fn statements(p: &Program, proof: &Proof, r: RelId) -> Vec<About> {
    let one = |(c, o): (&Claim, &Outcome)| {
        let status = match (o, &c.tested) {
            (_, Some(why)) => Status::Tested(why.clone()),
            (Outcome::Proven(d), _) if d.is_empty() => Status::Proven,
            (Outcome::Proven(d), _) => Status::Conditional(tests(p, d)),
            _ => return None, // Not written if anything is unproven
        };
        // `known` finds the simple forms
        let columns = match &c.kind {
            k @ (ClaimKind::Implies(..) | ClaimKind::SumEq(..) | ClaimKind::Row(_)) => mentioned(k),
            _ => vec![],
        };
        let statement = Statement {
            text: words(p, r, &c.kind),
            code: p.claim_text(r, c),
            status,
        };
        Some(About { columns, statement })
    };
    p.rels[r].claims.iter().zip(&proof.outcomes[r]).filter_map(one).collect()
}

/// The grain and the checks of a source
pub(super) fn declarations(p: &Program, r: RelId) -> Vec<About> {
    let RelKind::Source { grain, checks, .. } = &p.rels[r].kind else {
        return vec![];
    };
    let declared = |columns, text, code| About {
        columns,
        statement: Statement {
            text,
            code,
            status: Status::Declared,
        },
    };
    let mut out = vec![];
    if let Some(g) = grain {
        let claim = Claim {
            kind: ClaimKind::Grain(g.clone()),
            tested: None,
            span: p.rels[r].span,
        };
        out.push(declared(vec![], words(p, r, &claim.kind), p.claim_text(r, &claim)));
    }
    for e in checks {
        let (text, extra) = check_words(p, r, e);
        let columns = e.columns().into_iter().map(|c| c.1).filter(|_| extra).collect();
        let code = p.condition_text(r, e).replace(['\n', '\r'], " ");
        out.push(declared(columns, text, format!("check ({code})")));
    }
    out
}

/// A `check` in plain words, and whether `known` leaves it out
pub(super) fn check_words(p: &Program, r: RelId, e: &Expr) -> (String, bool) {
    let column = |x: &Expr| if let Expr::Col(_, c) = x { Some(*c) } else { None };
    let converts = |x: &Expr| match x {
        Expr::IsNull(x, true) => match &**x {
            Expr::Cast { x, to, .. } => column(x).map(|c| (c, *to)),
            _ => None,
        },
        _ => None,
    };
    let converted = match e {
        Expr::Bin(BinOp::Or, a, b) => converts(b).filter(|(c, _)| matches!(&**a, Expr::IsNull(x, false) if column(x) == Some(*c))),
        e => converts(e),
    };
    if let Some((c, to)) = converted {
        let name = &p.rels[r].cols[c].name;
        return (format!("Every value of {name} can be converted to {}", to.name()), true);
    }
    let text = p.condition_text(r, e).replace(['\n', '\r'], " ");
    let simple = match e {
        Expr::IsNull(x, true) => column(x).is_some(),
        Expr::Bin(op, a, b) => op.is_comparison() && *op != BinOp::Ne && column(a).is_some() && b.is_const(),
        Expr::In(x, l, false) => column(x).is_some() && l.iter().all(Expr::is_const),
        _ => false,
    };
    // Like a CHECK constraint, a condition that is NULL passes
    let null = if matches!(e, Expr::IsNull(..)) { "" } else { ", or this is NULL" };
    (format!("Rule: {text}{null}"), !simple)
}
