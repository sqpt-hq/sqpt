//! 4章の規則ごとの単体テスト。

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
    // source に実テーブルを補う
    let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
    let items = sqpt_syntax::parse(0, &format!("{src}{models}")).unwrap_or_else(|e| panic!("{models}: {e:?}"));
    sqpt_core::resolve(items).unwrap_or_else(|e| panic!("{models}: {e:?}"))
}

/// 最後のモデルの、最後の契約の結果
fn last(models: &str) -> (Program, Outcome) {
    let p = compile(models);
    let o = prove(&p).outcomes.last().unwrap().last().unwrap().clone();
    (p, o)
}

fn check(query: &str, contract: &str, proven: bool) {
    // grain が主題でないときは tested で埋める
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
    // 未証明の例はどれも本当に誤りなので、反例が見つかるはず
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
        // NULL は「未設定」なので、比較の契約では違反（2026-12-31 に決定）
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
        // 右側同士の等式は、左側から相手の行を決めない
        ("select a.id from a left join b on b.id = b.k", "grain id", false),
        // ON の左側の列は、等式以外の条件も相手の有無を左右する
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
        (
            "model m grain id ensures id in (1, id) as select id from a;",
            "contracts of this form",
        ),
        ("model m grain id ensures id <> 3 as select id from a;", "contracts of this form"),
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
    // 浮動小数の列に小数の 1.0 が混ざる。別の値とみなすと、この反例を見逃す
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
        // ラベルから、元の条件をたどる
        (labeled, "ensures l = 'x' implies n = 0", true),
        (labeled, "ensures l = 'y' implies n is not null", false),
        (labeled, "ensures l = 'z' implies (n is null or n >= 0)", true),
        (labeled, "ensures l = 'w' implies n = 100", true),
        // 左が NULL の行は対象外
        ("select id, k, v from a", "ensures k is null implies v is not null", false),
        ("select id, k from a", "ensures k = 1 implies k is not null and k >= 1", true),
        // 右が NULL なら違反
        (
            "select id, case when k = 1 then v else 0 end as n, k from a",
            "ensures k = 1 implies n >= 0",
            false,
        ),
        ("select id, coalesce(v, 0) as n, k from a", "ensures k = 1 implies n >= 0", true),
        ("select id, v as n, v from a", "ensures v is not null implies n >= 0", true),
        // 前の条件は「偽」ではなく「真でない」。k が NULL でも else に来る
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
        // 集計: キーについての条件はグループ全体で共通
        (
            "select k, sum(case when k = 1 then 0 else 1 end) as s from a group by k",
            "ensures k = 1 implies s = 0",
            true,
        ),
        ("select k, count(*) as n from a group by k", "ensures n = 0 implies k = 5", true),
        // キーの式の中の分岐は、グループの中でも行ごとに違う
        (
            "select max(w) - min(w) as d, case when w > 5 then 1 when w < 0 then 1 else 0 end as f from b where w between -3 and 8 group by case when w > 5 then 1 when w < 0 then 1 else 0 end",
            "ensures f = 1 implies d <= 2",
            false,
        ),
        (
            "select a.id, b.w, b.id as b_id from a left join b on a.k = b.id",
            "ensures b_id = 1 implies w is not null",
            false,
        ),
    ] {
        // 最後の例は正しい（相手がある行では w は NULL でない）が、まだ証明できない
        if q.contains("b_id") {
            let (_, o) = last(&format!("model m grain id {c} as {q};"));
            assert!(matches!(o, Outcome::Unproven(_)));
        } else {
            check(q, c, want);
        }
    }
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
    // LEFT JOIN で相手がない行には当てはめない
    assert!(!proven(
        "model m2 grain id ensures s = 'c' implies n = 0 as select a.id, coalesce(x.s, 'c') as s, x.n from a left join m1 x on a.k = x.id;"
    ));
}

const STATUS: &str = "source o from raw.o (id int not null, s text not null check (s in ('new', 'paid', 'cancelled')),
    n text check (n in ('x', 'y')), f bool not null, r int not null check (r between 1 and 3)) grain id;";

#[test]
fn possible_values_and_gaps() {
    // (式, 契約, 証明できるか, 漏れの警告に含まれる文字。None なら警告なし)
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
        // 候補をすべて並べても、NULL が残る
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
    // WHERE で除いた値は漏れにならない
    assert_eq!(gaps(&format!("select {case} as c from o where s <> 'cancelled'")), 0);
    // WHERE の中の case は、行を除く前に計算される
    assert_eq!(gaps(&format!("select id as c from o where {case} = 1")), 1);
    // 集計の中の case と、GROUP BY と SELECT の同じ case（1回だけ警告）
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
    // LEFT JOIN で相手がない行は、どの条件にも当てはまらない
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

    // NULL の引数で破れる契約と、その反例
    let p = resolve("function f(a int) returns int ensures a >= 0 implies result > 0 ensures result is not null as a + 1;").unwrap();
    let f = &p.functions[0].program;
    let proof = prove(f);
    assert!(matches!(proof.outcomes[1][0], Outcome::Proven(_)));
    assert!(matches!(proof.outcomes[1][1], Outcome::Unproven(_)));
    assert!(counterexample(f, 1, &f.rels[1].claims[1].kind).is_some());
    // 漏れの警告は定義だけに出る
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
        // 計算式に書いてある性質は、関数の契約になくても使える
        (
            "model m grain id ensures x is null or x >= 0 as select id, net(amount, cancelled_at) as x from o;",
            true,
        ),
        (
            "model m grain id ensures c is not null implies x = 0 as select id, cancelled_at as c, net(amount, cancelled_at) as x from o;",
            true,
        ),
        // 引数の中と関数の中で同じ名前を使っても、混ざらない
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
        // 集計の中と外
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
        // 引数は decimal でも、int を渡せば int のまま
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

/// CLI とエディタ用のサーバーと同じ大きさのスタックで動かす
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
        // 何重にも呼び出す関数でも、時間や記憶域を使い切らない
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
        // 同点がありうるときも、1行だけ残ることは変わらない
        (latest("partition by k order by at", "select k, amount from r where n = 1"), true),
        (latest(by_k, "select k, amount from r"), false),
        (latest(by_k, "select k, amount from r where n <= 2"), false),
        (latest("partition by id order by at", "select k, amount from r where n = 1"), false),
        (latest("order by id", "select k, amount from r where n = 1"), true),
        // 結合の条件に書いてもよい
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
    // 番号は1以上で、NULL にならない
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
        // 計算した値は、違う行で同じになりうる
        ("partition by k order by id * id", Some(vec![(0, 0)])),
    ] {
        let p = resolve(&latest(over, "select k, amount from r where n = 1")).unwrap();
        let proof = prove(&p);
        assert_eq!(proof.ties.first().map(|t| t.add.clone()), add, "{over}");
        assert_eq!(proof.stable(2), add.is_none(), "{over}");
        // 計算し直すたびに結果が変わる表とは、合計を比べられない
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
        ("id, row_number() over (order by sum(id)) as n from e", "aggregate functions"),
        ("id, row_number() over (order by id) + 1 as n from e", "in the form"),
        ("id from e where row_number() over (order by id) = 1", "in the form"),
        ("id, row_number() over (order by id) as n from e group by id", "GROUP BY"),
        ("id, sum(amount) over (partition by k) as n from e", "`row_number()"),
        ("id, rank() over (order by k) as n from e", "`row_number()"),
        ("id, row_number() as n from e", "over"),
        ("id, row_number() over (order by id nulls) as n from e", "last"),
    ] {
        let e = resolve(&format!("{EVENTS} model m grain id as select {select};")).expect_err(select);
        assert!(e.contains(want), "{select}: {e}");
    }
    let e = resolve("function row_number(a int) returns int as a;").unwrap_err();
    assert!(e.contains("built-in function"), "{e}");
}

/// WHERE に移した等式がないと grain を証明できないなら、直し方として示さない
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
        // SELECT ごとに違う定数があれば、行が重ならない
        (
            "grain c, id as select 'x' as c, id from s union all select 'y' as c, id from o",
            true,
        ),
        ("grain id as select 'x' as c, id from s union all select 'y' as c, id from o", false),
        (
            "grain c, id as select 'x' as c, id from s union all select 'x' as c, id from o",
            false,
        ),
        // 3つのうち2つが重なる
        (
            "grain c, id as select 'x' as c, id from s union all select 'y' as c, id from o union all select 'x' as c, id from s",
            false,
        ),
        // それぞれの SELECT の中でも、行が決まらないといけない
        (
            "grain c, amount as select 'x' as c, amount from s union all select 'y' as c, amount from o",
            false,
        ),
        // 条件で分けた場合。kind が NULL の行は、どちらの条件も真にならない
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
        // 範囲が重ならない
        (
            "grain id, amount as select id, amount from s where amount < 5 union all select id, amount from o",
            true,
        ),
        (
            "grain id, amount as select id, amount from s where amount <= 5 union all select id, amount from o",
            false,
        ),
        // 重複を除く union
        ("grain id as select id from s union select id from o", true),
        ("grain id as select id from s union all select id from o", false),
        ("grain id as select id, amount from s union select id, amount from o", false),
        // 1行ごとの契約は、すべての SELECT で成り立てばよい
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
        // null だけの列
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
    // つないだ結果の事実は、後続のモデルでも使える
    let p = resolve(&format!(
        "{SHOPS} model m grain c, id as select 'x' as c, id, amount from s union all select 'y' as c, id, amount from o;
         model t grain c ensures total >= 0 ensures c in ('x', 'y') as select c, sum(amount) as total from m group by c;"
    ))
    .unwrap();
    assert!(prove(&p).outcomes.last().unwrap().iter().all(|o| matches!(o, Outcome::Proven(_))));
    // grain を書き忘れたときの候補
    let p = resolve(&format!(
        "{SHOPS} model m as select 'x' as c, id from s union all select 'y' as c, id from o;"
    ))
    .unwrap();
    assert_eq!(prove(&p).missing_grain, [(4, vec![vec![0, 1]])]);
    // case の漏れは、SELECT ごとに調べる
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
        ("select id from s intersect select id from o", "INTERSECT"),
        ("select id from s union all", "select"),
    ] {
        let e = resolve(&format!("{SHOPS} model m grain id as {model};")).expect_err(model);
        assert!(e.contains(want), "{model}: {e}");
    }
}
