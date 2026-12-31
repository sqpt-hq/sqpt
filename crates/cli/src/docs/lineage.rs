//! Where the value of each column comes from, and where it is used

use super::catalog::*;
use sqpt_core::ir::*;
use std::collections::{BTreeMap, BTreeSet};

/// The columns that column `c` is calculated from, one step back
pub(super) fn inputs(p: &Program, r: RelId, c: usize) -> Vec<Column> {
    let rel = &p.rels[r];
    if let Some(q) = rel.query() {
        return q.items[c].columns().into_iter().map(|(t, c)| (q.tables[t].rel, c)).collect();
    }
    rel.union()
        .map_or(vec![], |(parts, _)| parts.iter().map(|part| (*part, c)).collect())
}

/// Follows the columns of `with` and `union` back to sources and models
pub(super) fn table_columns(p: &Program, start: Vec<Column>) -> BTreeSet<Column> {
    let (mut out, mut seen, mut stack) = (BTreeSet::new(), BTreeSet::new(), start);
    while let Some(x) = stack.pop() {
        if is_table(p, x.0) {
            out.insert(x);
        } else if seen.insert(x) {
            stack.extend(inputs(p, x.0, x.1));
        }
    }
    out
}

/// The SELECTs of a relation: one, or those of its `union`
pub(super) fn selects(p: &Program, r: RelId) -> Vec<&Query> {
    let rel = &p.rels[r];
    match rel.union() {
        Some((parts, _)) => parts.iter().flat_map(|part| selects(p, *part)).collect(),
        None => rel.query().into_iter().collect(),
    }
}

pub(super) fn one_step(p: &Program, r: RelId, c: usize) -> Inside {
    let (mut code, mut from) = (vec![], BTreeSet::new());
    for q in selects(p, r) {
        let e = &q.items[c];
        from.extend(e.columns().into_iter().map(|(t, c)| (q.tables[t].rel, c)));
        let text = p.show(q, e);
        if !matches!(e, Expr::Col(..)) && !code.contains(&text) {
            code.push(text);
        }
    }
    Inside { code, from }
}

pub(super) fn direct_reads(p: &Program, r: RelId) -> BTreeSet<RelId> {
    selects(p, r).iter().flat_map(|q| q.tables.iter().map(|t| t.rel)).collect()
}

/// The relation itself and its `with` and `union`, as far as they are used
pub(super) fn inside(p: &Program, r: RelId) -> BTreeSet<RelId> {
    let (mut out, mut stack) = (BTreeSet::new(), vec![r]);
    while let Some(x) = stack.pop() {
        if out.insert(x) {
            let rel = &p.rels[x];
            stack.extend(
                rel.query()
                    .iter()
                    .flat_map(|q| q.tables.iter().map(|t| t.rel))
                    .filter(|t| !is_table(p, *t)),
            );
            stack.extend(rel.union().iter().flat_map(|(parts, _)| parts.iter()));
        }
    }
    out
}

/// The calculations of a column, from the last one back to the columns of other tables. Empty if it is only passed on
pub(super) fn calculation(p: &Program, r: RelId, c: usize, name: &str, out: &mut Vec<Step>) {
    let rel = &p.rels[r];
    if is_table(p, r) && !name.is_empty() {
        return; // Shown at that table
    }
    if let Some((parts, _)) = rel.union() {
        return parts.iter().for_each(|part| calculation(p, *part, c, name, out));
    }
    let Some(q) = rel.query() else { return };
    let e = &q.items[c];
    if let Expr::Col(t, i) = e {
        let from = q.tables[*t].rel;
        if !is_table(p, from) {
            calculation(p, from, *i, name, out);
        }
        return;
    }
    let step = Step {
        name: name.into(),
        code: p.show(q, e),
    };
    if out.contains(&step) {
        return;
    }
    out.push(step);
    for (t, i) in e.columns() {
        calculation(p, q.tables[t].rel, i, &p.show(q, &Expr::Col(t, i)), out);
    }
}

/// Fills in the lineage and the use of tables and columns
pub(super) fn use_of_tables(p: &Program, tables: &mut BTreeMap<RelId, TableDoc>) {
    let ids: Vec<RelId> = tables.keys().copied().collect();
    // Tables are in dependency order, so the inputs of each one are complete
    for r in ids {
        for c in 0..p.rels[r].cols.len() {
            let from = tables[&r].columns[c].from.clone();
            let mut origins = BTreeSet::new();
            for x in &from {
                tables.get_mut(&x.0).expect("a table").columns[x.1].to.insert((r, c));
                if p.rels[x.0].is_source() {
                    origins.insert(*x);
                }
                origins.extend(tables[&x.0].columns[x.1].origins.iter().copied());
            }
            tables.get_mut(&r).expect("a table").columns[c].origins = origins;
        }
        for q in inside(p, r).into_iter().filter_map(|x| p.rels[x].query()) {
            for t in q.tables.iter().map(|t| t.rel).filter(|t| is_table(p, *t)) {
                tables.get_mut(&r).expect("a table").reads.insert(t);
                tables.get_mut(&t).expect("a table").read_by.insert(r);
            }
            let rows = q
                .tables
                .iter()
                .filter_map(|t| t.on.as_ref())
                .chain(&q.where_)
                .chain(&q.group_by)
                .chain(&q.having);
            let columns = rows.flat_map(Expr::columns).map(|(t, c)| (q.tables[t].rel, c)).collect();
            for (t, c) in table_columns(p, columns) {
                tables.get_mut(&t).expect("a table").columns[c].filters.insert(r);
            }
        }
        let mut stack: Vec<RelId> = tables[&r].reads.iter().copied().collect();
        let mut seen = BTreeSet::new();
        while let Some(x) = stack.pop() {
            if seen.insert(x) {
                tables.get_mut(&x).expect("a table").affects.insert(r);
                stack.extend(&tables[&x].reads);
            }
        }
    }
}
