//! Whether the SQL has the same meaning as the proofs in each dialect.

use sqpt_core::dialect::{self, Dialect};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::{Program, RelKind};
use sqpt_core::prove::{Outcome, prove_for};

fn compile(model: &str) -> Program {
    let src = format!("source a from Raw.T (id int not null, k int, d decimal not null, e decimal, b bool, \"\" text) grain id; {model}")
        .replace(", \"\" text", ", s text");
    sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap()
}

fn d(name: &str) -> &'static dyn Dialect {
    dialect::find(name).unwrap()
}

/// The view of the last model
fn view(dialect: &str, model: &str) -> String {
    let p = compile(model);
    let r = p.rels.iter().rposition(|r| matches!(r.kind, RelKind::Model { .. })).unwrap();
    Emitter {
        p: &p,
        d: d(dialect),
        schema: Some("marts"),
    }
    .create_sql(r)
}

#[test]
fn division_and_avg_are_floating_point() {
    let m = "model m grain k as select k, sum(id) / 2 as h, avg(d) as v from a group by k;";
    assert!(view("duckdb", m).contains("sum(a.id) / 2 as h"));
    for (n, t) in [("postgres", "double precision"), ("bigquery", "float64"), ("snowflake", "double")] {
        let sql = view(n, m);
        assert!(sql.contains(&format!("cast(sum(a.id) as {t}) / cast(2 as {t}) as h")), "{sql}");
        let d = if n == "bigquery" { "cast(a.d as bignumeric)" } else { "a.d" };
        assert!(sql.contains(&format!("cast(avg({d}) as {t}) as v")), "{sql}");
    }
}

#[test]
fn decimal_literals_are_exact() {
    let m = "model m grain id as select id, d + 1.0 as x from a where d > -1.5;";
    assert!(view("postgres", m).contains("a.d + 1.0"));
    let sql = view("bigquery", m);
    assert!(sql.contains("a.d + numeric '1'") && sql.contains("numeric '-1.5'"), "{sql}");
}

#[test]
fn strings_cannot_escape_their_quotes() {
    let m = r"model m grain id as select id from a where s = 'it''s \';";
    assert!(view("duckdb", m).contains(r"'it''s \'"));
    assert!(view("postgres", m).contains(r"'it''s \'"));
    assert!(view("bigquery", m).contains(r"'it\'s \\'"));
    assert!(view("snowflake", m).contains(r"'it''s \\'"));
}

#[test]
fn names_follow_each_dialect() {
    let m = "model m grain rows as select id as rows, k as 売上 from a;";
    for (n, want) in [
        ("duckdb", "\"rows\""),
        ("postgres", "\"rows\""),
        ("bigquery", "`rows`"),
        ("snowflake", "\"ROWS\""),
    ] {
        let sql = view(n, m);
        assert!(sql.contains(&format!("a.id as {want}")), "{sql}");
        // Names of tables in the database are passed on as written (BigQuery is case-sensitive)
        assert!(sql.contains("from Raw.T as a"), "{sql}");
        assert!(sql.contains("view marts.m as"), "{sql}");
    }
}

#[test]
fn bool_min_max() {
    let m = "model m grain k as select k, min(b) as x, max(b) as y, min(s) as z from a group by k;";
    assert!(view("duckdb", m).contains("min(a.b)"));
    assert!(view("bigquery", m).contains("max(a.b)"));
    let pg = view("postgres", m);
    assert!(
        pg.contains("bool_and(a.b)") && pg.contains("bool_or(a.b)") && pg.contains("min(a.s)"),
        "{pg}"
    );
    assert!(view("snowflake", m).contains("booland_agg(a.b)"));
}

#[test]
fn rejects_what_a_dialect_cannot_keep_exact() {
    let errors = |n: &str, m: &str, schema| dialect::check(&compile(m), d(n), schema).len();
    let product = "model m grain id as select id, d * e as x from a;";
    let by_int = "model m grain id as select id, d * k as x from a;";
    let small = "model m grain id as select id from a where d > 0.0000000001;";
    for (m, bad) in [(product, &[][..]), (small, &["bigquery"])] {
        for x in dialect::ALL {
            assert_eq!(
                errors(x.name(), m, Some("marts")),
                bad.contains(&x.name()) as usize,
                "{} {m}",
                x.name()
            );
        }
    }
    // Only dialects that round give a warning about the product of two decimals. Products with an int are not rounded
    for x in dialect::ALL {
        let rounds = ["bigquery", "snowflake"].contains(&x.name());
        assert_eq!(dialect::warnings(&compile(product), x).len(), rounds as usize);
        assert!(dialect::warnings(&compile(by_int), x).is_empty());
    }
    // The view would have the same schema and name as a table in the database
    let clash = "model t grain id as select id from a;";
    assert_eq!(errors("postgres", clash, Some("raw")), 1);
    assert_eq!(errors("postgres", clash, None), 0);
}

#[test]
fn rounding_only_affects_bounds_finer_than_the_scale() {
    let p = sqpt_core::resolve(
        sqpt_syntax::parse(
            0,
            "source a from raw.t (id int not null, x decimal not null check (x >= 0.0000001), y decimal not null check (y >= 0.0000001)) grain id;
             model m grain id
             ensures z is not null
             ensures z >= 0
             ensures z >= 0.00000000000001
             as select id, x * y as z from a;",
        )
        .unwrap(),
    )
    .unwrap();
    let proven = |scale| {
        prove_for(&p, scale).outcomes[1]
            .iter()
            .map(|o| matches!(o, Outcome::Proven(_)))
            .collect::<Vec<_>>()
    };
    assert_eq!(proven(None), [true; 4]);
    assert_eq!(proven(Some(12)), [true, true, true, false]);
    assert_eq!(proven(Some(14)), [true; 4]);
}

#[test]
fn materialized_models_are_tables() {
    let m = "model m materialization table grain id as select id from a;";
    for n in ["duckdb", "bigquery", "snowflake"] {
        assert!(view(n, m).contains("\ncreate or replace table marts.m as\nselect"), "{n}");
    }
    let sql = view("postgres", m);
    let at = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s}\n{sql}"));
    let order = [
        "\nbegin;",
        "\ndrop table if exists marts.m;",
        "\ncreate table marts.m as",
        "\ncommit;",
    ]
    .map(at);
    assert!(order.is_sorted(), "{sql}");
    assert!(view("duckdb", "model materialization grain id as select id from a;").contains("create or replace view marts.materialization"));
}

#[test]
fn postgres_model_names_are_not_cut() {
    let model = |n: usize| format!("model {} grain id as select id from a;", "m".repeat(n));
    let errors = |d: &dyn Dialect, n: usize| {
        let p =
            sqpt_core::resolve(sqpt_syntax::parse(0, &format!("source a from raw.a (id int) grain id; {}", model(n))).unwrap()).unwrap();
        dialect::check(&p, d, None).len()
    };
    assert_eq!(
        (errors(d("postgres"), 63), errors(d("postgres"), 64), errors(d("duckdb"), 64)),
        (0, 1, 0)
    );
}

/// DuckDB drops decimal places if the common type of two decimals has no room for them
#[test]
fn round_leaves_room_for_decimal_places() {
    let model = "model m grain id as select id, round(d, 1) as x, round(k, -2) as y from a;";
    let duck = view("duckdb", model);
    assert!(duck.contains("cast(round(a.d, 1) as decimal(21, 1))"), "{duck}");
    assert!(
        duck.contains("cast(round(cast(a.k as decimal(38, 9)), -2) as decimal(20, 0))"),
        "{duck}"
    );
    assert!(view("postgres", model).contains("round(a.d, 1) as x"));
}

#[test]
fn materialization_comes_right_after_the_name() {
    let once = "right after the model name";
    for (m, want) in [
        ("grain id materialization table", once),
        ("materialization view materialization table grain id", once),
        ("materialization tabel grain id", "expected `view` or `table`"),
    ] {
        let m = &format!("model m {m} as select id from a;");
        let e = sqpt_syntax::parse(0, m).unwrap_err();
        assert!(e.message.contains(want), "{}", e.message);
    }
}

#[test]
fn casts_check_the_form_of_the_text() {
    let m = "model m grain id as select id, cast(id as text) as i, try_cast(s as int) as n, try_cast(s as date) as a, try_cast('x' as int) as x from a;";
    for (name, want) in [
        (
            "duckdb",
            [
                "cast(a.id as varchar) as i",
                "case when regexp_full_match(a.s, '-?[0-9]{1,18}') then try_cast(a.s as bigint) end as n",
                "then try_cast(a.s as date) end as a",
                "cast(null as bigint) as x",
            ],
        ),
        (
            "postgres",
            [
                "cast(a.id as text) as i",
                "case when a.s ~ '^(-?[0-9]{1,18})$' then cast(a.s as bigint) end as n",
                "then case when pg_input_is_valid(a.s, 'date') then cast(a.s as date) end end as a",
                "cast(null as bigint) as x",
            ],
        ),
        (
            "bigquery",
            [
                "cast(a.id as string) as i",
                "case when regexp_contains(a.s, r'^(-?[0-9]{1,18})$') then safe_cast(a.s as int64) end as n",
                "then safe_cast(a.s as date) end as a",
                "cast(null as int64) as x",
            ],
        ),
        (
            "snowflake",
            [
                "cast(a.id as varchar) as i",
                "case when regexp_like(a.s, '-?[0-9]{1,18}') then try_cast(a.s as number(38, 0)) end as n",
                "then try_to_date(a.s, 'YYYY-MM-DD') end as a",
                "cast(null as number(38, 0)) as x",
            ],
        ),
    ] {
        let sql = view(name, m);
        for w in want {
            assert!(sql.contains(w), "{w}\n{sql}");
        }
    }
}

/// DuckDB drops decimal places without an error when it combines a sum with a number that has more of them
#[test]
fn combined_decimals_keep_their_decimal_places() {
    let sql = |dialect: &str, columns: &str, query: &str| {
        let src = format!("source a from raw.t (id int not null, {columns}) grain id; model m grain unproven as {query};")
            .replace("grain unproven", "grain x tested because 'not important here'");
        let p = sqpt_core::resolve(sqpt_syntax::parse(0, &src).unwrap()).unwrap();
        let errors = dialect::check(&p, d(dialect), None);
        let emitter = Emitter {
            p: &p,
            d: d(dialect),
            schema: None,
        };
        match errors.first() {
            Some(e) => e.message.clone(),
            None => emitter.create_sql(p.rels.len() - 1),
        }
    };
    let (plain, short) = ("d decimal, e decimal", "d decimal(12, 2), e decimal(6, 4)");
    for (columns, query, want) in [
        (
            plain,
            "select coalesce(sum(d), 0.125) as x from a",
            "coalesce(cast(sum(a.d) as decimal(38, 9)), 0.125)",
        ),
        (
            short,
            "select coalesce(sum(d), 0.125) as x from a",
            "coalesce(cast(sum(a.d) as decimal(38, 3)), 0.125)",
        ),
        (
            short,
            "select greatest(sum(d), min(e)) as x from a",
            "greatest(cast(sum(a.d) as decimal(38, 4)), cast(min(a.e) as decimal(38, 4)))",
        ),
        (
            short,
            "select case when count(*) > 1 then sum(d) else sum(d * e) end as x from a",
            "then cast(sum(a.d) as decimal(38, 6)) else cast(sum(a.d * a.e) as decimal(38, 6)) end",
        ),
        (
            short,
            "select sum(d) as x from a union all select sum(e) as x from a",
            "cast(sum(a.d) as decimal(38, 4)) as x",
        ),
        (
            short,
            "select coalesce(max(e), 12345678901234567.5 * 123456789012345678) as x from a",
            "12345678901234567.5 * 123456789012345678 as decimal(38, 4))",
        ),
        // These have room for everything
        (plain, "select coalesce(sum(d), 0) as x from a", "coalesce(sum(a.d), 0)"),
        (plain, "select coalesce(max(d), sum(d)) as x from a", "coalesce(max(a.d), sum(a.d))"),
        (short, "select coalesce(d, e) as x from a", "coalesce(a.d, a.e)"),
        (
            short,
            "select coalesce(sum(d) / 2, sum(d)) as x from a",
            "coalesce(sum(a.d) / 2, sum(a.d))",
        ),
        (
            plain,
            "select coalesce(sum(d * e * d), sum(d)) as x from a",
            "too many decimal places",
        ),
        (
            plain,
            "select sum(d * e * d) as x from a union all select sum(d) as x from a",
            "too many decimal places",
        ),
        (short, "select coalesce(sum(d * e * d), sum(d)) as x from a", "decimal(38, 8)"),
    ] {
        let got = sql("duckdb", columns, query);
        assert!(got.contains(want), "{query}\n{got}");
        assert!(!sql("postgres", columns, query).contains("decimal"), "{query}");
    }
}

#[test]
fn digits_are_declared_only_in_sources() {
    let error = |src: &str| sqpt_syntax::parse(0, src).unwrap_err().message;
    for ty in ["decimal(2, 3)", "decimal(39, 2)", "decimal(38, 19)", "decimal(0)"] {
        let e = error(&format!("source a from t (d {ty}) grain unknown;"));
        assert!(e.contains("such as `decimal(12, 2)`"), "{ty}: {e}");
    }
    let e = error("source a from t (d text) grain unknown; model m grain x as select cast(d as decimal(12, 2)) as x from a;");
    assert!(e.contains("not supported here"), "{e}");
}

#[test]
fn qualify_needs_a_subquery_in_some_dialects() {
    let model = "model m grain k as select distinct k, d as row_number from a qualify row_number() over (partition by k order by id) = 1;";
    for name in ["duckdb", "snowflake"] {
        let sql = view(name, model);
        assert!(
            sql.ends_with("qualify row_number() over (partition by a.k order by a.id nulls last) = 1;\n"),
            "{sql}"
        );
    }
    for name in ["postgres", "bigquery"] {
        let sql = view(name, model);
        // A name that no column has
        assert!(sql.contains("order by a.id nulls last) as row_number_\n"), "{sql}");
        assert!(sql.contains("as\nselect distinct\n  k,\n  row_number\nfrom (\n  select\n"), "{sql}");
        assert!(sql.ends_with(") as numbered\nwhere row_number_ = 1;\n"), "{sql}");
    }
}

#[test]
fn exists_and_in_become_exists() {
    let sql = view(
        "postgres",
        "model m grain id as select id from a
        where (k = 1 or k = 2) and id in (select x.k from a x) and not exists (select * from a y where y.k = a.id) and d > 0;",
    );
    let want = "where (a.k = 1 or a.k = 2) and a.d > 0
  and exists (select 1 from Raw.T as x where a.id = x.k)
  and not exists (select 1 from Raw.T as y where y.k = a.id);
";
    assert!(sql.ends_with(want), "{sql}");
}

#[test]
fn functions_with_over() {
    let model = "model m grain id as select id,
        sum(k) over (partition by k) as total,
        avg(d) over (order by id rows 6 preceding) as average,
        lag(e, 2, 0) over (order by id desc) as previous,
        id - lead(id) over (order by id nulls first) as next,
        max(b) over () as any_b
        from a;";
    let sql = view("postgres", model);
    for want in [
        "  sum(a.k) over (partition by a.k) as total,\n",
        "  cast(avg(a.d) over (order by a.id nulls last rows between 6 preceding and current row) as double precision) as average,\n",
        "  lag(a.e, 2, 0) over (order by a.id desc nulls last) as previous,\n",
        "  a.id - lead(a.id) over (order by a.id nulls first) as next,\n",
        "  bool_or(a.b) over () as any_b\n",
    ] {
        assert!(sql.contains(want), "{want}{sql}");
    }
}

#[test]
fn bigquery_calculates_keys_first() {
    let model = "model m grain x as select coalesce(k, 0) + 1 as x, count(*) as n from a where id > 0
        group by coalesce(k, 0) having coalesce(k, 0) > 1;";
    let sql = view("bigquery", model);
    let want = "select
  group_keys.key_1 + 1 as x,
  count(*) as n
from Raw.T as a
cross join unnest([struct(coalesce(a.k, 0) as key_1)]) as group_keys
where a.id > 0
group by group_keys.key_1
having group_keys.key_1 > 1;
";
    assert!(sql.ends_with(want), "{sql}");
    let sql = view("snowflake", model);
    assert!(sql.contains("  coalesce(a.k, 0) + 1 as x") && !sql.contains("group_keys"), "{sql}");
    // Not needed if the key is only a column of the result
    let model = "model m grain x as select coalesce(k, 0) as x, count(*) as n from a group by coalesce(k, 0) having count(*) > 1;";
    let sql = view("bigquery", model);
    assert!(sql.contains("\ngroup by coalesce(a.k, 0)\nhaving count(*) > 1"), "{sql}");
}

#[test]
fn bigquery_places_nulls_with_another_key() {
    let model = "model m grain id as select id,
        sum(k) over (order by id) as a,
        sum(k) over (order by id desc nulls first) as b,
        sum(k) over (order by id desc) as c,
        sum(k) over (order by id nulls first) as d,
        sum(k) over (order by id rows 1 preceding) as e,
        rank() over (order by id) as f
        from a;";
    let sql = view("bigquery", model);
    for want in [
        "(order by a.id is null, a.id) as a",
        "(order by a.id is null desc, a.id desc) as b",
        "(order by a.id desc nulls last) as c",
        "(order by a.id nulls first) as d",
        "(order by a.id nulls last rows between 1 preceding and current row) as e",
        "(order by a.id nulls last) as f",
    ] {
        assert!(sql.contains(want), "{want}\n{sql}");
    }
    let sql = view(
        "bigquery",
        "model m grain k as select k, string_agg(s, ', ' order by id, k desc) as x from a group by k;",
    );
    assert!(
        sql.contains("string_agg(a.s, ', ' order by a.id is null, a.id, a.k desc nulls last) as x"),
        "{sql}"
    );
}

#[test]
fn full_join_except_and_string_agg() {
    let full = "model m grain id as select id, a.k, coalesce(a.k, b.k) as either from a full join a b using (id) where a.k > 1;";
    let except = "model m grain id as select id from a except select id from a where k > 1;";
    let text = "model m grain k as select k, string_agg(s, ', ' order by id desc) as x,
        string_agg(distinct s, ';' order by s desc) as y from a group by k;";
    for (dialect, model, want) in [
        (
            "postgres",
            full,
            "select\n  coalesce(a.id, b.id) as id,\n  a.k as k,\n  coalesce(a.k, b.k) as either\nfrom Raw.T as a\nfull join Raw.T as b on a.id = b.id\nwhere a.k > 1",
        ),
        ("postgres", except, "\nexcept\n"),
        ("bigquery", except, "\nexcept distinct\n"),
        ("duckdb", text, "string_agg(a.s, ', ' order by a.id desc nulls last) as x"),
        ("duckdb", text, "string_agg(distinct a.s, ';' order by a.s desc"),
        (
            "snowflake",
            text,
            "listagg(a.s, ', ') within group (order by a.id desc nulls last) as x",
        ),
    ] {
        let sql = view(dialect, model);
        assert!(sql.contains(want), "{dialect}: {want}\n\n{sql}");
    }
}
