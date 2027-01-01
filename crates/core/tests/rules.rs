//! Unit tests for each of the rules in chapter 4.

use sqpt_core::ir::Program;
use sqpt_core::prove::{Outcome, prove};
use sqpt_core::search::counterexample;

const SOURCES: &str = "
source a (id int not null, k int, v int check (v >= 0)) grain id;
source b (id int, k int, w int not null) grain id;
source c (x int not null, y int, z int) grain x, y;
source u (x int not null, d decimal check (d > 0)) grain unknown;
";

fn compile(models: &str) -> Program {
    // Add the tables in the database to the sources
    let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
    let items = sqpt_syntax::parse(0, &format!("{src}{models}")).unwrap_or_else(|e| panic!("{models}: {e:?}"));
    sqpt_core::resolve(items).unwrap_or_else(|e| panic!("{models}: {e:?}"))
}

/// The result of the last contract of the last model
fn last(models: &str) -> (Program, Outcome) {
    let p = compile(models);
    let o = prove(&p).outcomes.last().unwrap().last().unwrap().clone();
    (p, o)
}

fn check(query: &str, contract: &str, proven: bool) {
    // If the grain is not the subject, fill it in with tested
    let grain = if contract.starts_with("grain") {
        String::new()
    } else {
        let first = query
            .trim_start_matches("select ")
            .trim_start_matches("distinct ")
            .split([',', ' '])
            .next()
            .unwrap()
            .split('.')
            .next_back()
            .unwrap();
        let first = if first.contains('(') {
            query.split(" as ").nth(1).unwrap().split([' ', ',']).next().unwrap()
        } else {
            first
        };
        format!("grain {first} tested because 'x' ")
    };
    let (p, o) = last(&format!("model m {grain}{contract} as {query};"));
    assert_eq!(matches!(o, Outcome::Proven(_)), proven, "{query} / {contract}: {o:?}");
    // The unproven examples are all really wrong, so a counterexample must be found
    if !proven {
        let r = p.rels.len() - 1;
        assert!(
            counterexample(&p, r, &p.rels[r].claims.last().unwrap().kind).is_some(),
            "no counterexample: {query} / {contract}"
        );
    }
}

#[test]
fn handoff_table() {
    for (q, c, want) in [
        ("select k from a", "grain k", false),
        ("select a.id from a join b on a.k = b.id", "grain id", true),
        ("select a.id from a join b on a.k = b.k", "grain id", false),
        ("select a.id from a left join c on a.k = c.x", "grain id", false),
        ("select a.id from a left join c on a.k = c.x and c.y = 1", "grain id", true),
        ("select b.id from a left join b on a.k = b.id", "grain id", false),
        ("select distinct k from a", "grain k", true),
        ("select distinct b.id, b.w from a left join b on a.k = b.k", "grain id", false),
        // NULL means "not set", so it violates a comparison contract (decided on 2026-12-31)
        ("select k, sum(v) as s from a group by k", "ensures s >= 0", false),
        ("select k, sum(v) as s from a group by k", "ensures s is null or s >= 0", true),
        ("select k, sum(v) as s from a group by k", "ensures s is not null", false),
        ("select k, sum(w) as s from b where w >= -2 group by k", "ensures s >= -2", false),
        ("select a.id, a.v from a join b on a.k = b.id", "ensures sum(v) = sum(a.v)", false),
        (
            "select a.id, a.v from a left join b on a.k = b.id",
            "ensures sum(v) = sum(a.v)",
            true,
        ),
    ] {
        check(q, c, want);
    }
}

#[test]
fn grain_rules() {
    for (q, c, want) in [
        // An equation between right columns does not determine the matching row from the left side
        ("select a.id from a left join b on b.id = b.k", "grain id", false),
        // Left columns in ON also affect whether there is a match through conditions other than equations
        ("select a.id from a left join b on a.k = b.id and a.v > 0", "grain id", true),
        (
            "select distinct a.k, b.w from a left join b on a.k = b.id and a.v > 0",
            "grain k",
            false,
        ),
        ("select distinct a.k, b.w from a left join b on a.k = b.id", "grain k", true),
        ("select a.id from a join b on a.k = b.id or a.k = 1", "grain id", false),
        ("select id from u join a on u.x = a.id", "grain id", false),
        ("select sum(v) as s from a", "grain s", true),
        ("select k, id, count(*) as n from a group by k, id", "grain id", true),
        ("select k, id, count(*) as n from a group by k, id", "grain k", false),
        ("select k + 1 as k1, count(*) as n from a group by k + 1", "grain k1", true),
        ("select a.id from a cross join b", "grain id", false),
        ("select x from c where y = 1", "grain x", true),
        ("select x from c where y = 1 or y = 2", "grain x", false),
        ("select a.id from a left join u on a.id = u.x", "grain id", false),
    ] {
        check(q, c, want);
    }
}

#[test]
fn null_and_range_rules() {
    for (q, c, want) in [
        ("select a.id, b.w from a left join b on a.k = b.id", "ensures w is not null", false),
        (
            "select a.id, b.w from a left join b on a.k = b.id where b.w > 0",
            "ensures w is not null and w >= 1",
            true,
        ),
        ("select id, k from a where k = 1", "ensures k is not null and k = 1", true),
        ("select id, k from a where not k = 1", "ensures k is not null", true),
        ("select id, coalesce(k, 0) as k from a", "ensures k is not null", true),
        ("select id, case when k > 0 then 1 end as f from a", "ensures f is not null", false),
        (
            "select id, case when k > 0 then 1 else 0 end as f from a",
            "ensures f is not null and f >= 0 and f <= 1",
            true,
        ),
        ("select k, sum(w) as s from b group by k", "ensures s is not null", true),
        ("select sum(w) as s from b", "ensures s is not null", false),
        ("select count(*) as n from b", "ensures n is not null and n >= 0", true),
        ("select count(*) as n from b", "ensures n >= 1", false),
        ("select k, count(*) as n from b group by k", "ensures n >= 1", true),
        ("select k, count(v) as n from a group by k", "ensures n >= 1", false),
        ("select id, v * v + 1 as s from a", "ensures s is null or s >= 1", true),
        ("select id, v - 1 as s from a", "ensures s >= 0", false),
        ("select id, -v as s from a", "ensures s <= 0 or s is null", true),
        ("select k, sum(-v) as s from a group by k", "ensures s is null or s <= 0", true),
        (
            "select id, w * k as s from b where w between 0 and 2 and k in (1, 3)",
            "ensures s <= 6 and s >= 0",
            true,
        ),
        ("select x, d from u", "ensures d is null or d > 0", true),
        (
            "select k, max(v) as s from a group by k having max(v) < 10",
            "ensures s is not null and s <= 9",
            true,
        ),
    ] {
        check(q, c, want);
    }
}

#[test]
fn sum_rules() {
    for (q, c, want) in [
        ("select k, sum(v) as s from a group by k", "ensures sum(s) = sum(a.v)", true),
        (
            "select k, sum(distinct v) as s from a group by k",
            "ensures sum(s) = sum(a.v)",
            false,
        ),
        ("select id, v from a where v > 1", "ensures sum(v) = sum(a.v)", false),
        ("select distinct k, v from a", "ensures sum(v) = sum(a.v)", false),
        (
            "select k, sum(v) as s from a group by k having count(*) > 1",
            "ensures sum(s) = sum(a.v)",
            false,
        ),
        (
            "select a.k, sum(a.v) as s from a left join b on a.k = b.k group by a.k",
            "ensures sum(s) = sum(a.v)",
            false,
        ),
        (
            "select b.k, sum(a.v) as s from a left join b on a.k = b.id group by b.k",
            "ensures sum(s) = sum(a.v)",
            true,
        ),
        (
            "select a.id, b.w from a left join b on a.k = b.id",
            "ensures sum(w) = sum(b.w)",
            false,
        ),
        ("select sum(v) as s from a", "ensures sum(s) = sum(a.v)", true),
    ] {
        check(q, c, want);
    }
}

#[test]
fn sum_passes_through_ctes_and_models() {
    let (_, o) = last(
        "model m1 grain id as with x grain id as (select id, k, v from a) select id, k, v from x;
         model m2 grain k ensures sum(s) = sum(a.v) as with x grain k as (select k, sum(v) as s from m1 group by k) select k, s from x;",
    );
    assert_eq!(o, Outcome::Proven(Default::default()));
}

#[test]
fn unproven_claims_are_not_assumed() {
    let p = compile(
        "model m1 grain k as select k from a;
         model m2 grain k as select k from m1;",
    );
    let o = prove(&p).outcomes;
    assert!(matches!(o[4][0], Outcome::Unproven(_)));
    assert!(matches!(o[5][0], Outcome::Unproven(_)));
}

#[test]
fn proofs_record_the_tests_they_rely_on() {
    let p = compile(
        "model m1 grain k tested because 'r' tested v >= 5 because 'q' as select k, v from a;
         model m2 grain k ensures v >= 0 ensures v >= 3 as select k, v from m1;",
    );
    let o = prove(&p).outcomes;
    assert_eq!(o[4], [Outcome::Tested, Outcome::Tested]);
    assert_eq!(o[5][0], Outcome::Proven([(4, 0)].into()));
    assert_eq!(o[5][2], Outcome::Proven([(4, 1)].into()));
}

/// The row of `m2` is there only if the test of `m1` passes. So what is known about `m2` also relies on that test
#[test]
fn matches_record_the_tests_they_rely_on() {
    let p = compile(
        "model m1 grain id tested v is not null because 'r' as select id, v from a;
         model m2 grain id ensures n > 0 as select id, 5 as n from b;
         model m3 grain id ensures id = 1 implies n is not null ensures id = 1 implies n > 0 as
         select m1.id, m2.n from m1 left join m2 on m1.id = m2.id where m1.v is null or m2.id is not null;",
    );
    let o = prove(&p).outcomes;
    for n in [1, 2] {
        let Outcome::Proven(tests) = &o[6][n] else { panic!("{:?}", o[6]) };
        assert!(tests.contains(&(4, 1)), "{tests:?}");
    }
}

#[test]
fn missing_grain_lists_candidates() {
    let p = compile("model m as select a.id, b.w, a.k from a left join b on a.k = b.id;");
    assert_eq!(prove(&p).missing_grain, [(4, vec![vec![0]])]);
}

#[test]
fn name_errors() {
    for (m, want) in [
        ("model m grain k as select k from a join b on a.id = b.id;", "several tables"),
        ("model m grain id as select id from a where id = '1';", "different types"),
        ("model m grain id as select id from a where k = null;", "NULL"),
        ("model m grain x as select x from m;", "circular"),
        (
            "model m grain x as select x from n; model n grain x as select x from m;",
            "circular",
        ),
        (
            "model m grain x as with a grain x as (select x from c) select x from a;",
            "the same name",
        ),
        ("model m grain id as select id, sum(v) as s from a group by k;", "GROUP BY"),
        ("model m grain id as select id from a where sum(v) > 1;", "aggregate functions"),
        ("model m grain id as select id, v + 1 from a;", "needs a name"),
        ("model m grain q as select id from a;", "`q`"),
        ("model m grain id as select id from zz;", "`zz`"),
        (
            "model t grain id as select id from raw; source raw from t (id int) grain id;",
            "same name as the table of a source",
        ),
        (
            "model m2 grain id as select id from x; model m grain id as with x grain id as (select id from a) select id from x;",
            "`x`",
        ),
    ] {
        let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
        let e = sqpt_core::resolve(sqpt_syntax::parse(0, &format!("{src}{m}")).unwrap()).expect_err(m);
        assert!(e[0].message.contains(want), "{m}: {}", e[0].message);
    }
}

#[test]
fn evaluator_treats_equal_numbers_of_different_kinds_as_equal() {
    // The decimal 1.0 gets into a floating-point column. Treating it as a different value would miss this counterexample
    let p = compile(
        "model m1 grain id as select id, w / 1 as f from b;
         model m grain f as select coalesce(m1.f, 1.0) as f from a left join m1 on a.k = m1.id where a.id <= 2 and coalesce(m1.f, 1.0) = 1;",
    );
    assert!(counterexample(&p, 5, &p.rels[5].claims[0].kind).is_some());
}

#[test]
fn implications() {
    let labeled =
        "select id, case when k = 1 then 'x' when k > 5 then 'y' else 'z' end as l, case when k = 1 then 0 else v end as n from a";
    for (q, c, want) in [
        (
            "select id, case when k = 1 then 0 else 5 end as n, k from a",
            "ensures k = 1 implies n = 0",
            true,
        ),
        (
            "select id, case when k = 1 then 0 else 5 end as n, k from a",
            "ensures k = 2 implies n = 5",
            true,
        ),
        (
            "select id, case when k = 1 then 0 else 5 end as n, k from a",
            "ensures k = 2 implies n = 0",
            false,
        ),
        // Follow a label back to the original condition
        (labeled, "ensures l = 'x' implies n = 0", true),
        (labeled, "ensures l = 'y' implies n is not null", false),
        (labeled, "ensures l = 'z' implies (n is null or n >= 0)", true),
        (labeled, "ensures l = 'w' implies n = 100", true),
        // Rows where the left side is NULL are not checked
        ("select id, k, v from a", "ensures k is null implies v is not null", false),
        ("select id, k from a", "ensures k = 1 implies k is not null and k >= 1", true),
        // A NULL on the right side is a violation
        (
            "select id, case when k = 1 then v else 0 end as n, k from a",
            "ensures k = 1 implies n >= 0",
            false,
        ),
        ("select id, coalesce(v, 0) as n, k from a", "ensures k = 1 implies n >= 0", true),
        ("select id, v as n, v from a", "ensures v is not null implies n >= 0", true),
        // The earlier condition is "not true", not "false". A NULL k also reaches else
        (
            "select id, case when k > 0 then 1 else 0 end as f, k from a",
            "ensures f = 0 implies k <= 0",
            false,
        ),
        (
            "select id, case when w > 0 then 1 else 0 end as f, w from b",
            "ensures f = 0 implies w <= 0",
            true,
        ),
        // Aggregates: a condition on the keys is the same for the whole group
        (
            "select k, sum(case when k = 1 then 0 else 1 end) as s from a group by k",
            "ensures k = 1 implies s = 0",
            true,
        ),
        ("select k, count(*) as n from a group by k", "ensures n = 0 implies k = 5", true),
        // A branch inside a key can differ between the rows of a group
        (
            "select max(w) - min(w) as d, case when w > 5 then 1 when w < 0 then 1 else 0 end as f from b where w between -3 and 8 group by case when w > 5 then 1 when w < 0 then 1 else 0 end",
            "ensures f = 1 implies d <= 2",
            false,
        ),
        (
            "select a.id, b.w, b.id as b_id from a left join b on a.k = b.id",
            "ensures b_id = 1 implies w is not null",
            true,
        ),
    ] {
        check(q, c, want);
    }
}

#[test]
fn columns_that_are_null() {
    for (q, c, want) in [
        ("select id, k from a where k is null", "ensures k is null", true),
        ("select id, k + v as s, k from a where k is null", "ensures s is null", true),
        ("select id, k from a", "ensures k is null", false),
        (
            "select id, k, case when k = 1 then null else v end as n from a",
            "ensures k = 1 implies n is null",
            true,
        ),
        // A NULL k also reaches else
        (
            "select id, k, case when k <> 1 then v end as n from a",
            "ensures k is null implies n is null",
            true,
        ),
        (
            "select id, k, case when k = 1 then null else v end as n from a",
            "ensures k is null implies n is null",
            false,
        ),
        (
            "select id, coalesce(k, v) as n, k from a",
            "ensures k is null implies n is null",
            false,
        ),
        // The right side of a LEFT JOIN is NULL only in rows without a match
        ("select a.id, b.w from a left join b on a.k = b.id", "ensures w is null", false),
        // A total is NULL only if all of its rows are
        (
            "select k, sum(v) as s from a group by k",
            "ensures k is null implies s is null",
            false,
        ),
        // Forms that allow NULL
        ("select id, k from a where k is null", "ensures k is null or k = 3", true),
    ] {
        check(q, c, want);
    }
    let first = "model m1 grain id ensures k = 1 implies n is null as select id, k, case when k = 1 then null else v end as n from a;";
    let (_, o) = last(&format!(
        "{first} model m2 grain id ensures n is null as select id, n from m1 where k = 1;"
    ));
    assert!(matches!(o, Outcome::Proven(_)), "{o:?}");
}

/// `check` is only "not false", so NULL needs care
#[test]
fn rules_across_columns_in_a_check() {
    let proven = |not_null: &str, check: &str, contract: &str| {
        let src = format!(
            "source o from raw.o (id int not null, s text {not_null}, n int, m int not null check ({check})) grain id;
             model x grain id ensures {contract} as select id, s, n, m from o;"
        );
        let p = resolve(&src).unwrap();
        let o = prove(&p).outcomes.last().unwrap().last().unwrap().clone();
        let proven = matches!(o, Outcome::Proven(_));
        let found = counterexample(&p, 1, &p.rels[1].claims.last().unwrap().kind).is_some();
        assert_ne!(proven, found, "{src}: {o:?}");
        proven
    };
    for not_null in ["", "not null"] {
        assert!(proven(not_null, "s <> 'c' or n is null", "s = 'c' implies n is null"));
        assert!(proven(not_null, "n is not null or s = 'c'", "s = 'o' implies n is not null"));
        assert!(proven(not_null, "s <> 'c' or m = 0", "s = 'c' implies m = 0"));
        // `n = 0` can be NULL, and then the check passes
        assert!(!proven(not_null, "s <> 'c' or n = 0", "s = 'c' implies n = 0"));
        assert!(proven(not_null, "s <> 'c' or n = 0", "s = 'c' implies (n is null or n = 0)"));
        assert!(!proven(not_null, "s <> 'c' or n is null", "s = 'o' implies n is null"));
    }
    // Each part of `and` is a rule of its own
    let both = "(s <> 'c' or n is null) and (s = 'c' or n is not null)";
    assert!(proven("not null", both, "s = 'c' implies n is null"));
    assert!(proven("not null", both, "s = 'o' implies n is not null"));
}

#[test]
fn implications_pass_through_models() {
    let first = "model m1 grain id ensures s = 'c' implies n = 0
        as select id, case when k = 1 then 'c' else 'o' end as s, case when k = 1 then 0 else 7 end as n from a;";
    let proven = |m: &str| matches!(last(&format!("{first} {m}")).1, Outcome::Proven(_));
    assert!(proven(
        "model m2 grain id ensures s = 'c' implies n = 0 as select id, s, n from m1;"
    ));
    assert!(proven("model m2 grain id ensures n = 0 as select id, n from m1 where s = 'c';"));
    assert!(proven(
        "model m2 grain s ensures s = 'c' implies t = 0 as select s, sum(n) as t from m1 group by s;"
    ));
    assert!(!proven(
        "model m2 grain id ensures s = 'o' implies n = 0 as select id, s, n from m1;"
    ));
    // Not applied to rows without a match in a LEFT JOIN
    assert!(!proven(
        "model m2 grain id ensures s = 'c' implies n = 0 as select a.id, coalesce(x.s, 'c') as s, x.n from a left join m1 x on a.k = x.id;"
    ));
}

const STATUS: &str = "source o from raw.o (id int not null, s text not null check (s in ('new', 'paid', 'cancelled')),
    n text check (n in ('x', 'y')), f bool not null, r int not null check (r between 1 and 3)) grain id;";

#[test]
fn possible_values_and_gaps() {
    // (expression, contract, whether it can be proven, text in the warning about a gap, or None for no warning)
    for (e, c, want, gap) in [
        (
            "case when s in ('new', 'paid') then 'ok' when s = 'cancelled' then 'ng' end",
            "x in ('ok', 'ng')",
            true,
            None,
        ),
        (
            "case s when 'new' then 1 when 'paid' then 2 else 3 end",
            "x in (1, 2, 3)",
            true,
            None,
        ),
        (
            "case when s = 'new' then 'ok' when s = 'paid' then 'ng' end",
            "x in ('ok', 'ng')",
            false,
            Some("is 'cancelled'"),
        ),
        (
            "case when s = 'new' then 'ok' when s = 'paid' then 'ng' end",
            "x is null or x in ('ok', 'ng')",
            true,
            Some("'cancelled'"),
        ),
        ("case when s = 'new' then 'ok' else null end", "x is null or x = 'ok'", true, None),
        // Even if all possible values are listed, NULL remains
        ("case when n in ('x', 'y') then 1 end", "x is not null", false, Some("is NULL")),
        (
            "case when n in ('x', 'y') then 1 when n is null then 0 end",
            "x is not null",
            true,
            None,
        ),
        ("case when f then 'a' when not f then 'b' end", "x in ('a', 'b')", true, None),
        ("case when r = 1 then 'a' when r >= 2 then 'b' end", "x in ('a', 'b')", true, None),
        (
            "case when r = 1 then 'a' when r = 2 then 'b' end",
            "x is not null",
            false,
            Some("is 3"),
        ),
        (
            "case when s <> 'new' then s else 'paid' end",
            "x in ('paid', 'cancelled')",
            true,
            None,
        ),
        ("s", "x in ('new', 'paid')", false, None),
        ("coalesce(n, 'z')", "x in ('x', 'y', 'z')", true, None),
    ] {
        let src = format!("{STATUS} model m grain id ensures {c} as select id, {e} as x from o;");
        let p = sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap();
        let proof = prove(&p);
        let o = proof.outcomes[1].last().unwrap();
        assert_eq!(matches!(o, Outcome::Proven(_)), want, "{e} / {c}: {o:?}");
        if !want {
            assert!(
                counterexample(&p, 1, &p.rels[1].claims[1].kind).is_some(),
                "no counterexample: {e} / {c}"
            );
        }
        let notes = proof.gaps.iter().flat_map(|g| g.notes.clone()).collect::<Vec<_>>().join("\n");
        match gap {
            None => assert!(proof.gaps.is_empty(), "{e}: {notes}"),
            Some(g) => assert!(notes.contains(g), "{e}: {notes}"),
        }
    }
}

#[test]
fn gaps_consider_filters_and_places() {
    let gaps = |q: &str| {
        let src = format!("{STATUS} model m grain c tested because 'x' as {q};");
        prove(&sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap()).gaps.len()
    };
    let case = "case when s = 'new' then 1 when s = 'paid' then 2 end";
    assert_eq!(gaps(&format!("select {case} as c from o")), 1);
    // Values removed by WHERE are not a gap
    assert_eq!(gaps(&format!("select {case} as c from o where s <> 'cancelled'")), 0);
    // A case in WHERE is calculated before rows are removed
    assert_eq!(gaps(&format!("select id as c from o where {case} = 1")), 1);
    // A case inside an aggregate, and the same case in GROUP BY and SELECT (only one warning)
    assert_eq!(gaps(&format!("select sum({case}) as c from o")), 1);
    assert_eq!(gaps(&format!("select {case} as c, count(*) as n from o group by {case}")), 1);
}

#[test]
fn possible_values_pass_through_models() {
    let src = format!(
        "{STATUS} model m1 grain id ensures l in ('ok', 'ng') as select id, case when s = 'cancelled' then 'ng' else 'ok' end as l from o;
         model m2 grain id ensures v in (0, 1) as select id, case l when 'ok' then 1 when 'ng' then 0 end as v from m1;
         model m3 grain id ensures v in (0, 1) as select o.id, case m1.l when 'ok' then 1 when 'ng' then 0 end as v from o left join m1 on o.r = m1.id;"
    );
    let proof = prove(&sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap());
    assert!(matches!(proof.outcomes[2][1], Outcome::Proven(_)));
    // A row without a match in a LEFT JOIN matches no condition
    assert!(matches!(proof.outcomes[3][1], Outcome::Unproven(_)));
    assert_eq!(proof.gaps.len(), 1);
}

const F: &str = "source o from raw.o (id int not null, amount int check (amount >= 0), price decimal not null, cancelled_at date) grain id;
    function net(amount int, cancelled_at date) returns int
    ensures cancelled_at is not null implies result = 0
    ensures (cancelled_at is null and amount >= 0) implies result >= 0
    as case when cancelled_at is not null then 0 else amount end;";

fn resolve(src: &str) -> Result<Program, String> {
    let items = sqpt_syntax::parse(0, src).map_err(|e| e.message)?;
    sqpt_core::resolve(items).map_err(|e| e.iter().map(|d| d.message.clone()).collect::<Vec<_>>().join(" / "))
}

#[test]
fn function_contracts() {
    let p = resolve(F).unwrap();
    let proof = prove(&p.functions[0].program);
    assert!(
        proof.outcomes[1].iter().all(|o| matches!(o, Outcome::Proven(_))),
        "{:?}",
        proof.outcomes
    );

    // A contract that a NULL argument violates, and its counterexample
    let p = resolve("function f(a int) returns int ensures a >= 0 implies result > 0 ensures result is not null as a + 1;").unwrap();
    let f = &p.functions[0].program;
    let proof = prove(f);
    assert!(matches!(proof.outcomes[1][0], Outcome::Proven(_)));
    assert!(matches!(proof.outcomes[1][1], Outcome::Unproven(_)));
    assert!(counterexample(f, 1, &f.rels[1].claims[1].kind).is_some());
    // The warning about a gap appears only at the definition
    let p = resolve(&format!(
        "{F} function g(a int) returns int as case when a > 0 then 1 end; model m grain id as select id, g(amount) as x from o;"
    ))
    .unwrap();
    assert_eq!(prove(&p.functions[1].program).gaps.len(), 1);
    assert_eq!(prove(&p).gaps.len(), 0);
}

#[test]
fn functions_are_expanded_where_used() {
    for (m, want) in [
        // Properties of the calculation can be used even if they are not in the function contracts
        (
            "model m grain id ensures x is null or x >= 0 as select id, net(amount, cancelled_at) as x from o;",
            true,
        ),
        (
            "model m grain id ensures c is not null implies x = 0 as select id, cancelled_at as c, net(amount, cancelled_at) as x from o;",
            true,
        ),
        // The same name in an argument and inside the function does not get mixed up
        (
            "function swap(a int, b int) returns int as a - b; model m grain id ensures x = -1 as select id, swap(1, 2) as x from o;",
            true,
        ),
        (
            "function sub(b int, a int) returns int as a - b; function twice(a int, b int) returns int as sub(a, b) + sub(b, a);
          model m grain id ensures x = 0 as select id, twice(1, 5) as x from o;",
            true,
        ),
        (
            "model m grain id ensures x is not null as select id, net(amount, cancelled_at) as x from o;",
            false,
        ),
        // Inside and outside an aggregate
        (
            "model m grain k ensures x is null or x >= 0 as select net(amount, cancelled_at) as k, sum(net(amount, cancelled_at)) as x
          from o group by net(amount, cancelled_at);",
            true,
        ),
        (
            "model m grain k ensures x is null or x >= 0 as select id as k, net(sum(amount), null_date) as x from o2 group by id, null_date;",
            true,
        ),
        (
            "function rate() returns decimal as 0.1; model m grain id ensures x = 0.1 as select id, rate() as x from o;",
            true,
        ),
        // The parameter is decimal, but an int argument stays int
        (
            "function same(a decimal) returns decimal as a; model m grain id ensures x is not null as select id, same(id) as x from o;",
            true,
        ),
        (
            "function half(a int) returns float as a / 2; model m grain id ensures id is not null as select id, half(amount) as x from o;",
            true,
        ),
    ] {
        let extra = "source o2 from raw.o2 (id int not null, amount int check (amount >= 0), null_date date) grain unknown;";
        let p = resolve(&format!("{F} {extra} {m}")).unwrap_or_else(|e| panic!("{m}: {e}"));
        let r = p.rels.iter().position(|r| r.name == "m").unwrap();
        let o = prove(&p).outcomes[r].last().unwrap().clone();
        assert_eq!(matches!(o, Outcome::Proven(_)), want, "{m}: {o:?}");
    }
}

/// Runs with the same stack size as the CLI and the editor server
#[test]
fn function_errors() {
    let thread = std::thread::Builder::new().stack_size(64 << 20);
    thread.spawn(check_function_errors).unwrap().join().unwrap();
}

fn check_function_errors() {
    let nested = |n: usize| {
        let mut s = String::from("function f0(a int) returns int as a + a;");
        for i in 1..n {
            s += &format!(" function f{i}(a int) returns int as f{}(a) + f{}(a);", i - 1, i - 1);
        }
        s
    };
    let deep = |n: usize| {
        let mut s = String::from("function f0(a int) returns int as a;");
        for i in 1..n {
            s += &format!(" function f{i}(a int) returns int as f{}(a) + 1;", i - 1);
        }
        s
    };
    for (src, want) in [
        (
            "function f(a int) returns int as f(a);".to_string(),
            "recursive functions are not supported: f → f",
        ),
        (
            "function f(a int) returns int as g(a); function g(a int) returns int as f(a);".into(),
            "f → g → f",
        ),
        ("function f(a int) returns text as a;".into(), "the result type is declared as text"),
        (
            "function f(a decimal) returns int as a;".into(),
            "the result type is declared as int",
        ),
        ("function f(a int, a int) returns int as a;".into(), "declared twice"),
        ("function f(result int) returns int as 1;".into(), "`result`"),
        ("function f(a int) returns int as b;".into(), "column `b`"),
        ("function f(a int) returns int as sum(a);".into(), "aggregate functions"),
        ("function f(a int) returns int as select a;".into(), "not a `select`"),
        ("function f(a int not null) returns int as a;".into(), "`not null`"),
        ("function f(a int) returns int grain a as a;".into(), "cannot have a grain"),
        (
            "function f(a int) returns int tested result > 0 because 'x' as a;".into(),
            "`tested`",
        ),
        (
            "function f(a int) returns int ensures sum(result) = sum(o.a) as a;".into(),
            "aggregate functions",
        ),
        ("function sum(a int) returns int as a;".into(), "built-in function"),
        (
            format!("{F} model m grain id as select id, net(id) as x from o;"),
            "takes 2 arguments, but 1",
        ),
        (
            format!("{F} model m grain id as select id, net(price, cancelled_at) as x from o;"),
            "`amount` needs int, but this is decimal",
        ),
        (
            format!("{F} model m grain id as select id, net(null, cancelled_at) as x from o;"),
            "only NULL",
        ),
        (
            format!("{F} model m grain id as select id, nope(id) as x from o;"),
            "there is no function `nope`",
        ),
        (
            format!("{F} model m grain id as select id from net;"),
            "is a function, so it cannot be used as a table",
        ),
        (format!("{F} model net grain id as select id from o;"), "declared twice"),
        // Deeply nested function calls do not use up time or memory
        (nested(60), "too large"),
        (deep(5000), "too large"),
        (deep(5000).split_inclusive(';').rev().collect(), "too deeply"),
    ] {
        let e = resolve(&src).err().unwrap_or_else(|| panic!("no error: {src}"));
        assert!(e.contains(want), "{want}: {}", &e[..e.len().min(400)]);
    }
}

const EVENTS: &str = "source e from raw.e (id int not null, k int not null, at date, amount int not null) grain id;";

fn latest(over: &str, rest: &str) -> String {
    format!("{EVENTS} model m grain k as with r grain id as (select id, k, at, amount, row_number() over ({over}) as n from e) {rest};")
}

#[test]
fn row_number_keeps_one_row_per_group() {
    let by_k = "partition by k order by at desc, id";
    for (src, want) in [
        (latest(by_k, "select k, amount from r where n = 1"), true),
        // Even with possible ties, exactly one row remains
        (latest("partition by k order by at", "select k, amount from r where n = 1"), true),
        (latest(by_k, "select k, amount from r"), false),
        (latest(by_k, "select k, amount from r where n <= 2"), false),
        (latest("partition by id order by at", "select k, amount from r where n = 1"), false),
        (latest("order by id", "select k, amount from r where n = 1"), true),
        // It can also be in the join condition
        (
            latest(by_k, "select a.id as k, r.amount from e a left join r on a.k = r.k and r.n = 1"),
            true,
        ),
        (latest(by_k, "select a.id as k, r.amount from e a left join r on a.k = r.k"), false),
    ] {
        let p = resolve(&src).unwrap_or_else(|e| panic!("{src}: {e}"));
        let r = p.rels.iter().position(|r| r.name == "m").unwrap();
        let o = &prove(&p).outcomes[r][0];
        assert_eq!(matches!(o, Outcome::Proven(_)), want, "{src}: {o:?}");
    }
    // Numbers are at least 1 and never NULL
    let p = resolve(&format!(
        "{EVENTS} model m grain id ensures n >= 1 as select id, row_number() over (order by id) as n from e;"
    ))
    .unwrap();
    assert!(matches!(prove(&p).outcomes[1][1], Outcome::Proven(_)));
}

#[test]
fn row_number_ties() {
    for (over, add) in [
        ("partition by k order by at desc, id", None),
        ("order by id", None),
        ("partition by id order by at", None),
        ("partition by k order by at", Some(vec![(0, 0)])),
        // Calculated values can be the same in different rows
        ("partition by k order by id * id", Some(vec![(0, 0)])),
    ] {
        let p = resolve(&latest(over, "select k, amount from r where n = 1")).unwrap();
        let proof = prove(&p);
        assert_eq!(proof.ties.first().map(|t| t.add.clone()), add, "{over}");
        assert_eq!(proof.stable(2), add.is_none(), "{over}");
        // A total cannot be compared with a table whose result changes on each run
        let more = "model t grain k ensures sum(amount) = sum(m.amount) as select k, amount from m;";
        let p = resolve(&(latest(over, "select k, amount from r where n = 1") + more)).unwrap();
        let o = &prove(&p).outcomes[3][1];
        assert_eq!(matches!(o, Outcome::Proven(_)), add.is_none(), "{over}: {o:?}");
    }
}

#[test]
fn row_number_errors() {
    for (select, want) in [
        ("id, row_number() over (partition by k) as n from e", "needs `order by`"),
        ("id, row_number() over () as n from e", "needs `order by`"),
        ("id, row_number() over (order by 1) as n from e", "constant"),
        ("id, row_number() over (partition by 1 order by id) as n from e", "constant"),
        (
            "id, row_number() over (partition by amount / 2 order by id) as n from e",
            "floating-point",
        ),
        (
            "id, row_number() over (order by sum(id)) as n from e",
            "same SELECT as an aggregate",
        ),
        ("id from e where row_number() over (order by id) = 1", "columns of a SELECT"),
        ("id, row_number() over (order by id) as n from e group by id", "GROUP BY"),
        ("id, row_number() as n from e", "over"),
        ("id, row_number() over (order by id nulls) as n from e", "last"),
    ] {
        let e = resolve(&format!("{EVENTS} model m grain id as select {select};")).expect_err(select);
        assert!(e.contains(want), "{select}: {e}");
    }
    let e = resolve("function row_number(a int) returns int as a;").unwrap_err();
    assert!(e.contains("built-in function"), "{e}");
}

/// If the grain cannot be proven without an equation that moved to WHERE, it is not suggested as a fix
#[test]
fn fix_does_not_rely_on_moved_conditions() {
    let src = "source a from raw.a (id int not null) grain id;
        source b from raw.b (k int not null, v int not null, id int not null) grain id;
        model m grain v as select b.v from a join b on a.id = b.k and b.k = b.v;";
    let p = resolve(src).unwrap();
    let proof = prove(&p);
    let e = sqpt_core::prove::explain(&p, &proof, 2, &p.rels[2].claims[0].kind).unwrap();
    assert_eq!(e.fanouts.len(), 1);
    assert_eq!(e.fanouts[0].fix, None);
}

const SHOPS: &str = "source s from raw.s (id int not null, amount int not null check (amount >= 0), at date, kind text check (kind in ('a', 'b'))) grain id;
    source o from raw.o (id int not null, amount int not null check (amount >= 5), coupon text) grain id;";

#[test]
fn union_contracts() {
    for (model, want) in [
        // With a different constant in each SELECT, the rows do not overlap
        (
            "grain c, id as select 'x' as c, id from s union all select 'y' as c, id from o",
            true,
        ),
        ("grain id as select 'x' as c, id from s union all select 'y' as c, id from o", false),
        (
            "grain c, id as select 'x' as c, id from s union all select 'x' as c, id from o",
            false,
        ),
        // Two of the three overlap
        (
            "grain c, id as select 'x' as c, id from s union all select 'y' as c, id from o union all select 'x' as c, id from s",
            false,
        ),
        // The rows must be determined within each SELECT too
        (
            "grain c, amount as select 'x' as c, amount from s union all select 'y' as c, amount from o",
            false,
        ),
        // Split by a condition. Neither condition is true for rows where kind is NULL
        (
            "grain id, kind as select id, kind from s where kind = 'a' union all select id, kind from s where kind <> 'a'",
            true,
        ),
        (
            "grain id, kind as select id, kind from s where kind = 'a' union all select id, kind from s where kind is null",
            true,
        ),
        (
            "grain id, kind as select id, kind from s where kind = 'a' or kind is null union all select id, kind from s where kind = 'b' or kind is null",
            false,
        ),
        // The ranges do not overlap
        (
            "grain id, amount as select id, amount from s where amount < 5 union all select id, amount from o",
            true,
        ),
        (
            "grain id, amount as select id, amount from s where amount <= 5 union all select id, amount from o",
            false,
        ),
        // A union that removes duplicates
        ("grain id as select id from s union select id from o", true),
        ("grain id as select id from s union all select id from o", false),
        ("grain id as select id, amount from s union select id, amount from o", false),
        // A contract on single rows only has to hold in every SELECT
        (
            "grain c, id ensures amount >= 0 as select 'x' as c, id, amount from s union all select 'y' as c, id, amount from o",
            true,
        ),
        (
            "grain c, id ensures amount >= 5 as select 'x' as c, id, amount from s union all select 'y' as c, id, amount from o",
            false,
        ),
        (
            "grain c, id ensures c = 'y' implies amount >= 5 as select 'x' as c, id, amount from s union all select 'y' as c, id, amount from o",
            true,
        ),
        (
            "grain c, id ensures c in ('x', 'y') as select 'x' as c, id from s union all select 'y' as c, id from o",
            true,
        ),
        // A column that is only null
        (
            "grain c, id ensures c = 'x' implies p is null or p = 'z' as select 'x' as c, id, null as p from s union all select 'y' as c, id, coupon as p from o",
            true,
        ),
        (
            "grain c, id ensures p is not null as select 'x' as c, id, null as p from s union all select 'y' as c, id, 'q' as p from o",
            false,
        ),
    ] {
        let p = resolve(&format!("{SHOPS} model m {model};")).unwrap_or_else(|e| panic!("{model}: {e}"));
        let r = p.rels.iter().position(|r| r.name == "m").unwrap();
        let o = prove(&p).outcomes[r].last().unwrap().clone();
        assert_eq!(matches!(o, Outcome::Proven(_)), want, "{model}: {o:?}");
        if !want {
            assert!(counterexample(&p, r, &p.rels[r].claims.last().unwrap().kind).is_some(), "{model}");
        }
    }
    // Later models can use the facts about the combined result
    let p = resolve(&format!(
        "{SHOPS} model m grain c, id as select 'x' as c, id, amount from s union all select 'y' as c, id, amount from o;
         model t grain c ensures total >= 0 ensures c in ('x', 'y') as select c, sum(amount) as total from m group by c;"
    ))
    .unwrap();
    assert!(prove(&p).outcomes.last().unwrap().iter().all(|o| matches!(o, Outcome::Proven(_))));
    // Suggestions for a forgotten grain
    let p = resolve(&format!(
        "{SHOPS} model m as select 'x' as c, id from s union all select 'y' as c, id from o;"
    ))
    .unwrap();
    assert_eq!(prove(&p).missing_grain, [(4, vec![vec![0, 1]])]);
    // Gaps in case are checked in each SELECT
    let p = resolve(&format!(
        "{SHOPS} model m grain id as select id, case when amount > 9 then 1 end as x from s union select id, 1 as x from o;"
    ))
    .unwrap();
    assert_eq!(prove(&p).gaps.len(), 1);
}

#[test]
fn union_errors() {
    for (model, want) in [
        (
            "select id, amount from s union all select id from o",
            "different numbers of columns",
        ),
        (
            "select id, amount from s union all select amount, id from o",
            "where SELECT 1 has `id`, SELECT 2 has `amount`",
        ),
        (
            "select id, amount as x from s union all select id, coupon as x from o",
            "int and text",
        ),
        ("select id, null as x from s union all select id, null as x from o", "only NULL"),
        ("select id, null as x from s", "only NULL"),
        (
            "select id from s union select id from o union all select id from o",
            "cannot be mixed",
        ),
        (
            "select id from s except select id from o intersect select id from o",
            "cannot be mixed",
        ),
        ("select id from s except select id, amount from o", "different numbers"),
        (
            "select id from s intersect select amount from o",
            "this intersect have different column names",
        ),
        (
            "select id, amount / 2 as h from s except select id, amount / 2 as h from o",
            "floating-point",
        ),
        (
            "select id from s union select s.id from s full join o on s.id = o.id",
            "cannot be used directly in `union`",
        ),
        ("select id from s union all", "select"),
    ] {
        let e = resolve(&format!("{SHOPS} model m grain id as {model};")).expect_err(model);
        assert!(e.contains(want), "{model}: {e}");
    }
}

const STAR: &str = "
source customers from raw.c (id int not null, region text not null, boss int references customers) grain id;
source orders from raw.o (id int not null, cust int not null references customers, other int references customers, amount int not null) grain id;
";

/// Whether the last contract of the last model is proven. If it is not, there must be a counterexample
fn star(models: &str) -> bool {
    let p = resolve(&format!("{STAR}{models}")).unwrap_or_else(|e| panic!("{models}: {e}"));
    let o = prove(&p).outcomes.last().unwrap().last().unwrap().clone();
    let r = p.rels.len() - 1;
    let found = counterexample(&p, r, &p.rels[r].claims.last().unwrap().kind).is_some();
    let proven = matches!(o, Outcome::Proven(_));
    assert_ne!(proven, found, "{models}: {o:?}");
    proven
}

#[test]
fn joins_with_references_keep_rows() {
    let total = |from: &str| {
        star(&format!(
            "model m grain region ensures sum(total) = sum(orders.amount) as select c.region, sum(o.amount) as total from orders o {from} group by c.region;"
        ))
    };
    assert!(total("join customers c on c.id = o.cust"));
    assert!(total("join customers c on o.cust = c.id"));
    // A NULL has no match
    assert!(!total("join customers c on c.id = o.other"));
    // Other conditions can remove the match
    assert!(!total("join customers c on c.id = o.cust and c.region = 'a'"));
    assert!(!total("join customers c on c.id = o.cust where c.region = 'a'"));
    // Not the referenced column, or not a reference
    assert!(!total("join customers c on c.boss = o.cust"));
    assert!(!total("join customers c on c.id = o.amount"));
    // Each join needs its own match
    assert!(total("join customers c on c.id = o.cust join customers d on d.id = c.id"));
    assert!(!total("join customers c on c.id = o.cust join customers d on d.id = c.boss"));

    let region = |rest: &str| {
        star(&format!(
            "model m grain id ensures region is not null as select o.id, c.region from orders o {rest};"
        ))
    };
    assert!(region("left join customers c on c.id = o.cust"));
    assert!(!region("left join customers c on c.id = o.other"));
    assert!(region("left join customers c on c.id = o.other where o.other is not null"));
    assert!(!region("left join customers c on c.id = o.cust and c.region = 'a'"));
    // A match in one table leads to a match in the next
    assert!(region(
        "left join customers d on d.id = o.cust left join customers c on c.id = d.id"
    ));
    assert!(!region(
        "left join customers d on d.id = o.other left join customers c on c.id = d.id"
    ));
}

#[test]
fn references_pass_through_models() {
    let fact = |dim: &str, column: &str| {
        star(&format!(
            "model dim grain id as {dim}; model fact grain id ensures cust references dim as select id, {column} as cust from orders;"
        ))
    };
    let all = "select id, region from customers";
    assert!(fact(all, "cust"));
    // NULL is allowed
    assert!(fact(all, "other"));
    assert!(fact(all, "coalesce(other, cust)"));
    assert!(fact(all, "case when amount > 1 then cust end"));
    assert!(!fact(all, "amount"));
    assert!(!fact(all, "cust + 1"));
    assert!(!fact("select id, region from customers where region <> 'a'", "cust"));
    assert!(fact("select distinct id, region from customers", "cust"));
    assert!(!fact(
        "select c.id, c.region from customers c join customers b on b.id = c.boss",
        "cust"
    ));
    assert!(fact(
        "select c.id, max(b.region) as r from customers c left join customers b on b.id = c.boss group by c.id",
        "cust"
    ));
    let joined = "model dim grain id as select id, region from customers;
        model fact grain id {} as select id, cust, amount from orders;
        model m grain region ensures sum(total) = sum(orders.amount)
        as select d.region, sum(f.amount) as total from fact f join dim d on d.id = f.cust group by d.region;";
    // Known from the sources even if the contract is not written
    assert!(star(&joined.replace("{}", "")));
    let p = resolve(&format!(
        "{STAR}{}",
        joined
            .replace("{}", "tested cust references dim because 'x'")
            .replace("from customers;", "from customers where region <> 'a';")
            .replace("sum(orders.amount)", "sum(fact.amount)")
    ))
    .unwrap();
    let o = prove(&p).outcomes.last().unwrap().last().unwrap().clone();
    assert!(matches!(&o, Outcome::Proven(d) if d.len() == 1), "{o:?}");
}

#[test]
fn references_in_a_union() {
    let union = |a: &str, b: &str| {
        star(&format!(
            "model m grain k tested because 'x' ensures k references customers as select {a} as k from orders union all select {b} as k from orders;"
        ))
    };
    assert!(union("cust", "other"));
    assert!(union("cust", "null"));
    assert!(!union("cust", "amount"));
    // One SELECT with all customers is enough
    assert!(star(
        "model dim grain id tested because 'x' as select id from customers where id > 1 union all select id from customers;
         model fact grain id ensures cust references dim as select id, cust from orders;"
    ));
}

#[test]
fn reference_errors() {
    for (src, want) in [
        (
            "source a from a (id int not null references b) grain id;",
            "there is no source named `b`",
        ),
        (
            "source a from a (id int not null references m) grain id; model m grain id as select id from a;",
            "a source can only reference another source",
        ),
        (
            "source a from a (id int not null, k int references a, l int) grain id, l;",
            "the grain of `a` is not a single column",
        ),
        (
            "source a from a (id int not null, k text references a) grain id;",
            "columns of the same type",
        ),
        (
            "source a from a (id int not null, k int references a (z)) grain id;",
            "there is no column `z`",
        ),
        (
            "source a from a (id int not null, k int references a (id, k)) grain id;",
            "several columns",
        ),
        (
            "source a from a (id int not null) grain id; model m grain id ensures id + 1 references a as select id from a;",
            "write a column of the result",
        ),
        (
            "source a from a (id int not null) grain id; model m grain id ensures id = 1 implies id references a as select id from a;",
            "cannot be used with `implies`",
        ),
        (
            "source a from a (id int not null) grain id; function f(x int) returns int ensures result references a as x; model m grain id as select id from a;",
            "a function contract cannot use `references`",
        ),
    ] {
        let e = resolve(src).unwrap_err();
        assert!(e.contains(want), "{src}: {e}");
    }
    // Sources can refer to each other
    resolve("source a from a (id int not null references b) grain id; source b from b (id int not null references a) grain id;").unwrap();
}

#[test]
fn covers() {
    let ids = |contract: &str, rest: &str| {
        star(&format!(
            "model m grain id ensures id covers {contract} as select c.id from customers c {rest};"
        ))
    };
    let keys = "left join orders o on o.cust = c.id group by c.id";
    assert!(ids("customers", ""));
    assert!(ids("customers (id)", keys));
    assert!(ids("orders (cust)", keys));
    assert!(!ids("orders (amount)", ""));
    assert!(!ids("customers", "where c.region = 'a'"));
    assert!(!ids("customers", "join orders o on o.cust = c.id group by c.id"));
    // One of the SELECTs in a union is enough
    let union = |filter: &str| {
        star(&format!(
            "model m grain id tested because 'x' ensures id covers customers as select id from customers where id > 1 union all select id from customers {filter};"
        ))
    };
    assert!(union(""));
    assert!(!union("where id > 2"));
    // A later join relies on it
    assert!(star(
        "model dim grain id tested id covers customers because 'x' as select id from customers where id > 1;
         model fact grain id ensures cust references dim as select id, cust from orders;"
    ));
}

const AMOUNTS: &str = "
source s (id int not null, g int not null, x decimal not null check (x >= 0), y decimal check (y >= 0), n int not null, f text not null,
  low decimal not null, high decimal not null, d date not null, check (low <= high)) grain id;
";

/// Each unproven contract must have a counterexample
fn amounts(contract: &str, query: &str) -> bool {
    let sources = AMOUNTS.replace(", check (low <= high))", ")").replace("s (id", "s from raw.s (id");
    let sources = sources.replace("high decimal not null", "high decimal not null check (low <= high)");
    let src = format!("{sources} model m grain k tested because 'x' ensures {contract} as {query};");
    let p = resolve(&src).unwrap_or_else(|e| panic!("{src}: {e}"));
    let proven = matches!(prove(&p).outcomes.last().unwrap().last().unwrap(), Outcome::Proven(_));
    let found = counterexample(&p, 1, &p.rels[1].claims.last().unwrap().kind).is_some();
    assert_ne!(proven, found, "{contract} / {query}");
    proven
}

#[test]
fn comparisons_between_columns_of_a_row() {
    let row = |contract: &str, items: &str, rest: &str| amounts(contract, &format!("select id as k, {items} from s {rest}"));
    assert!(row("net <= x", "x, x - coalesce(y, 0) as net", ""));
    assert!(!row("net < x", "x, x - coalesce(y, 0) as net", ""));
    assert!(!row("net <= x", "x, x - y as net", "")); // NULL
    assert!(row("net <= x", "x, x - y as net", "where y is not null"));
    assert!(!row("net <= x", "x, x - n as net", ""));
    assert!(row("net < x", "x, x - n as net", "where n > 0"));
    // From a check, also through a sum
    assert!(row("low <= high", "low, high", ""));
    assert!(row("high >= low", "low, high", ""));
    assert!(!row("low < high", "low, high", ""));
    assert!(row("low <> high", "low, high", "where low < high"));
    assert!(row("gap >= 0", "high - low as gap", ""));
    assert!(row("low + gap = high", "low, high, high - low as gap", ""));
    assert!(row("a < c", "low - 1 as a, high + x as c", ""));
    assert!(row("a = c", "2 * (n + 1) as a, n + n + 2 as c", ""));
    // Whole numbers: more than n is at least n + 1
    assert!(row("n + 1 <= id", "id, n", "where n < id"));
    assert!(row("x between 1 and 10", "x", "where x >= 1 and x < 5"));
    assert!(!row("x between 1 and 10", "x", "where x >= 1"));
    assert!(row("f <> 'a'", "f", "where f <> 'a'"));
    assert!(row("f <> 'a'", "f", "where f in ('b', 'c')"));
    assert!(!row("f <> 'a'", "f", "where f <> 'b'"));
    assert!(row(
        "f = 'a' implies a <= x",
        "f, x, case when f = 'a' then 0 else x + 1 end as a",
        ""
    ));
}

#[test]
fn products() {
    let row = |contract: &str, items: &str, rest: &str| amounts(contract, &format!("select id as k, x, {items} from s {rest}"));
    let rate = "where y between 0 and 1";
    for net in ["x * (1 - y)", "(1 - y) * x", "x - x * y", "x - y * x"] {
        let net = format!("{net} as net");
        assert!(row("net <= x", &net, rate));
        assert!(row("net >= 0", &net, rate));
        assert!(!row("net < x", &net, rate));
        assert!(!row("net >= 0", &net, "where y >= 0"));
        assert!(row("net <= x", &net, "where y >= 0"));
    }
    assert!(row("a = b", "x * (1 - y) as a, x - y * x as b", rate));
    assert!(row(
        "a <= b",
        "x * (1 - y) as a, x * (1 - y) * (1 + high) as b",
        "where y <= 1 and high >= 0"
    ));
    // A negative number turns the comparison around
    assert!(!row("a <= n", "n, n * (1 - y) as a", rate));
    assert!(row("a >= n", "n, n * (1 - y) as a", "where y between 0 and 1 and n <= 0"));
    assert!(row("a >= x", "x * y as a", "where y >= 2"));
    assert!(row("2 * a <= x", "x * y as a", "where y <= 0.5"));
    let group = |contract: &str, items: &str| amounts(contract, &format!("select g as k, {items} from s {rate} group by g"));
    assert!(group("net <= total", "sum(x) as total, sum(x * (1 - y)) as net"));
    assert!(group("net >= 0", "sum(x - x * y) as net"));
    assert!(!group("net <= total", "sum(n) as total, sum(n * (1 - y)) as net"));
}

#[test]
fn comparisons_between_aggregates() {
    let group = |contract: &str, items: &str, rest: &str| amounts(contract, &format!("select g as k, {items} from s {rest} group by g"));
    let paid = "sum(x) as total, sum(case when f = 'a' then x else 0 end) as paid";
    let other = "sum(case when f = 'a' then 0 else x end) as other";
    assert!(group("paid <= total", paid, ""));
    assert!(!group("paid < total", paid, ""));
    assert!(!group("a <= b", "sum(n) as b, sum(case when f = 'a' then n else 0 end) as a", ""));
    assert!(group("paid + other = total", &format!("{paid}, {other}"), ""));
    let gap = "sum(case when f = 'b' then x else 0 end) as other";
    assert!(!group("paid + other = total", &format!("{paid}, {gap}"), ""));
    assert!(group("paid + other = total", &format!("{paid}, {gap}"), "where f in ('a', 'b')"));
    // `sum` leaves out NULL, so x is missing where y is NULL
    assert!(!group("a + b = c", "sum(x) as a, coalesce(sum(y), 0) as b, sum(x + y) as c", ""));
    assert!(!group("c = a + b", "sum(x) as a, sum(y) as b, sum(x + y) as c", ""));
    assert!(group(
        "c = a + b",
        "sum(x) as a, sum(y) as b, sum(x + y) as c",
        "where y is not null"
    ));

    let counts = "count(*) as n, count(y) as a, count(distinct y) as b";
    assert!(group("a <= n and b <= n", counts, ""));
    assert!(group("b <= a", counts, ""));
    assert!(!group("a <= b", counts, "where y is not null"));
    assert!(!group("n <= a", counts, ""));
    assert!(group(
        "a + b = n",
        "count(*) as n, count(case when y > 1 then 1 end) as a, count(case when y > 1 then null else 1 end) as b",
        ""
    ));

    let ends = "min(d) as first, max(d) as last, min(low) as l, max(low) as lm, min(high) as h, max(high) as hm";
    assert!(group("first <= last", ends, ""));
    assert!(!group("first < last", ends, ""));
    assert!(group("l <= h", ends, ""));
    assert!(group("lm <= hm", ends, ""));
    assert!(group("l <= hm", ends, ""));
    assert!(!group("lm <= h", ends, ""));
    // Without GROUP BY, there can be no row
    assert!(!amounts("n >= 1", "select count(*) as n, 1 as k from s"));
    assert!(amounts("n >= a", "select count(*) as n, count(y) as a, 1 as k from s"));
}

#[test]
fn ratios_and_averages() {
    let group = |contract: &str, items: &str, rest: &str| amounts(contract, &format!("select g as k, {items} from s group by g {rest}"));
    let row = |contract: &str, items: &str, rest: &str| amounts(contract, &format!("select id as k, {items} from s {rest}"));
    let rate = "count(y) / count(*) as r";
    assert!(group("r between 0 and 1", rate, ""));
    assert!(!group("r > 0", rate, ""));
    let share = "sum(case when f = 'a' then x else 0 end) / sum(x) as r";
    assert!(group("r >= 0 and r <= 1", share, "having sum(x) > 0"));
    assert!(group("a >= 0", "avg(x) as a", ""));
    assert!(!group("a > 0", "avg(x) as a", ""));
    assert!(!group("a >= 0", "avg(y) as a", "")); // NULL
    assert!(!group("a >= 0", "avg(n) as a", ""));
    assert!(row("r <= 1", "low / high as r", "where high > 0"));
    // Negative numbers turn the comparison around
    assert!(!row("r <= 1", "low / high as r", "where high < 0 and low > -3"));
    assert!(row("r >= 1", "low / high as r", "where high < 0"));
    assert!(row("r is not null", "x / n as r", "where n <> 0"));
}

/// The columns of `t` are texts: `n` and `m` are ints (`m` can be NULL), `d` is a date, `x` can be anything, and `y` is one of three values
const TEXTS: &str = "source t from raw.t (
    id int not null,
    n text not null check (try_cast(n as int) is not null),
    m text check ((m is null or try_cast(m as int) is not null) and try_cast(m as int) >= 0),
    o text check (o is null or try_cast(o as int) >= 0),
    d text not null check (try_cast(d as date) is not null),
    x text,
    y text not null check (y in ('1', '02', 'a')),
    kind text not null,
    v text check (kind <> 'number' or try_cast(v as int) is not null)
) grain id;
source u from raw.u (id int not null, n text not null check (try_cast(n as int) is not null), day date not null, name text not null) grain id;
source w from raw.w (day text not null check (try_cast(day as date) is not null)) grain day;
source z from raw.z (day text not null, n text not null check (try_cast(n as int) is not null)) grain day, n;
";

/// Whether `cast` is known to never fail
#[test]
fn casts_that_never_fail() {
    for (query, safe) in [
        ("select t.id, cast(n as int) as c from t", true),
        ("select t.id, cast(n as decimal) as c from t", false),
        ("select t.id, cast(m as int) as c from t", true),
        // If `o` cannot be converted, its check is NULL, which passes
        ("select t.id, cast(o as int) as c from t", false),
        ("select t.id, cast(d as date) as c from t", true),
        ("select t.id, cast(x as int) as c from t", false),
        ("select t.id, cast('12' as int) as c from t", true),
        ("select t.id, cast('x' as int) as c from t", false),
        // Possible values
        ("select t.id, cast(y as int) as c from t", false),
        ("select t.id, cast(y as int) as c from t where y <> 'a'", true),
        ("select t.id, cast(case when y = 'a' then null else y end as int) as c from t", true),
        (
            "select t.id, case when y in ('1', '02') then cast(y as int) else 0 end as c from t",
            true,
        ),
        // Conditions
        ("select t.id, cast(x as int) as c from t where try_cast(x as int) is not null", true),
        (
            "select t.id, cast(x as int) as c from t where x is null or try_cast(x as int) is not null",
            true,
        ),
        ("select t.id, cast(x as int) as c from t where try_cast(x as int) > 5", true),
        (
            "select t.id, case when try_cast(x as int) is null then 0 else cast(x as int) end as c from t",
            true,
        ),
        (
            "select t.id, case when id = 1 then cast(x as int) when try_cast(x as int) is not null then 1 else 0 end as c from t",
            false,
        ),
        (
            "select t.id, case when kind = 'number' then cast(v as int) else null end as c from t",
            true,
        ),
        (
            "select t.id, case when kind <> 'number' then cast(v as int) else null end as c from t",
            false,
        ),
        ("select t.id, coalesce(try_cast(x as int), cast(n as int)) as c from t", true),
        ("select t.id, cast(coalesce(m, n) as int) as c from t", true),
        ("select t.id, cast(coalesce(m, x) as int) as c from t", false),
        // In WHERE, only the conditions on the left hold already
        (
            "select t.id from t where try_cast(x as int) is not null and cast(x as int) > 5",
            true,
        ),
        ("select t.id from t where cast(x as int) > 5", false),
        (
            "select t.id from t where cast(x as int) > 5 and try_cast(x as int) is not null",
            false,
        ),
        ("select t.id from t where try_cast(x as int) is null or cast(x as int) > 5", true),
        // Joins. A row without a match is NULL, which is not a failure
        ("select t.id, cast(u.n as int) as c from t left join u on u.id = t.id", true),
        ("select t.id from t left join u on cast(u.n as int) = t.id", true),
        ("select t.id from t join u on cast(u.name as int) = t.id", false),
        // Aggregates
        ("select sum(cast(n as int)) as c from t", true),
        ("select sum(cast(x as int)) as c from t", false),
        ("select cast(max(n) as int) as c from t", true),
        ("select cast(max(x) as int) as c from t", false),
        ("select cast(n as int) as c, count(*) as k from t group by cast(n as int)", true),
        ("select cast(x as int) as c, count(*) as k from t group by cast(x as int)", false),
        // These conversions cannot fail
        ("select t.id, cast(id as text) as c, cast(id as decimal) as e from t", true),
    ] {
        let first = if query.contains("t.id") { "id" } else { "c" };
        let src = format!("{TEXTS}model o grain {first} tested because 'x' as {query};");
        let p = sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap_or_else(|e| panic!("{query}: {e:?}"));
        assert_eq!(prove(&p).casts.is_empty(), safe, "{query}");
    }
}

#[test]
fn contracts_on_casts() {
    for (query, contract, proven) in [
        ("select id, cast(n as int) as c from t", "ensures c is not null", true),
        ("select id, try_cast(n as int) as c from t", "ensures c is not null", true),
        ("select id, cast(m as int) as c from t", "ensures c is not null", false),
        ("select id, cast(m as int) as c from t", "ensures c is null or c >= 0", true),
        ("select id, cast(m as int) as c from t where m is not null", "ensures c >= 0", true),
        ("select id, try_cast(x as int) as c from t", "ensures c is not null", false),
        (
            "select id, try_cast(x as int) as c from t where x is not null",
            "ensures c is not null",
            false,
        ),
        (
            "select id, coalesce(try_cast(x as int), 0) as c from t",
            "ensures c is not null",
            true,
        ),
        (
            "select id, try_cast(y as int) as c from t",
            "ensures c is null or c in (1, 2)",
            true,
        ),
        ("select id, try_cast(y as int) as c from t", "ensures c is null or c in (1)", false),
        ("select id, cast(m as int) as c from t", "ensures c is null or c > 0", false),
        (
            "select id, x, try_cast(x as int) as c from t",
            "ensures x is null implies c is null",
            true,
        ),
        (
            "select id, x, try_cast(x as int) as c from t",
            "ensures c is not null implies x is not null",
            true,
        ),
        (
            "select id, u.id as k, try_cast(name as int) as c from u",
            "ensures k = 1 implies c is not null",
            false,
        ),
        ("select cast(id as decimal) as c from t where id > 5", "ensures c >= 6", true),
        // Different ids stay different, but '7' and '007' become the same number
        ("select cast(id as text) as c from t", "grain c", true),
        ("select cast(id as decimal) as c from t", "grain c", true),
        ("select cast(day as text) as c, count(*) as k from u group by day", "grain c", true),
        ("select cast(day as date) as c from w", "grain c", true),
        ("select try_cast(day as date) as c, n from z", "grain c, n", false),
        ("select cast(n as int) as c, day from z", "grain day, c", false),
        (
            "select cast(n as int) as c, count(*) as k from t group by cast(n as int)",
            "grain c",
            true,
        ),
        ("select cast(n as int) as c, count(*) as k from t group by n", "grain c", false),
    ] {
        let grain = if contract.starts_with("grain") {
            ""
        } else {
            "grain c tested because 'x' "
        };
        let query = query.replace("select id, u.id", "select u.id as i, u.id");
        // The grain does not matter here, so let it be a column that is always unique
        let grain = if query.starts_with("select id") {
            "grain id tested because 'x' "
        } else if query.starts_with("select u.id") {
            "grain i tested because 'x' "
        } else {
            grain
        };
        let src = format!("{TEXTS}model o {grain}{contract} as {query};");
        let p = sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap_or_else(|e| panic!("{query}: {e:?}"));
        let r = p.rels.len() - 1;
        let o = prove(&p).outcomes[r].last().unwrap().clone();
        assert_eq!(matches!(o, Outcome::Proven(_)), proven, "{query} / {contract}: {o:?}");
        if !proven {
            let kind = &p.rels[r].claims.last().unwrap().kind;
            assert!(counterexample(&p, r, kind).is_some(), "no counterexample: {query} / {contract}");
        }
    }
}

#[test]
fn casts_in_functions_are_checked_where_called() {
    let casts = |rest: &str| {
        let src = format!("{TEXTS}function number(s text) returns int as cast(s as int);{rest}");
        let p = sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap();
        assert!(prove(&p.functions[0].program).casts.is_empty());
        prove(&p).casts.len()
    };
    assert_eq!(casts(""), 0);
    assert_eq!(casts("model o grain id as select id, number(n) as c from t;"), 0);
    assert_eq!(casts("model o grain id as select id, number(x) as c from t;"), 1);
}

#[test]
fn cast_errors() {
    let query = |e: &str| format!("model o grain id as select id, {e} as c from t;");
    for (src, want) in [
        (query("cast(id / 2 as int)"), "converting float to int is not supported"),
        (query("cast(1.5 as text)"), "converting decimal to text is not supported"),
        (query("cast(id = 1 as int)"), "converting bool to int is not supported"),
        (query("cast(id as date)"), "converting int to date is not supported"),
        (query("cast(null as int)"), "only NULL"),
        (
            "source s from s (id int not null, a text check (cast(a as int) > 0)) grain id;".into(),
            "check cannot use `cast` to convert a text. Write `try_cast`",
        ),
        (
            "model o grain id tested cast(x as int) > 0 because 'x' as select id, x from t;".into(),
            "a contract cannot use `cast`",
        ),
        (
            "model o grain id ensures cast(x as int) > 0 implies id > 0 as select id, x from t;".into(),
            "a contract cannot use `cast`",
        ),
        (
            "function cast2(a text) returns int as cast(a as decimal);".into(),
            "declared as int",
        ),
    ] {
        let e = resolve(&format!("{TEXTS}{src}")).unwrap_err();
        assert!(e.contains(want), "{src}: {e}");
    }
    // Converting to the same type does nothing
    resolve(&format!("{TEXTS}{}", query("cast(id as int)"))).unwrap();
    for (e, want) in [
        ("cast(x int)", "`as`"),
        ("cast(x as varchar)", "`varchar` is not supported"),
        ("cast(x as decimal(9, 2))", "Write just `decimal`"),
    ] {
        let e = sqpt_syntax::parse(0, &query(e)).unwrap_err();
        assert!(format!("{e:?}").contains(want), "{e:?}");
    }
}

const SCALARS: &str = "
source f from raw.f (
  id int not null, k int, n int not null check (n >= 0), d decimal not null check (d > 0.5 and d < 2.4),
  t text not null check (t in ('a', 'b ')), o text, a date not null, e date check (e >= a),
  x int not null, y int, z int check (y >= z and z >= x)
) grain id;
";

fn check_scalar(e: &str, contract: &str, proven: bool) {
    let models = format!(
        "{}model m grain id {contract} as select id, k, n, d, t, o, a, e, x, y, z, {e} as r from f;",
        SCALARS
    );
    let (p, o) = last(&models);
    assert_eq!(matches!(o, Outcome::Proven(_)), proven, "{e} / {contract}: {o:?}");
    if !proven {
        let r = p.rels.len() - 1;
        let kind = &p.rels[r].claims.last().unwrap().kind;
        assert!(counterexample(&p, r, kind).is_some(), "no counterexample: {e} / {contract}");
    }
}

#[test]
fn results_of_functions() {
    for (e, contract, proven) in [
        ("t || '-' || lower(t)", "ensures r is not null", true),
        ("t || o", "ensures r is not null", false),
        ("upper(t)", "ensures r in ('A', 'B ')", true),
        ("upper(t)", "ensures r in ('a', 'b ')", false),
        ("trim(t)", "ensures r in ('a', 'b')", true),
        ("substring(t, 2)", "ensures r in ('', ' ')", true),
        ("substring(t, 1, 1)", "ensures r <> 'b '", true),
        ("nullif(n, 0)", "ensures r is null or r >= 1", true),
        ("nullif(n, 0)", "ensures r is not null", false),
        ("coalesce(1 / nullif(n, 0), 0)", "ensures r >= 0", true),
        ("1 / nullif(n, 0)", "ensures n > 0 implies r is not null", true),
        ("greatest(k, 1)", "ensures r >= 1", true),
        ("greatest(k, 1)", "ensures k is null or r >= k", true),
        ("greatest(n, k)", "ensures r >= n", true),
        ("greatest(k, y)", "ensures r is not null", false),
        ("greatest(k, y)", "ensures k is null and y is null or r >= 0", false),
        ("least(n, k)", "ensures r <= n", true),
        ("least(n, k)", "ensures r >= 0", false),
        ("least(n, k)", "ensures n < 5 implies r < 5", true),
        ("abs(k)", "ensures k is null or r >= 0", true),
        ("abs(k)", "ensures k is null or r = k", false),
        ("abs(-n - 1)", "ensures r >= 1", true),
        ("round(d)", "ensures r between 1 and 2", true),
        ("round(d)", "ensures r > 1", false),
        ("round(d, 1)", "ensures r <= 2.4", true),
        ("round(n, -1)", "ensures r >= 0", true),
        ("n % 10", "ensures r between 0 and 9", true),
        ("x % 10", "ensures r between -9 and 9", true),
        ("x % 10", "ensures r >= 0", false),
        ("extract(quarter from a)", "ensures r in (1, 2, 3, 4)", true),
        ("extract(isodow from a)", "ensures r between 1 and 7", true),
        ("extract(isodow from a)", "ensures r between 1 and 6", false),
        ("e - a", "ensures r is null or r >= 0", true),
        ("e - a", "ensures r >= 0", false),
        ("a - e", "ensures r is null or r >= 0", false),
        ("a + 3 - a", "ensures r = 3", true),
        // `y >= z` and `z >= x` say nothing where `z` is NULL
        ("y - z", "ensures r is null or r >= 0", true),
        ("y - x", "ensures r is null or r >= 0", false),
        ("y - x", "ensures z is not null implies r is null or r >= 0", true),
    ] {
        check_scalar(e, contract, proven);
    }
    // Different values can give the same result
    for (e, contract) in [
        ("lower(o)", "select distinct lower(o) as r, id from f"),
        ("round(d)", "select round(d) as r, id from f"),
    ] {
        let (_, o) = last(&format!("{SCALARS}model m grain r as {contract};"));
        assert!(matches!(o, Outcome::Unproven(_)), "{e}: {o:?}");
    }
}

/// Whether `k / y` is NULL depends on `y <> 0`, and this must not lead back to the condition that contains it
#[test]
fn division_inside_a_known_comparison() {
    let (_, o) = last(
        "model m grain x, y ensures n >= 1 as
         select x, y, count(z / y) as n from c group by x, y having count(z / y) >= y and y <> 0;",
    );
    assert!(matches!(o, Outcome::Unproven(_)), "{o:?}");
}

#[test]
fn errors_in_built_in_functions() {
    for (e, want) in [
        ("round(d / 2, 1)", "cannot be used for the result of a division"),
        ("round(d, k)", "written as a constant"),
        ("substring(t, 0)", "1 or more"),
        ("t || k", "cast(... as text)"),
        ("k % 0", "cannot divide by 0"),
        ("k % n", "written as a constant"),
        ("d % 2", "needs an int"),
        ("greatest(k)", "greatest(a, b)"),
        ("greatest(k, t)", "do not match"),
        ("nullif(k, t)", "cannot compare different types"),
        ("concat(t, o)", "a || b"),
        ("extract(year from t)", "needs a date or timestamp"),
        ("a - k", "only a whole number of days"),
        (&format!("{}k{}", "nullif(".repeat(15), ", 1)".repeat(15)), "too large"),
    ] {
        let src = format!("{SCALARS}model m grain id as select id, {e} as r from f;");
        let items = sqpt_syntax::parse(0, &src).unwrap_or_else(|d| panic!("{e}: {d:?}"));
        let found = format!("{:?}", sqpt_core::resolve(items).unwrap_err());
        assert!(found.contains(want), "{e}: {found}");
    }
    let e = sqpt_syntax::parse(0, "model m grain id as select extract(dow from a) as r from f;").unwrap_err();
    assert!(format!("{e:?}").contains("isodow"), "{e:?}");
}

#[test]
fn like_and_distinct_from() {
    for (e, contract, proven) in [
        (
            "case when o like 'a%' then o end",
            "ensures o like 'a%' implies r is not null",
            true,
        ),
        ("o like '%'", "ensures r", false),
        ("t like 'b%'", "ensures t = 'a' implies not r", true),
        ("t like 'b%'", "ensures t = 'b ' implies r", true),
        ("t ilike 'B_'", "ensures t = 'b ' implies r", true),
        // `_` is one character, and there is another one
        ("t like '_'", "ensures r", false),
        ("t like 'a' or t like 'b '", "ensures r", true),
        ("'100%' like '%!%' escape '!'", "ensures r", true),
        ("o is distinct from 'a'", "ensures r is not null", true),
        ("o is distinct from 'a'", "ensures o is null implies r", true),
        ("k is distinct from y", "ensures r is not null", true),
        ("k is not distinct from y", "ensures k is null and y is null implies r", true),
        ("k is not distinct from n", "ensures k is null implies not r", true),
        ("k is not distinct from y", "ensures r implies k is not null", false),
        ("k is distinct from null", "ensures r implies k is not null", true),
    ] {
        check_scalar(e, contract, proven);
    }
    for (query, contract, proven) in [
        (
            "select id, k from a where k is distinct from 0",
            "ensures k is null or k <> 0",
            true,
        ),
        ("select id, k from a where k is distinct from 0", "ensures k <> 0", false),
        // NULL counts as one value in a grain, so a row has at most one match
        ("select a.id from a left join b on a.k is not distinct from b.id", "grain id", true),
        ("select a.id from a join b on a.k is not distinct from b.id", "grain id", true),
        ("select a.id from a left join b on a.k is not distinct from b.k", "grain id", false),
        // The key is NULL for a row without a match, and for a match where it is NULL
        (
            "select distinct b.id, b.k from a left join b on a.k is not distinct from b.id",
            "grain id",
            false,
        ),
        ("select distinct b.id, b.k from a left join b on a.k = b.id", "grain id", true),
    ] {
        check(query, contract, proven);
    }
}

/// The time must not multiply with each level
#[test]
fn deeply_nested_conditions() {
    let mut e = "k > 0".to_string();
    for i in 1..14 {
        e = if i % 2 == 0 {
            format!("(k is null or k <> {i} and ({e}))")
        } else {
            format!("(y is not null and (y > {i} or {e}))")
        };
    }
    check_scalar(&e, "ensures k is not null implies r is not null", true);
    check_scalar(&format!("k is null or {e}"), "ensures r is not null", true);
}

/// Checking a side of the condition enters the branches of `filter`, which must not check the same condition again and again
#[test]
fn conditions_on_sums_with_filter() {
    let (_, o) = last(
        "source s from raw.s (a text, b text, c text, d int) grain unknown;
        model m grain r tested because 'x' ensures not (r is distinct from q) implies r > 2 as
        select sum(d) filter (where round(try_cast(a as decimal), 1) <= 0) as q, sum(d) filter (where try_cast(b as int) > d) as r
        from s where c like '%a%' group by c;",
    );
    assert!(!matches!(o, Outcome::Proven(_)), "{o:?}");
}

/// The same for the first part of an `implies` in an upstream contract
#[test]
fn upstream_conditions_with_casts() {
    let start = std::time::Instant::now();
    let (_, o) = last(
        "source s from raw.s (n int not null check (n in (1, 2)), a timestamptz not null, t text not null) grain n;
        model m grain r as
        with x grain p, q
          ensures not (nullif(try_cast(u as int), 3) in (2, 1)) implies p = 'a'
          ensures u in ('', 'a')
        as (
          select lower(t) as p, least(a, timestamptz '2024-01-01 09:00:00+09:00') as q,
            case when t <> 'b' then 'a' when n = 3 then 'b' else '' end as u
          from s
        )
        select case when try_cast(y.u as int) is not null then cast(y.p as date) else null end as c,
          cast(y.q at time zone 'Asia/Tokyo' as date) as r
        from x cross join x y
        where cast(x.q at time zone 'Asia/Tokyo' as date) = date_trunc('month', today('Asia/Tokyo')) - interval '1 month';",
    );
    assert!(!matches!(o, Outcome::Proven(_)), "{o:?}");
    // Far more than needed, but much less than without the limit
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn using_and_filter() {
    for (query, contract, proven) in [
        (
            "select id, a.k, w from a join b using (id)",
            "ensures k = 1 implies w is not null",
            true,
        ),
        ("select id, w from a join b using (id)", "grain id", true),
        ("select id, w from a left join b using (id)", "grain id", true),
        ("select id, w from a left join b using (id)", "ensures id is not null", true),
        ("select id, w from a left join b using (id, k)", "grain id", true),
        ("select a.id, w from a join b using (k)", "grain id", false),
        (
            "select k, sum(coalesce(v, 0)) as r, sum(coalesce(v, 0)) filter (where id > 1) as s from a group by k",
            "ensures s is null or s <= r",
            true,
        ),
        (
            "select k, sum(v) filter (where id > 1) as s from a group by k",
            "ensures s >= 0",
            false,
        ),
        (
            "select k, count(*) filter (where v > 1) as n from a group by k",
            "ensures n >= 0",
            true,
        ),
        (
            "select k, count(*) filter (where v > 1) as n from a group by k",
            "ensures n >= 1",
            false,
        ),
        (
            "select k, count(*) as c, count(*) filter (where v > 1) as n from a group by k",
            "ensures n <= c",
            true,
        ),
    ] {
        check(query, contract, proven);
    }
}

#[test]
fn errors_in_like_using_and_filter() {
    for (q, want) in [
        ("select id from a where k like 'x'", "needs a text"),
        ("select id from a where cast(k as text) like 'a\\%'", "without `escape`"),
        ("select id from a where cast(k as text) like 'a!' escape '!'", "must be followed by"),
        (
            "select id from a where cast(k as text) like 'a!b' escape '!'",
            "must be followed by",
        ),
        ("select id from a where cast(k as text) ilike 'É%'", "letters from a to z"),
        ("select id from a where k is distinct from 'x'", "cannot compare different types"),
        ("select id from a where null is distinct from null", "no type"),
        ("select id from a join b using (v)", "there is no column `v`"),
        ("select id from a join b using (w)", "there is no column `w`"),
        (
            "select id from a join b on a.id = b.id join u on u.x = a.id join b as z using (id)",
            "ambiguous",
        ),
        ("select k from a join b using (id)", "ambiguous"),
        ("select sum(v) filter (where sum(v) > 1) as s from a", "cannot be nested"),
        ("select sum(v) filter (where v) as s from a", "FILTER needs a bool"),
    ] {
        let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
        let items = sqpt_syntax::parse(0, &format!("{src}model m grain id as {q};")).unwrap_or_else(|d| panic!("{q}: {d:?}"));
        let found = format!("{:?}", sqpt_core::resolve(items).unwrap_err());
        assert!(found.contains(want), "{q}: {found}");
    }
}

#[test]
fn exists_and_in() {
    for (query, contract, proven) in [
        // Several matches do not repeat the row
        ("select id from a where exists (select 1 from c where x = a.id)", "grain id", true),
        ("select id from a where id in (select x from c)", "grain id", true),
        (
            "select id from a where not exists (select * from c where x = a.id)",
            "grain id",
            true,
        ),
        ("select k from a where k in (select id from b)", "grain k", false),
        // What holds for the match holds for the row
        ("select id, k from a where k in (select id from b)", "ensures k is not null", true),
        (
            "select id, k from a where k in (select id from b)",
            "ensures k references b (id)",
            true,
        ),
        (
            "select id, k from a where k in (select id from b where w > 1)",
            "ensures k references b (id)",
            true,
        ),
        (
            "select id, k from a where exists (select 1 from b where b.id = a.k)",
            "ensures k references b (id)",
            true,
        ),
        (
            "select id, k from a where exists (select 1 from b where b.id = a.k and a.k > 1)",
            "ensures k > 1",
            true,
        ),
        (
            "select id, k from a where exists (select 1 from b where b.id >= a.k)",
            "ensures k references b (id)",
            false,
        ),
        (
            "select id, v from a where v in (select w from b where w > 3)",
            "ensures v > 3",
            true,
        ),
        (
            "select id, v from a where v in (select w from b where w > 3)",
            "ensures v > 4",
            false,
        ),
        // Nothing is known about rows without a match
        (
            "select id, k from a where not exists (select 1 from b where b.id = a.k)",
            "ensures k is not null",
            false,
        ),
        (
            "select id, k from a where not exists (select 1 from b where b.id = a.k and a.k > 1)",
            "ensures k is null or k <= 1",
            false,
        ),
        // They remove rows
        (
            "select id, v from a where id in (select x from c)",
            "ensures sum(v) = sum(a.v)",
            false,
        ),
        (
            "select id, v from a where not exists (select 1 from c where x = a.id)",
            "ensures sum(v) = sum(a.v)",
            false,
        ),
        ("select id from a where id in (select x from c)", "ensures all a", false),
        ("select id from a where id in (select x from c)", "ensures id covers a (id)", false),
        (
            "select id from a where not exists (select 1 from c where x = a.id)",
            "ensures id covers a (id)",
            false,
        ),
        // The same is known from a join
        ("select a.id, a.k from a join b on a.k = b.id", "ensures k references b (id)", true),
        (
            "select a.id, a.k from a left join b on a.k = b.id",
            "ensures k references b (id)",
            false,
        ),
    ] {
        check(query, contract, proven);
    }
    // With a declared reference, every row has a match, so none is removed
    let sources = "source p from raw.p (id int not null) grain id;
        source q from raw.q (id int not null, p int not null references p, n int references p, v int) grain id;";
    for (column, proven) in [("p", true), ("n", false)] {
        let (_, o) = last(&format!(
            "{sources} model m grain id ensures sum(v) = sum(q.v) as select id, v from q where {column} in (select id from p);"
        ));
        assert_eq!(matches!(o, Outcome::Proven(_)), proven, "{column}: {o:?}");
    }
}

#[test]
fn not_in_needs_proof_that_there_is_no_null() {
    for (condition, value, of) in [
        ("id not in (select x from c)", false, false),
        ("not id in (select x from c)", false, false),
        ("k not in (select x from c)", true, false),
        ("id not in (select y from c)", false, true),
        ("k not in (select y from c)", true, true),
        ("k is not null and k not in (select y from c where y is not null)", false, false),
        ("k not in (select y from c where y > 1) and k > 0", false, false),
        // The comparison itself must not count as a condition
        ("id not in (select y from c where x = 1)", false, true),
        ("id not in (select coalesce(y, 0) from c)", false, false),
    ] {
        let p = compile(&format!("model m grain id as select id from a where {condition};"));
        let found = prove(&p).not_in.first().map_or((false, false), |n| (n.value, n.of));
        assert_eq!(found, (value, of), "{condition}");
    }
}

#[test]
fn qualify_keeps_some_rows() {
    let n = "row_number() over (partition by k order by v desc, id)";
    for (query, contract, proven) in [
        (format!("select k, v from a qualify {n} = 1"), "grain k", true),
        (format!("select k, v from a qualify {n} <= 1"), "grain k", true),
        (format!("select k, v from a qualify {n} < 2"), "grain k", true),
        (format!("select k, v from a qualify {n} = 2"), "grain k", true),
        (format!("select k, v from a qualify {n} <= 2"), "grain k", false),
        (format!("select id, k from a qualify {n} > 1"), "grain id", true),
        (format!("select k, {n} as n from a qualify n = 1"), "ensures n = 1", true),
        (
            format!("select k, {n} as n from a qualify n <= 3"),
            "ensures n between 1 and 3",
            true,
        ),
        (format!("select k, {n} as n from a qualify n <= 3"), "grain k, n", true),
        (format!("select id, v from a qualify {n} = 1"), "ensures sum(v) = sum(a.v)", false),
        (format!("select id, v from a qualify {n} = 1"), "ensures id covers a (id)", false),
    ] {
        check(&query, contract, proven);
    }
    // The keys alone are also known to be the grain in the next query, without a contract
    let (_, o) = last(&format!(
        "model r grain k as select k, v from a qualify {n} = 1;
        model m grain id as select a.id, r.v from a left join r on a.k = r.k;"
    ));
    assert!(matches!(o, Outcome::Proven(_)), "{o:?}");
    // The one row that is left says nothing about the order of those that were numbered
    let p = compile("model m grain k as select k, v from a qualify row_number() over (partition by k order by v) = 1;");
    let ties = prove(&p).ties;
    assert_eq!(
        ties.iter().map(|t| (t.column, t.add.clone())).collect::<Vec<_>>(),
        [(None, vec![(0, 0)])]
    );
}

#[test]
fn errors_in_exists_in_and_qualify() {
    for (q, want) in [
        (
            "select id from a where id = 1 or exists (select 1 from c where x = a.id)",
            "can only be used in WHERE",
        ),
        (
            "select exists (select 1 from c where x = a.id) as e from a",
            "can only be used in WHERE",
        ),
        (
            "select a.id from a join b on a.id in (select x from c)",
            "can only be used in WHERE",
        ),
        (
            "select id from a where exists (select 1 from c where x = 1)",
            "does not use a table of the outer SELECT",
        ),
        // A column of the outer query by mistake, which would keep all rows
        ("select id from a where id in (select id from c)", "`a.id`"),
        ("select id from a where id in (select a.id from c)", "does not use a column of `c`"),
        ("select id from a where id in (select id from a)", "used twice"),
        ("select id from a where id in (select * from c)", "Write the column name"),
        (
            "select id from a where cast(v as text) in (select x from c)",
            "cannot compare different types",
        ),
        ("select id from a where id in (select max(x) from c)", "aggregate functions"),
        ("select id from a where id in (select x from nowhere)", "nowhere"),
        ("select id from a qualify id = 1", "only compare a `row_number()`"),
        (
            "select id from a qualify row_number() over (order by id) = k",
            "only compare a `row_number()`",
        ),
        (
            "select id from a qualify row_number() over (order by id) = 1 and id > 1",
            "only compare a `row_number()`",
        ),
        (
            "select k, count(*) as n from a group by k qualify row_number() over (order by k) = 1",
            "aggregate",
        ),
    ] {
        let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
        let items = sqpt_syntax::parse(0, &format!("{src}model m grain id as {q};")).unwrap_or_else(|d| panic!("{q}: {d:?}"));
        let found = format!("{:?}", sqpt_core::resolve(items).unwrap_err());
        assert!(found.contains(want), "{q}: {found}");
    }
}

#[test]
fn values_from_other_rows() {
    for (query, contract, proven) in [
        // The number of rows stays the same
        ("select id, v, sum(v) over (partition by k) as t from a", "grain id", true),
        (
            "select id, v, sum(v) over (partition by k) as t from a",
            "ensures sum(v) = sum(a.v)",
            true,
        ),
        ("select k, sum(v) over (partition by k) as t from a", "grain k", false),
        // Totals
        ("select id, v, sum(v) over () as t from a", "ensures t is null or t >= 0", true),
        (
            "select id, v, sum(v) over () as t from a",
            "ensures v is not null implies t >= v",
            true,
        ),
        (
            "select id, v, sum(v) over (order by id) as t from a",
            "ensures v is not null implies t >= v",
            true,
        ),
        (
            "select id, k, sum(k) over () as t from a",
            "ensures k is not null implies t >= k",
            false,
        ),
        ("select id, w, sum(w) over () as t from b", "ensures t is not null", true),
        ("select id, v, sum(v) over () as t from a", "ensures t is not null", false),
        (
            "select id, k, max(k) over () as t from a",
            "ensures k is not null implies k <= t",
            true,
        ),
        (
            "select id, k, min(k) over () as t from a",
            "ensures k is not null implies k <= t",
            false,
        ),
        ("select id, count(*) over (partition by k) as n from a", "ensures n >= 1", true),
        ("select id, count(k) over () as n from a", "ensures n >= 1", false),
        // Shares
        (
            "select x, d / sum(d) over () as share from u",
            "ensures share is null or share <= 1",
            true,
        ),
        (
            "select x, d / sum(d) over () as share from u",
            "ensures share is null or share > 0",
            true,
        ),
        (
            "select id, v / nullif(sum(v) over (), 0) as share from a",
            "ensures share is null or share between 0 and 1",
            true,
        ),
        (
            "select id, k / sum(v) over () as share from a",
            "ensures share is null or share <= 1",
            false,
        ),
        // Some rows before or after the current one
        (
            "select id, sum(w) over (order by id rows between 1 preceding and current row) as t from b",
            "ensures t is not null",
            true,
        ),
        (
            "select id, sum(w) over (order by id rows between 2 preceding and 1 preceding) as t from b",
            "ensures t is not null",
            false,
        ),
        (
            "select id, count(*) over (order by id rows 2 preceding) as t from b",
            "ensures t >= 1",
            true,
        ),
        (
            "select id, count(*) over (order by id rows between 1 following and 2 following) as t from b",
            "ensures t >= 1",
            false,
        ),
        (
            "select id, w, max(w) over (order by id rows between 2 preceding and 1 preceding) as t from b",
            "ensures t is not null implies w <= t",
            false,
        ),
        // The previous or next row
        (
            "select id, lag(v) over (order by id) as p from a",
            "ensures p is null or p >= 0",
            true,
        ),
        ("select id, lag(id) over (order by id) as p from a", "ensures p is not null", false),
        (
            "select id, lag(id, 1, 0) over (order by id) as p from a",
            "ensures p is not null",
            true,
        ),
        (
            "select id, lead(v, 2, -1) over (order by id) as p from a",
            "ensures p is null or p >= 0",
            false,
        ),
        (
            "select id, lead(v, 2, -1) over (order by id) as p from a",
            "ensures p is null or p >= -1",
            true,
        ),
        (
            "select id, lag(id) over (order by id) as p from b",
            "ensures p references b (id)",
            true,
        ),
        (
            "select id, lag(id, 1, 0) over (order by id) as p from b",
            "ensures p references b (id)",
            false,
        ),
        // WHERE removes rows before, and the branches of a case do not
        (
            "select id, lag(k) over (order by id) as p from a where k > 3",
            "ensures p is null or p > 3",
            true,
        ),
        (
            "select id, case when k > 3 then lag(k) over (order by id) end as p from a",
            "ensures p is null or p > 3",
            false,
        ),
        (
            "select id, case when k > 0 then sum(k) over () else 0 end as t from a",
            "ensures t >= 0",
            false,
        ),
        (
            "select id, case when k is not null then lag(k, 1, 0) over (order by id) else 0 end as t from a",
            "ensures t is not null",
            false,
        ),
        (
            "select id, case when k is not null then sum(k) over () else 0 end as t from a",
            "ensures t is not null",
            true,
        ),
        // The same condition inside and outside
        (
            "select id, case when k > 0 then 1 else 0 end - lag(case when k > 0 then 1 else 0 end, 1, 0) over (order by id) as t from a",
            "ensures t >= 0",
            false,
        ),
        // Ranks can be the same
        ("select id, rank() over (order by v) as n from a", "ensures n >= 1", true),
        (
            "select k, dense_rank() over (partition by k order by v) as n from a",
            "grain k, n",
            false,
        ),
        (
            "select k, v from a qualify rank() over (partition by k order by v) = 1",
            "grain k",
            false,
        ),
        (
            "select k, v from a qualify row_number() over (partition by k order by v) = 1",
            "grain k",
            true,
        ),
        (
            "select id, rank() over (order by v) as n from a qualify n <= 3",
            "ensures n <= 3",
            true,
        ),
    ] {
        check(query, contract, proven);
    }
}

#[test]
fn ties_only_matter_for_some_functions() {
    for (function, ties) in [
        ("lag(v) over (order by v)", true),
        ("lag(v) over (order by v, id)", false),
        ("lead(v) over (partition by id order by v)", false),
        ("sum(v) over (order by v rows 1 preceding)", true),
        ("sum(v) over (order by id rows 1 preceding)", false),
        // Rows with the same order get the same result
        ("sum(v) over (order by v)", false),
        (
            "sum(v) over (order by v rows between unbounded preceding and unbounded following)",
            false,
        ),
        ("rank() over (order by v)", false),
        // Inside a calculation
        ("v - lag(v) over (order by v)", true),
        ("row_number() over (order by v) + 1", true),
    ] {
        let p = compile(&format!("model m grain id as select id, {function} as x from a;"));
        assert_eq!(!prove(&p).ties.is_empty(), ties, "{function}");
    }
}

#[test]
fn errors_in_over() {
    for (q, want) in [
        (
            "select id from a where sum(v) over () > 1",
            "only be used in the columns of a SELECT",
        ),
        (
            "select a.id from a join b on rank() over (order by a.id) = b.id",
            "only be used in the columns of a SELECT",
        ),
        (
            "select k, count(*) as n from a group by k having count(*) over () > 1",
            "only be used in the columns of a SELECT",
        ),
        (
            "select k, sum(v) as s, rank() over (order by k) as n from a group by k",
            "same SELECT as an aggregate",
        ),
        (
            "select k, rank() over (order by sum(v)) as n from a group by k",
            "same SELECT as an aggregate",
        ),
        (
            "select id, sum(lag(v) over (order by id)) over () as n from a",
            "cannot be inside another one",
        ),
        (
            "select id, sum(lag(v) over (order by id)) as n from a",
            "same SELECT as an aggregate",
        ),
        ("select id, lag(v, 1, 'x') over (order by id) as n from a", "must be int"),
        ("select id, lag(v, 1, 0.5) over (order by id) as n from a", "must be a whole number"),
        ("select id, sum(v) over (partition by v / 3) as n from a", "floating-point"),
        ("select id, sum(v) over (order by 1) as n from a", "constant"),
        ("select id from a qualify sum(v) over () = 1", "only compare"),
    ] {
        let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
        let items = sqpt_syntax::parse(0, &format!("{src}model m grain id as {q};")).unwrap_or_else(|d| panic!("{q}: {d:?}"));
        let found = format!("{:?}", sqpt_core::resolve(items).unwrap_err());
        assert!(found.contains(want), "{q}: {found}");
    }
}

/// Each branch of a `case` applies the upstream contracts again. If they were stored again too, this would take minutes
#[test]
fn many_contracts_and_branches() {
    let p = compile(
        "model x0 grain c0 tested because 'x' ensures c1 is null or c1 in (3, 2) ensures c2 is null or c2 <= 3 ensures c2 is null or c2 >= -2
            ensures c2 is null or c2 <> 1 ensures c1 is null or c2 is null or c1 <= c2 ensures c1 is null or c1 <> c2 as
        select id as c0, 3 as c1, null as c2, k as c3, v as c4 from a union all select id as c0, 2 as c1, 3 as c2, k as c3, v as c4 from a;
        model m grain k ensures p + q = r ensures p <= r ensures q is null or q >= p as
        select t0.c1 as k, sum(case when t0.c3 > t1.c3 then t1.c4 else 0 end) as p, sum(case when t0.c3 > t1.c3 then 0 else t1.c4 end) as q,
            sum(t1.c4) as r
        from x0 t0 join x0 t1 on t0.c0 = t1.c0 join x0 t2 on t0.c0 = t2.c0
        where not (t0.c3 = -1 or t1.c3 is distinct from t0.c2 or t0.c3 between 1 and 2) group by t0.c1;",
    );
    let start = std::time::Instant::now();
    prove(&p);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn full_joins() {
    let both = "from a full join b on a.id = b.id";
    for (select, contract, proven) in [
        ("coalesce(a.id, b.id) as id", "grain id", true),
        ("coalesce(b.id, a.id) as id", "grain id", true),
        // `b.id` can be NULL
        ("coalesce(a.id, b.id) as id", "ensures id is not null", false),
        ("coalesce(a.id, b.id) as id", "ensures id covers a", true),
        ("coalesce(a.id, b.id) as id", "ensures id covers b", true),
        ("coalesce(a.id, b.id) as id", "ensures id references a", false),
        ("a.id", "ensures id covers a", true),
        ("a.id", "ensures id covers b", false),
        ("a.id", "ensures id is null or id > 0", false),
        ("a.id", "ensures id is not null", false),
        ("b.id", "ensures id is not null", false),
        ("a.id, b.k", "grain id", false),
        // Totals of either table
        ("coalesce(a.id, b.id) as id, a.v, b.w", "ensures sum(v) = sum(a.v)", true),
        ("coalesce(a.id, b.id) as id, a.v, b.w", "ensures sum(w) = sum(b.w)", true),
        (
            "coalesce(a.id, b.id) as id, coalesce(a.k, b.k) as k",
            "ensures sum(k) = sum(a.k)",
            false,
        ),
        // Which table has a row
        ("coalesce(a.id, b.id) as id, a.v, b.w", "ensures v is null or v >= 0", true),
        (
            "coalesce(a.id, b.id) as id, a.v, b.w",
            "ensures v is not null or w is not null",
            false,
        ),
        (
            "coalesce(a.id, b.id) as id, a.id as x, b.id as y",
            "ensures x is not null or y is not null",
            false,
        ),
        (
            "coalesce(a.id, b.id) as id, b.w, case when a.id is null then 'b' when b.id is null then 'a' else 'both' end as t",
            "ensures t in ('b', 'both') implies w is not null",
            true,
        ),
        (
            "coalesce(a.id, b.id) as id, b.w, case when a.id is null then 'b' when b.id is null then 'a' else 'both' end as t",
            "ensures w is not null",
            false,
        ),
        (
            "coalesce(a.id, b.id) as id, coalesce(a.v, 0) + coalesce(abs(b.w), 0) as t",
            "ensures t >= 0",
            true,
        ),
    ] {
        check(&format!("select {select} {both}"), contract, proven);
    }
    for (query, contract, proven) in [
        ("select id, a.v from a full join b using (id)", "grain id", true),
        ("select id, a.v from a full join b using (id) where id > 3", "ensures id > 3", true),
        ("select id, a.v from a full join b using (id) where a.v > 3", "ensures v > 3", true),
        // `where` can remove rows
        (
            "select id, a.v from a full join b using (id) where id > 3",
            "ensures id covers a",
            false,
        ),
        (
            "select id, a.v from a full join b using (id) where id > 3",
            "ensures sum(v) = sum(a.v)",
            false,
        ),
        // The key is not the grain of one table
        (
            "select coalesce(a.id, b.k) as id from a full join b on a.id = b.k",
            "grain id",
            false,
        ),
        (
            "select coalesce(a.id, b.k) as id, b.id as other from a full join b on a.id = b.k",
            "grain id, other",
            true,
        ),
        (
            "select coalesce(a.id, b.k) as id, a.v from a full join b on a.id = b.k",
            "ensures sum(v) = sum(a.v)",
            false,
        ),
        (
            "select coalesce(a.id, b.k) as id, b.w from a full join b on a.id = b.k",
            "ensures sum(w) = sum(b.w)",
            true,
        ),
        // Two keys
        (
            "select coalesce(c.x, b.id) as x, coalesce(c.y, b.w) as y from c full join b on c.x = b.id and c.y = b.w",
            "grain x, y",
            true,
        ),
        (
            "select coalesce(c.x, b.id) as x, c.y from c full join b on c.x = b.id and c.y = b.w",
            "grain x, y",
            false,
        ),
        (
            "select coalesce(c.x, b.id) as x from c full join b on c.x = b.id and c.y = b.w",
            "grain x",
            false,
        ),
        // A table that is joined after it
        (
            "select id, a.v, u.d from a full join b using (id) left join u on u.x = a.k",
            "grain id",
            false,
        ),
        (
            "select id, c.z from a full join b using (id) left join c on c.x = b.k and c.y = b.w",
            "grain id",
            true,
        ),
        (
            "select id from a full join b using (id) where not exists (select 1 from c where c.x = a.id)",
            "grain id",
            true,
        ),
    ] {
        check(query, contract, proven);
    }
}

#[test]
fn full_join_errors() {
    for (q, want) in [
        ("select a.id from a full join b on a.id = b.id and a.k = 1", "can only have `=`"),
        ("select a.id from a full join b on a.id > b.id", "can only have `=`"),
        (
            "select a.id from a full join b on a.id is not distinct from b.id",
            "can only have `=`",
        ),
        ("select a.id from a full join b on true", "can only have `=`"),
        (
            "select a.id from a join c on a.id = c.x full join b on a.id = b.id",
            "must be the first join",
        ),
        (
            "select a.id from a full join b using (id) full join c on a.id = c.x",
            "must be the first join",
        ),
        ("select distinct a.id from a full join b using (id)", "cannot have GROUP BY"),
        ("select id from a full join b using (id) group by id", "cannot have GROUP BY"),
        ("select count(*) as id from a full join b using (id)", "cannot have GROUP BY"),
        (
            "select id, rank() over (order by a.v) as n from a full join b using (id)",
            "cannot have GROUP BY",
        ),
        (
            "select id from a full join b using (id) qualify row_number() over (order by a.v) = 1",
            "cannot have GROUP BY",
        ),
    ] {
        let e = error(&format!("model m grain id as {q};"));
        assert!(e.contains(want), "{q}: {e}");
    }
    let e = error("model m grain id ensures all a as select id from a full join b using (id);");
    assert!(e.contains("cannot be used with a FULL JOIN"), "{e}");
}

fn error(models: &str) -> String {
    let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
    let items = sqpt_syntax::parse(0, &format!("{src}{models}")).unwrap_or_else(|d| panic!("{models}: {d:?}"));
    format!("{:?}", sqpt_core::resolve(items).unwrap_err())
}

#[test]
fn except_and_intersect() {
    for (query, contract, proven) in [
        ("select id from a except select id from b", "grain id", true),
        ("select id, v from a except select id, w as v from b", "grain id", true),
        ("select k, v from a except select k, w as v from b", "grain k", false),
        ("select k, v from a except select k, w as v from b", "grain k, v", true),
        (
            "select id, v from a except select id, w as v from b",
            "ensures v is null or v >= 0",
            true,
        ),
        // The rows of the second SELECT do not matter
        ("select id, k from a except select id, k from b where k > 3", "ensures k > 3", false),
        ("select id from a except select id from b", "ensures id references a", true),
        ("select id from a except select id from b", "ensures id references b", false),
        ("select id from a except select id from b", "ensures id covers a", false),
        (
            "select id, v from a except select id, w as v from b",
            "ensures sum(v) = sum(a.v)",
            false,
        ),
        // For `intersect`, one SELECT is enough
        ("select id from a intersect select id from b", "ensures id references a", true),
        ("select id from a intersect select id from b", "ensures id references b", true),
        (
            "select id, k from a intersect select id, k from b where k > 3",
            "ensures k > 3",
            true,
        ),
        ("select k, v from a intersect select id as k, w as v from b", "grain k", true),
        ("select k, v from a intersect select k, w as v from b", "grain k", false),
        (
            "select id, k from a intersect select id, w as k from b",
            "ensures k is not null",
            true,
        ),
        ("select id from a intersect select id from b", "ensures id covers a", false),
    ] {
        check(query, contract, proven);
    }
    // What is known reaches the next query
    for (op, contract, proven) in [
        ("except", "ensures v is null or v >= 0", true),
        ("except", "ensures v is not null", false),
        ("intersect", "ensures v is null or v >= 0", true),
        ("intersect", "ensures v is not null", true),
    ] {
        let query = format!("select id, v from a {op} select id, w as v from b");
        let (_, o) = last(&format!(
            "model x grain id as {query}; model m grain id tested because 'x' {contract} as select id, v from x;"
        ));
        assert_eq!(matches!(o, Outcome::Proven(_)), proven, "{op}: {contract}");
    }
}

#[test]
fn string_agg() {
    let source = "source p from raw.p (id int not null, k int not null, name text not null, note text, n int) grain id;";
    for (agg, not_null, ties) in [
        ("string_agg(name, ', ' order by id)", true, false),
        ("string_agg(name, ', ' order by name)", true, false),
        ("string_agg(name, ', ' order by name desc nulls first)", true, false),
        ("string_agg(distinct name, ', ' order by name)", true, false),
        ("string_agg(note, ', ' order by id)", false, false),
        ("string_agg(name, ', ' order by id) filter (where n > 1)", false, false),
        ("string_agg(name, ', ' order by n)", true, true),
        ("string_agg(name, ', ' order by n, id)", true, false),
        ("string_agg(name, ', ' order by k)", true, true),
        ("string_agg(cast(n as text), ', ' order by n)", false, false),
        ("string_agg(name, ', ' order by n + id)", true, true),
        ("upper(string_agg(name, ', ' order by n))", true, true),
    ] {
        let p = resolve(&format!(
            "{source} model m grain k ensures names is not null as select k, {agg} as names from p group by k;"
        ));
        let proof = prove(&p.unwrap_or_else(|e| panic!("{agg}: {e}")));
        assert!(matches!(proof.outcomes[1][0], Outcome::Proven(_)), "{agg}");
        assert_eq!(matches!(proof.outcomes[1][1], Outcome::Proven(_)), not_null, "{agg}");
        assert_eq!(!proof.ties.is_empty(), ties, "{agg}");
    }
    for (select, want) in [
        ("string_agg(n, ',' order by id)", "needs a text"),
        ("string_agg(name, ',' order by 1)", "constant"),
        ("string_agg(distinct name, ',' order by id)", "the order of the text itself"),
        ("string_agg(max(name), ',' order by id)", "nested"),
    ] {
        let e = resolve(&format!("{source} model m grain x as select {select} as x from p;")).expect_err(select);
        assert!(e.contains(want), "{select}: {e}");
    }
}

/// Where a column of the other table is not NULL, a LEFT JOIN found a match, so its ON is true
#[test]
fn matches_of_left_joins() {
    let query = "select a.id as id, a.v, b.id as y, b.w from a left join b on a.id = b.id and a.v > 2";
    for (contract, proven) in [
        ("ensures y is not null implies y = id", true),
        ("ensures y is null or y = id", true),
        ("ensures y = id or y is null", true),
        ("ensures y is not null implies w is not null", true),
        ("ensures w is not null implies v > 2", true),
        ("ensures w is null or v > 2", true),
        ("ensures v is not null implies w is not null", false),
        ("ensures id > 3 implies y = id", false),
        ("ensures v is null or v > 2", false),
    ] {
        check(query, contract, proven);
    }
    let group = "select b.id, min(a.id) as first, max(a.v) as most from a left join b on a.id = b.id and a.v > 2 group by b.id";
    check(group, "ensures id is not null implies most > 2", true);
    check(group, "ensures most > 2", false);
}

/// The total contains what the `case` gives in the current row
#[test]
fn totals_of_a_case() {
    let paid = "case when k = 1 then v else 0 end";
    let query = format!("select id, v, k, {paid} as p, sum({paid}) over () as t from a where v is not null");
    check(&query, "ensures t >= p", true);
    check(&query, "ensures k = 1 implies t >= v", true);
    check(&query, "ensures t >= v", false);
}

#[test]
fn names_in_group_by_and_having() {
    check("select k + 1 as n, sum(v) as s from a group by n", "grain n", true);
    check(
        "select sum(v) as s, k + 1 as n from a group by n having s > 3",
        "ensures s > 3",
        true,
    );
    // The column of the table comes first
    check("select k % 2 as k, sum(v) as s from a group by k", "grain k", false);
    let source = "source a from raw.a (id int not null, k int, v int) grain id; ";
    for (query, want) in [
        (
            "select k, count(*) as n from a group by k, n",
            "GROUP BY cannot use the result of an aggregate",
        ),
        ("select id, v + 1 as n from a where n > 1", "`n` is a name given in this SELECT"),
        ("select id, v + 1 as n, n + 1 as m from a", "`n` is a name given in this SELECT"),
    ] {
        let e = resolve(&format!("{source}model m grain id as {query};")).expect_err(query);
        assert!(e.contains(want), "{query}: {e}");
    }
}

/// Errors say what to write instead
#[test]
fn hints() {
    let source = "source orders from raw.a (id int not null, status text not null, amount decimal not null, day date not null) grain id; ";
    let hints = |model: &str| {
        let src = format!("{source}{model}");
        let found = match sqpt_syntax::parse(0, &src) {
            Err(e) => vec![e],
            Ok(items) => sqpt_core::resolve(items).expect_err(model),
        };
        found
            .iter()
            .map(|d| format!("{} / {}", d.message, d.notes.join(" / ")))
            .collect::<String>()
    };
    for (x, want) in [
        ("countif(amount > 1)", "count(*) filter (where condition)"),
        ("bool_or(amount > 1)", "max(condition)"),
        ("to_char(day, 'YYYY')", "date_trunc('month', day)"),
        ("amont", "did you mean `amount`?"),
        ("roud(amount)", "did you mean `round`?"),
        ("o.amount", "the tables here are `orders`"),
        ("right(status, 1)", "there is no function `right`"),
        ("cast(amount as varchar)", "write `text`"),
        ("cast(status as integer)", "write `int`"),
        ("day::text", "write `cast(value as date)`"),
        ("status ~ 'a'", "write `like`"),
        ("amount == 1", "Write `=`"),
        ("\"status\"", "without quotes"),
        ("day + interval '1 hour'", "can only have months or years"),
        ("sum(amount)", "sum(amount) over ()"),
    ] {
        let found = hints(&format!("model m grain id as select id, {x} as x from orders;"));
        assert!(found.contains(want), "{x}: {found}");
    }
    for (query, want) in [
        ("select id from orders order by id limit 10", "qualify row_number()"),
        ("select id from orders limit 10", "qualify row_number()"),
        ("select id from ordres", "did you mean `orders`?"),
        ("select id, from orders", "comma after the last column"),
        ("select id as order from orders", "`order` is a reserved word"),
        ("select id, count(*) as n from orders group by 1", "column 1 is `id`"),
        ("select id from orders where sum(amount) > 1", "HAVING"),
        ("select id, amount from orders group by id", "add it to GROUP BY"),
        ("select id from (select id from orders) as x", "write `with totals"),
    ] {
        let found = hints(&format!("model m grain id as {query};"));
        assert!(found.contains(want), "{query}: {found}");
    }
    for (contract, want) in [
        ("unique", "write `grain order_id`"),
        ("not null", "write the column first"),
        ("id not null", "write `is not null`"),
        ("references orders", "write the column first"),
        ("id > 0, id < 9", "write `ensures` before each one"),
        ("orders.id > 0", "without a table name: `id`"),
        ("avg(id) > 0", "calculate them in a model"),
    ] {
        let found = hints(&format!("model m grain id ensures {contract} as select id from orders;"));
        assert!(found.contains(want), "{contract}: {found}");
    }
}

#[test]
fn counting_with_case_is_no_gap() {
    let gaps = |x: &str| {
        prove(&compile(&format!("model m grain k as select k, {x} as x from a group by k;")))
            .gaps
            .len()
    };
    assert_eq!(gaps("count(case when v > 1 then 1 end)"), 0);
    assert_eq!(gaps("sum(case when v > 1 then v end)"), 0);
    assert_eq!(gaps("sum(case when v > 1 then v when v < 0 then 0 end)"), 1);
    assert_eq!(gaps("sum(case when v > 1 then case when v > 2 then 1 end end)"), 1);
}
