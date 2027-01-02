//! Shows the results of the proofs.

use crate::render;
use sqpt_core::dialect::{self, Dialect};
use sqpt_core::ir::*;
use sqpt_core::prove::{
    self, BadCast, BadNotIn, Deps, Explanation, Fix, Outcome, Proof, Unit as RowUnit, Verdict, explain, grain_candidates,
    missing_contracts, prove_for,
};
use sqpt_core::search::{Counterexample, counterexample};
use sqpt_syntax::{Diagnostic, SourceFile, Span};
use std::collections::HashSet;

/// The marks before what is fine, what is not, and what depends on a test on the real data
pub const GOOD: &str = "✓";
pub const BAD: &str = "✗";
const OPEN: &str = "•";

/// How many contracts have each result
#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub proven: usize,
    pub conditional: usize,
    pub tested: usize,
    pub unproven: usize,
}

impl Counts {
    /// The contracts of some tables. The ones of sources are declarations, and are not counted
    pub fn new(proof: &Proof, rels: impl IntoIterator<Item = RelId>) -> Counts {
        let mut n = Counts::default();
        rels.into_iter().flat_map(|r| &proof.outcomes[r]).for_each(|o| n.add(o));
        n
    }

    fn add(&mut self, o: &Outcome) {
        *match o.verdict() {
            Verdict::Proven => &mut self.proven,
            Verdict::Conditional => &mut self.conditional,
            Verdict::Tested => &mut self.tested,
            Verdict::Unproven => &mut self.unproven,
        } += 1;
    }

    pub fn all(&self) -> usize {
        self.proven + self.conditional + self.tested + self.unproven
    }

    /// The share of the proven ones, such as ` (60%)`. Rounded down, so 100% means all of them. Empty if there are no contracts
    pub fn share(&self) -> String {
        match (self.proven * 100).checked_div(self.all()) {
            Some(n) => format!(" ({n}%)"),
            None => String::new(),
        }
    }
}

impl std::iter::Sum for Counts {
    fn sum<I: Iterator<Item = Counts>>(all: I) -> Counts {
        all.fold(Counts::default(), |a, b| Counts {
            proven: a.proven + b.proven,
            conditional: a.conditional + b.conditional,
            tested: a.tested + b.tested,
            unproven: a.unproven + b.unproven,
        })
    }
}

/// How many models have a contract other than `grain`, and how many models there are.
/// Every model needs a `grain`, so without this, a high share of proven contracts may say little about the calculations
pub fn beyond_grain(p: &Program) -> (usize, usize) {
    let models = || p.rels.iter().filter(|r| matches!(r.kind, RelKind::Model { .. }));
    let more = models().filter(|r| r.claims.iter().any(|c| !matches!(c.kind, ClaimKind::Grain(_))));
    (more.count(), models().count())
}

#[derive(Default)]
pub struct Summary {
    pub contracts: Counts,
    /// `cast`s that could fail
    pub casts: usize,
    /// `not in` that a NULL could make useless
    pub not_in: usize,
    pub warnings: usize,
}

impl Summary {
    pub fn failed(&self) -> bool {
        self.contracts.unproven + self.casts + self.not_in > 0
    }

    /// What is wrong, in a few words
    pub fn problems(&self) -> String {
        let all = [
            (self.contracts.unproven, "contract is not proven", "contracts are not proven"),
            (self.casts, "`cast` could fail", "`cast`s could fail"),
            (self.not_in, "`not in` could remove all rows", "`not in`s could remove all rows"),
        ];
        let some = all.iter().filter(|(n, ..)| *n > 0);
        some.map(|(n, one, many)| format!("{n} {}", if *n == 1 { one } else { many }))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What is fine. `ran` says whether the tests ran on the real data
    pub fn good(&self, ran: bool) -> String {
        let n = &self.contracts;
        let mut s = match (n.all(), n.proven) {
            (0, _) => "there are no contracts".into(),
            (1, 1) => "the contract is proven".into(),
            (all, n) if n == all => format!("all {n} contracts are proven"),
            (all, n) => format!("{n} of {all} contracts are proven"),
        };
        if n.tested + n.conditional > 0 {
            s += if ran {
                ", and the tests of the others hold on the real data"
            } else {
                ". The others depend on tests on the real data, which `sqpt run` does"
            };
        }
        if self.warnings > 0 {
            s += &format!(" (warnings: {})", self.warnings);
        }
        s
    }
}

/// Another place that is involved in a violated contract
pub struct Place {
    pub span: Span,
    pub message: String,
    /// A suggested fix. Empty if there is none
    pub advice: String,
}

/// One finding to show to the user. The CLI and the editor use the same content
pub struct Finding {
    pub level: &'static str,
    pub diagnostic: Diagnostic,
    pub places: Vec<Place>,
    /// Example data that violates the contract. Empty if there is none
    pub example: String,
}

impl Finding {
    pub fn new(level: &'static str, diagnostic: Diagnostic) -> Finding {
        Finding {
            level,
            diagnostic,
            places: vec![],
            example: String::new(),
        }
    }
    pub fn is_warning(&self) -> bool {
        self.level == "warning"
    }
    /// Nothing is wrong, but something could be better
    pub fn is_note(&self) -> bool {
        self.level == "note"
    }
    pub fn render(&self, files: &[SourceFile]) -> String {
        let mut s = render::diagnostic(self.level, files, &self.diagnostic);
        for p in &self.places {
            s += &format!("\n  {}\n{}\n{}", p.message, render::snippet(files, p.span).0, p.advice);
        }
        if !self.places.is_empty() {
            s += "\n";
        }
        s + &self.example
    }
}

fn candidates_note(p: &Program, r: RelId, candidates: &[Vec<usize>]) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let names = |c: &Vec<usize>| {
        format!(
            "grain {}",
            c.iter().map(|i| p.rels[r].cols[*i].name.as_str()).collect::<Vec<_>>().join(", ")
        )
    };
    Some(format!(
        "grains that can be proven: {}",
        candidates.iter().take(5).map(names).collect::<Vec<_>>().join(" / ")
    ))
}

fn names(p: &Program, r: RelId, cols: &[usize]) -> String {
    cols.iter().map(|c| p.rels[r].cols[*c].name.as_str()).collect::<Vec<_>>().join(", ")
}

/// What one output row really represents
fn unit_text(p: &Program, q: &Query, unit: &RowUnit) -> String {
    let names: Vec<_> = match unit {
        RowUnit::Keys(k) => k.iter().map(|k| format!("`{}`", p.show(q, &q.group_by[*k]))).collect(),
        RowUnit::Rows(t) if t.len() == 1 => return format!("row of `{}`", q.tables[t[0]].alias),
        RowUnit::Rows(t) => t.iter().map(|t| format!("a row of `{}`", q.tables[*t].alias)).collect(),
    };
    let set = if names.len() > 1 { "combination of " } else { "" };
    format!("{set}{}", names.join(" and "))
}

/// How the declared grain differs from what one row really represents
fn grain_notes(p: &Program, r: RelId, declared: &[usize], e: &Explanation, wrong: bool, has_candidates: bool) -> Vec<String> {
    let Some(q) = p.rels[r].query() else { return vec![] };
    let mut notes = vec![];
    if let Some(unit) = &e.unit {
        let head = if wrong { "there is actually" } else { "sqpt can only prove" };
        notes.push(format!(
            "the declaration says one row per {}, but {head} one row per {}",
            names(p, r, declared),
            unit_text(p, q, unit)
        ));
        // `select date_trunc('month', day) as day ... group by day`
        let keys = if let RowUnit::Keys(k) = unit { &k[..] } else { &[] };
        for key in keys.iter().map(|k| &q.group_by[*k]) {
            let Expr::Col(t, c) = key else { continue };
            let name = &p.rels[q.tables[*t].rel].cols[*c].name;
            if p.rels[r].cols.iter().zip(&q.items).any(|(o, e)| o.name == *name && e != key) {
                notes.push(format!(
                    "`{name}` in GROUP BY is the column `{}`, not the calculated column with the same name. Give that one another name",
                    p.show(q, key)
                ));
            }
        }
    }
    if !has_candidates && !e.key.is_empty() {
        let output = |k: &(usize, usize)| q.items.iter().position(|e| *e == Expr::Col(k.0, k.1));
        let missing: Vec<_> = e.key.iter().filter(|k| output(k).is_none()).collect();
        let missing: Vec<_> = missing.iter().map(|k| format!("`{}`", p.show(q, &Expr::Col(k.0, k.1)))).collect();
        let grain: Vec<_> = e
            .key
            .iter()
            .map(|k| output(k).map_or_else(|| p.show(q, &Expr::Col(k.0, k.1)), |i| p.rels[r].cols[i].name.clone()))
            .collect();
        notes.push(format!(
            "to fix the declaration, add {} to the output and change the grain to {}",
            missing.join(", "),
            grain.join(", ")
        ));
    }
    if matches!(e.unit, Some(RowUnit::Rows(_))) && e.fanouts.iter().all(|f| f.fix.is_none()) {
        notes.push(format!("to fix the SQL, use GROUP BY to get one row per {}", names(p, r, declared)));
    }
    notes
}

/// The JOINs that multiply rows, and suggested fixes
fn fanouts(p: &Program, r: RelId, e: &Explanation) -> Vec<Place> {
    let Some(q) = p.rels[r].query() else { return vec![] };
    e.fanouts
        .iter()
        .map(|f| {
            let t = &q.tables[f.table];
            Place {
                span: t.span,
                message: format!(
                    "rows are multiplied here: one row on the left can match several rows of `{}`",
                    t.alias
                ),
                advice: match &f.fix {
                    None => String::new(),
                    Some(Fix::DropJoin) => {
                        format!(
                            "  suggested fix: remove this LEFT JOIN, because no column of `{}` is used\n",
                            t.alias
                        )
                    }
                    Some(Fix::Aggregate { keys, filters, others }) => aggregate(p, q, f.table, keys, filters, others),
                },
            }
        })
        .collect()
}

fn aggregate(p: &Program, q: &Query, t: usize, keys: &[usize], filters: &[Expr], others: &[usize]) -> String {
    let table = &q.tables[t];
    let name = &p.rels[table.rel].name;
    let k = names(p, table.rel, keys);
    let new = format!("{name}_by_{}", k.replace(", ", "_"));
    let from = if *name == table.alias {
        name.clone()
    } else {
        format!("{name} {}", table.alias)
    };
    let mut s = format!("  suggested fix: first group into one row per {k}, and join `{new}` instead of `{name}`\n");
    s += &format!("    with {new}\n    grain {k}\n    as (\n      select {k}\n      from {from}\n");
    if !filters.is_empty() {
        let f: Vec<_> = filters.iter().map(|f| p.show(q, f)).collect();
        s += &format!("      where {}\n", f.join(" and "));
    }
    s += &format!("      group by {k}\n    )\n");
    if !others.is_empty() {
        s += &format!(
            "    {} is also used, so reduce it to one value with `sum`, `max` or similar, and add it to the select\n",
            names(p, table.rel, others)
        );
    }
    if !filters.is_empty() {
        s += "    remove the conditions that moved to where from ON\n";
    }
    s
}

pub fn kind_name(p: &Program, r: RelId) -> &'static str {
    match p.rels[r].kind {
        RelKind::Part { .. } => "SELECT",
        RelKind::Cte { .. } => "CTE",
        RelKind::Model { .. } if p.is_function => "function",
        RelKind::Model { .. } => "model",
        RelKind::Source { .. } => "source",
    }
}

/// How a model is saved, to add after its name
pub fn storage(p: &Program, r: RelId) -> &'static str {
    match p.rels[r].kind {
        RelKind::Model { .. } if p.is_function => "",
        RelKind::Model {
            materialized, explicit, ..
        } => match (materialized, explicit) {
            (true, true) => " (table, set in the model)",
            (true, false) => " (table)",
            (false, true) => " (view, set in the model)",
            (false, false) => " (view)",
        },
        _ => "",
    }
}

/// What makes the proofs useless, in the order of the steps: a missing grain, and then SQL that the dialect does not support.
/// The CLI and the editor both stop here if there is any. Without a dialect, only the first step
pub fn errors(p: &Program, target: Option<(&dyn Dialect, Option<&str>)>) -> Vec<Diagnostic> {
    let missing = prove::prove(p).missing_grain;
    if !missing.is_empty() {
        return missing.iter().map(|(r, candidates)| missing_grain(p, *r, candidates)).collect();
    }
    let mut unsupported = target.map_or(vec![], |(d, schema)| dialect::check(p, d, schema));
    unsupported.sort_by_key(|d| (d.span.file, d.span.start));
    unsupported
}

fn missing_grain(p: &Program, r: RelId, candidates: &[Vec<usize>]) -> Diagnostic {
    let rel = &p.rels[r];
    Diagnostic::new(
        rel.span,
        format!("{} `{}` has no grain. Declare what one row represents", kind_name(p, r), rel.name),
    )
    .note(candidates_note(p, r, candidates).unwrap_or("found no grain that can be proven".into()))
}

/// A CTE is shown as `model.cte`
pub fn full_name(p: &Program, r: RelId) -> String {
    for (owner, rel) in p.rels.iter().enumerate() {
        if let Some(k) = rel.parts().and_then(|(parts, _)| parts.iter().position(|x| *x == r)) {
            let name = full_name(p, owner);
            // The two parts of a FULL JOIN are one SELECT to the user
            return if rel.full_join().is_some() {
                name
            } else {
                format!("{name} (SELECT {})", k + 1)
            };
        }
    }
    let owner = p
        .rels
        .iter()
        .find(|m| matches!(&m.kind, RelKind::Model { ctes, .. } if ctes.contains(&r)));
    owner.map_or(String::new(), |m| format!("{}.", m.name)) + &p.rels[r].name
}

/// The `tested` contracts that a proof relies on: the name of the table, and the contract
pub fn tests<'a>(p: &'a Program, deps: &'a Deps) -> impl Iterator<Item = (String, String)> + 'a {
    deps.iter()
        .map(|(r, n)| (full_name(p, *r), p.claim_text(*r, &p.rels[*r].claims[*n])))
}

/// Explains a contract that cannot be proven only on dialects that round products
fn rounding_note(d: &dyn Dialect) -> String {
    format!(
        "this can be proven on dialects with exact products, such as duckdb. {} may round the product of two decimals to {} decimal places, so it cannot be proven there",
        d.name(),
        d.product_scale().unwrap_or_default()
    )
}

/// Shows the differences between dialects. Returns (whether any contract is unproven, whether there are errors)
pub fn compare(p: &Program, dialects: &[&'static dyn Dialect], schema: Option<&str>, files: &[SourceFile]) -> (bool, bool) {
    let (mut unproven, mut failed) = (false, false);
    let mut rows = vec![];
    let mut details = vec![];
    for d in dialects {
        let errors = dialect::check(p, *d, schema);
        let warnings = dialect::warnings(p, *d);
        let mut only_here = 0;
        let units = units(p, *d);
        for (p, r, rel, u) in units
            .iter()
            .flat_map(|u| u.program.rels.iter().enumerate().map(move |(r, rel)| (u.program, r, rel, u)))
        {
            for ((c, here), base) in rel.claims.iter().zip(&u.proof.outcomes[r]).zip(&u.exact.outcomes[r]) {
                unproven |= here.is_unproven();
                if let Outcome::Unproven(why) = here
                    && !base.is_unproven()
                {
                    only_here += 1;
                    let mut diagnostic = Diagnostic::new(
                        c.span,
                        format!(
                            "on {0}, cannot prove contract `{2}` of `{1}`",
                            d.name(),
                            full_name(p, r),
                            p.claim_text(r, c)
                        ),
                    );
                    diagnostic.notes = why.iter().map(|w| format!("reason: {w}")).chain([rounding_note(*d)]).collect();
                    details.push(render::diagnostic("unproven", files, &diagnostic));
                }
            }
        }
        for (u, c) in units.iter().flat_map(|u| u.proof.casts.iter().map(move |c| (u, c))) {
            unproven = true;
            if !u.exact.casts.iter().any(|x| x.span == c.span) {
                only_here += 1;
                let mut found = bad_cast(u.program, c);
                found.diagnostic.notes.push(rounding_note(*d));
                details.push(found.render(files));
            }
        }
        unproven |= units.iter().any(|u| !u.proof.not_in.is_empty());
        failed |= !errors.is_empty();
        rows.push(vec![
            d.name().to_string(),
            errors.len().to_string(),
            only_here.to_string(),
            warnings.len().to_string(),
            if d.verified() { "yes" } else { "not yet" }.to_string(),
        ]);
        details.extend(errors.iter().map(|e| render::diagnostic("error", files, e)));
        details.extend(warnings.iter().map(|w| render::diagnostic("warning", files, w)));
    }
    println!("\nDifferences between dialects");
    let header = [
        "dialect",
        "errors",
        "unproven only here",
        "places that may change",
        "tested on a real engine",
    ];
    println!("{}\n", render::table(&header, &rows));
    details.iter().for_each(|d| eprintln!("{d}"));
    (unproven, failed)
}

/// What is proven together. `proof` is the proof for this dialect, `exact` the proof with exact products
pub struct Unit<'a> {
    pub program: &'a Program,
    pub proof: Proof,
    pub exact: Proof,
}

/// Proves each function on its own, and then the sources and models
pub fn units<'a>(p: &'a Program, d: &dyn Dialect) -> Vec<Unit<'a>> {
    let all = p.functions.iter().map(|f| &f.program).chain([p]);
    all.map(|program| Unit {
        program,
        proof: prove_for(program, d.product_scale()),
        exact: prove_for(program, None),
    })
    .collect()
}

/// Keeps only the suggestions to prove a `tested` contract that work on all of these dialects
pub fn suggest_for_all(units: &mut [Unit], dialects: &[&'static dyn Dialect]) {
    for u in units.iter_mut().filter(|u| !u.proof.provable.is_empty()) {
        for scale in dialects.iter().map(|d| d.product_scale()).collect::<HashSet<_>>() {
            let other = prove_for(u.program, scale).provable;
            u.proof
                .provable
                .retain(|(r, n, _)| other.iter().any(|(r2, n2, _)| (r, n) == (r2, n2)));
        }
    }
}

/// Shows the list of contracts and the problems. If `list` is false, leaves out the list and the notes unless something is unproven
pub fn print(units: &[Unit], d: &dyn Dialect, files: &[SourceFile], list: bool) -> Summary {
    let mut s = Summary::default();
    let list = list || units.iter().any(|u| u.proof.outcomes.iter().flatten().any(Outcome::is_unproven));
    for u in units {
        s.casts += casts(u.program, &u.proof).count();
        s.not_in += not_in(u.program, &u.proof).count();
        print_claims(u.program, &u.proof, &mut s, list);
    }
    if list {
        println!();
    }
    let found = units.iter().flat_map(|u| findings(u.program, &u.proof, &u.exact, d));
    for f in found.filter(|f| list || !f.is_note()) {
        s.warnings += f.is_warning() as usize;
        eprintln!("{}", f.render(files));
    }
    if list {
        println!(
            "contracts: {} proven{}, {} conditional, {} tested, {} unproven",
            s.contracts.proven,
            s.contracts.share(),
            s.contracts.conditional,
            s.contracts.tested,
            s.contracts.unproven
        );
        let (more, models) = units.last().map_or((0, 0), |u| beyond_grain(u.program));
        if models > 0 {
            println!("models with a contract other than `grain`: {more} of {models}");
        }
    }
    s
}

fn print_claims(p: &Program, proof: &Proof, s: &mut Summary, list: bool) {
    // Counting is the same even if the list is not shown
    macro_rules! say {
        ($($t:tt)*) => { if list { println!($($t)*) } };
    }
    for (r, rel) in p.rels.iter().enumerate() {
        if rel.is_source() || rel.is_part() {
            continue;
        }
        say!("{} {}{}", kind_name(p, r), full_name(p, r), storage(p, r));
        for (c, o) in rel.claims.iter().zip(&proof.outcomes[r]) {
            s.contracts.add(o);
            let verdict = o.verdict();
            let mark = match verdict {
                Verdict::Proven => GOOD,
                Verdict::Conditional | Verdict::Tested => OPEN,
                Verdict::Unproven => BAD,
            };
            say!("  {mark} {:<12} {}", verdict.name(), p.claim_text(r, c));
            if let Outcome::Proven(deps) = o {
                for (table, test) in tests(p, deps) {
                    say!("{:17}holds only if this test passes: {table}: {test}", "");
                }
            }
        }
    }
}

/// The same problem can be in both parts of a FULL JOIN. Keeps only the first of them
fn once_per_full_join<'a, T>(
    p: &'a Program,
    all: &'a [T],
    rel: impl Fn(&T) -> RelId + 'a,
    same: impl Fn(&T, &T) -> bool + 'a,
) -> impl Iterator<Item = &'a T> {
    let first = |r: RelId| {
        let pairs = p.rels.iter().filter(|x| x.full_join().is_some()).filter_map(|x| x.parts());
        pairs.map(|(parts, _)| (parts[0], parts[1])).find(|(_, b)| *b == r).map(|(a, _)| a)
    };
    all.iter().filter(move |x| {
        let first = first(rel(x));
        !all.iter().any(|y| Some(rel(y)) == first && same(x, y))
    })
}

fn casts<'a>(p: &'a Program, proof: &'a Proof) -> impl Iterator<Item = &'a BadCast> {
    once_per_full_join(p, &proof.casts, |c| c.rel, |a, b| a.span == b.span)
}

fn not_in<'a>(p: &'a Program, proof: &'a Proof) -> impl Iterator<Item = &'a BadNotIn> {
    once_per_full_join(p, &proof.not_in, |n| n.rel, |a, b| a.table == b.table)
}

/// Unproven contracts, gaps in `case`, ties in orders and `tested` contracts that need no test
pub fn findings(p: &Program, proof: &Proof, exact: &Proof, d: &dyn Dialect) -> Vec<Finding> {
    let mut out = vec![];
    for r in 0..p.rels.len() {
        for (n, o) in proof.outcomes[r].iter().enumerate() {
            let Outcome::Unproven(why) = o else { continue };
            let mut why: Vec<String> = why.iter().map(|w| format!("reason: {w}")).collect();
            if !exact.outcomes[r][n].is_unproven() {
                why.push(rounding_note(d));
            }
            out.push(failure(p, proof, r, n, why, d.product_scale()));
        }
    }
    out.extend(casts(p, proof).map(|c| bad_cast(p, c)));
    out.extend(not_in(p, proof).map(|n| bad_not_in(p, n)));
    for gap in once_per_full_join(p, &proof.gaps, |g| g.rel, |a, b| a.column == b.column) {
        let place = match gap.column {
            Some(c) => format!("column `{}` of ", p.rels[gap.rel].cols[c].name),
            None => String::new(),
        };
        let mut d = Diagnostic::new(
            p.rels[gap.rel].span,
            format!(
                "the case in {place}`{}` does not cover every row. The result is NULL for the rows it misses",
                full_name(p, gap.rel)
            ),
        );
        d.notes = gap.notes.clone();
        d.notes
            .push("if this is intended, write `else null` to turn off this warning".into());
        out.push(Finding::new("warning", d));
    }
    for tie in &proof.ties {
        let q = p.rels[tie.rel].query().expect("`over` appears only in a SELECT");
        let mut d = Diagnostic::new(
            p.rels[tie.rel].span,
            format!(
                "the order of {} in `{}` can have ties, so it is not fixed which row comes first",
                tie.column
                    .map_or(tie.place.into(), |c| format!("column `{}`", p.rels[tie.rel].cols[c].name)),
                full_name(p, tie.rel),
            ),
        );
        d.notes
            .push("with ties, the result can change on each run even if the data is the same".into());
        d.notes.push(if tie.add.is_empty() {
            "add columns that identify a single row to the end of `order by`".into()
        } else {
            let cols: Vec<_> = tie
                .add
                .iter()
                .map(|(t, c)| format!("`{}`", p.show(q, &Expr::Col(*t, *c))))
                .collect();
            format!("add {} to the end of `order by` to make the order unique", cols.join(", "))
        });
        out.push(Finding::new("warning", d));
    }
    out.extend(proof.provable.iter().map(|(r, n, o)| needs_no_test(p, *r, *n, o)));
    out
}

fn needs_no_test(p: &Program, r: RelId, n: usize, o: &Outcome) -> Finding {
    let c = &p.rels[r].claims[n];
    let mut d = Diagnostic::new(
        c.span,
        format!("contract `{}` can be proven, so it needs no test", p.claim_text(r, c)),
    );
    let proven = Claim { tested: None, ..c.clone() };
    d.notes.push(format!("write `{}` instead", p.claim_text(r, &proven)));
    if let Outcome::Proven(deps) = o {
        d.notes
            .extend(tests(p, deps).map(|(table, test)| format!("the proof relies on {table}: {test}")));
    }
    Finding::new("note", d)
}

fn bad_not_in(p: &Program, n: &BadNotIn) -> Finding {
    let q = p.rels[n.rel].query().expect("`in` is in a SELECT");
    let t = &q.tables[n.table];
    let x = t.not_in.as_ref().expect("a `not in`");
    let mut d = Diagnostic::new(
        x.span,
        format!(
            "cannot prove that no NULL is involved in this `not in` in `{}`",
            full_name(p, n.rel)
        ),
    );
    if n.of {
        let of = p.show(q, &x.of);
        d.notes
            .push(format!("reason: `{of}` can be NULL, and with one NULL, `not in` removes all rows"));
        d.notes
            .push(format!("to leave out NULL, add `{of} is not null` to the WHERE inside `not in`"));
    }
    if n.value {
        let value = p.show(q, &x.value);
        d.notes
            .push(format!("reason: `{value}` can be NULL, and `not in` removes those rows"));
        d.notes
            .push(format!("to remove them on purpose, add `{value} is not null` to the WHERE"));
    }
    d.notes.push(format!(
        "to keep the rows without a match, write `not exists (select 1 from {} where {})`",
        if p.rels[t.rel].short_name() == t.alias {
            p.rels[t.rel].name.clone()
        } else {
            format!("{} {}", p.rels[t.rel].name, t.alias)
        },
        t.on.as_ref().map_or(String::new(), |on| p.show(q, on))
    ));
    Finding::new("unproven", d)
}

fn bad_cast(p: &Program, c: &BadCast) -> Finding {
    let q = p.rels[c.rel].query().expect("a `cast` is in a SELECT");
    let Expr::Cast { x, to, .. } = &c.expr else {
        unreachable!("only `cast`s are reported")
    };
    let place = c
        .column
        .map_or(String::new(), |i| format!("column `{}` of ", p.rels[c.rel].cols[i].name));
    let text = p.show(q, x);
    let mut d = Diagnostic::new(
        c.span,
        format!(
            "cannot prove that `{}` in {place}`{}` never fails",
            p.show(q, &c.expr),
            full_name(p, c.rel)
        ),
    );
    d.notes.push(if c.values.is_empty() {
        format!("reason: `{text}` can be a text that is not {}", to.name())
    } else {
        let values: Vec<_> = c.values.iter().map(|v| p.show(q, v)).collect();
        format!("reason: `{text}` can be {}", values.join(" or "))
    });
    if let Expr::Col(t, i) = **x
        && let rel = &p.rels[q.tables[t].rel]
        && let RelKind::Source { not_null, .. } = &rel.kind
        && c.values.is_empty()
    {
        let name = &rel.cols[i].name;
        let null = if not_null[i] {
            String::new()
        } else {
            format!("{name} is null or ")
        };
        d.notes.push(format!(
            "if every value can be converted, add `check ({null}try_cast({name} as {}) is not null)` to the column in source `{}`",
            to.name(),
            rel.name
        ));
    }
    d.notes
        .push("to get NULL for values that cannot be converted, write `try_cast`".into());
    Finding::new("unproven", d)
}

fn failure(p: &Program, proof: &Proof, r: RelId, n: usize, mut notes: Vec<String>, product_scale: Option<u32>) -> Finding {
    let c = &p.rels[r].claims[n];
    let text = p.claim_text(r, c);
    let found = counterexample(p, r, &c.kind);
    let explanation = explain(p, proof, r, &c.kind);
    if let (ClaimKind::Grain(g), Some(e)) = (&c.kind, &explanation) {
        let candidates = grain_candidates(p, proof, r);
        notes.extend(grain_notes(p, r, g, e, found.is_some(), !candidates.is_empty()));
        notes.extend(candidates_note(p, r, &candidates));
    } else if matches!(c.kind, ClaimKind::Grain(_)) {
        notes.extend(candidates_note(p, r, &grain_candidates(p, proof, r)));
    }
    let message = if found.is_some() {
        format!("contract `{text}` is false (counterexample found)")
    } else {
        notes.push("no counterexample was found. The contract may be correct, but sqpt cannot prove it".into());
        let upstream = p
            .upstream(r)
            .into_iter()
            .filter(|u| *u != r)
            .any(|u| proof.outcomes[u].iter().any(Outcome::is_unproven));
        let missing = missing_contracts(p, proof, r, n, product_scale);
        if let Some(missing) = &missing {
            notes.push(add_contracts(p, missing));
        } else if upstream {
            notes.push(
                "there is an unproven contract upstream. Unproven contracts cannot be used in proofs, so fix the upstream one first".into(),
            );
        }
        if missing.is_none() && !p.is_function {
            notes.push("if you know why it cannot be proven, check it on the real data with `tested ... because 'reason'`".into());
        }
        format!("cannot prove contract `{text}`")
    };
    Finding {
        level: if found.is_some() { "violated" } else { "unproven" },
        diagnostic: Diagnostic {
            span: c.span,
            message,
            notes,
        },
        places: explanation.map(|e| fanouts(p, r, &e)).unwrap_or_default(),
        example: found.map(|ce| example(p, r, c, &ce)).unwrap_or_default(),
    }
}

/// The contracts to add upstream, which are known to work
fn add_contracts(p: &Program, missing: &[(RelId, Claim)]) -> String {
    let lines = missing
        .iter()
        .map(|(t, c)| format!("\nin {} `{}`: {}", kind_name(p, *t), full_name(p, *t), p.claim_text(*t, c)));
    let it = if missing.len() == 1 { "this contract" } else { "these contracts" };
    format!("to prove it, add {it}:{}", lines.collect::<String>())
}

fn example(p: &Program, r: RelId, c: &Claim, ce: &Counterexample) -> String {
    let show = |r: RelId, rows: &[Vec<sqpt_core::eval::Value>]| {
        let h: Vec<&str> = p.rels[r].cols.iter().map(|c| c.name.as_str()).collect();
        let rows: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|v| v.to_string()).collect()).collect();
        render::table(&h, &rows)
    };
    let mut s = String::from("  example data that breaks the contract:\n");
    // A function without parameters has no table to show
    for (t, rows) in ce.sources.iter().filter(|(t, _)| !p.rels[*t].cols.is_empty()) {
        s += &format!("\n  {}\n{}\n", p.rels[*t].name, show(*t, rows));
    }
    s += &format!("\n  → result of {}\n{}\n", p.rels[r].name, show(r, &ce.output));
    if let ClaimKind::SumEq(i, t, j) = c.kind
        && let Some((actual, expected)) = &ce.sums
    {
        s += &format!(
            "\n  sum({}) is {actual}, but sum({}.{}) is {expected}\n",
            p.rels[r].cols[i].name, p.rels[t].name, p.rels[t].cols[j].name
        );
    }
    s
}
