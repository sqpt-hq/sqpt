//! 4章の規則ごとの単体テスト。

use ensuresql_core::ir::Program;
use ensuresql_core::prove::{Outcome, prove};
use ensuresql_core::search::counterexample;

const SOURCES: &str = "
source a (id int not null, k int, v int check (v >= 0)) grain id;
source b (id int, k int, w int not null) grain id;
source c (x int not null, y int, z int) grain x, y;
source u (x int not null, d decimal check (d > 0)) grain unknown;
";

fn compile(models: &str) -> Program {
    // source に実テーブルを補う
    let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
    let items = ensuresql_syntax::parse(0, &format!("{src}{models}")).unwrap_or_else(|e| panic!("{models}: {e:?}"));
    ensuresql_core::resolve(items).unwrap_or_else(|e| panic!("{models}: {e:?}"))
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
            "反例なし: {query} / {contract}"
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
        ("select k, sum(v) as s from a group by k", "ensures s >= 0", true),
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
        ("select id, v * v + 1 as s from a", "ensures s >= 1", true),
        ("select id, v - 1 as s from a", "ensures s >= 0", false),
        ("select id, -v as s from a", "ensures s <= 0", true),
        ("select k, sum(-v) as s from a group by k", "ensures s <= 0", true),
        (
            "select id, w * k as s from b where w between 0 and 2 and k in (1, 3)",
            "ensures s <= 6 and s >= 0",
            true,
        ),
        ("select x, d from u", "ensures d > 0", true),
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
        ("model m grain k as select k from a join b on a.id = b.id;", "複数の表"),
        ("model m grain id as select id from a where id = '1';", "型が違う"),
        ("model m grain id as select id from a where k = null;", "NULL"),
        ("model m grain x as select x from m;", "循環"),
        ("model m grain x as select x from n; model n grain x as select x from m;", "循環"),
        (
            "model m grain x as with a grain x as (select x from c) select x from a;",
            "同じ名前",
        ),
        ("model m grain id as select id, sum(v) as s from a group by k;", "GROUP BY"),
        ("model m grain id as select id from a where sum(v) > 1;", "集計関数"),
        ("model m grain id as select id, v + 1 from a;", "名前が必要"),
        ("model m grain q as select id from a;", "`q`"),
        ("model m grain id ensures id <> 3 as select id from a;", "対象外"),
        ("model m grain id as select id from zz;", "`zz`"),
        (
            "model t grain id as select id from raw; source raw from t (id int) grain id;",
            "実テーブル",
        ),
        (
            "model m2 grain id as select id from x; model m grain id as with x grain id as (select id from a) select id from x;",
            "`x`",
        ),
    ] {
        let src = SOURCES.replace(" (", " from raw.t (").replace("check from raw.t (", "check (");
        let e = ensuresql_core::resolve(ensuresql_syntax::parse(0, &format!("{src}{m}")).unwrap()).expect_err(m);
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
