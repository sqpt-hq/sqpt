use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCE: &str = "source orders from raw.orders (id int not null, amount int) grain id;\n";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }
    fn run(&self, args: &[&str]) -> (i32, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        (
            o.status.code().unwrap(),
            String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap(),
        )
    }
    fn files(&self, sub: &str) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(self.0.join("sqpt-out").join(sub))
            .map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }
}

#[test]
fn exit_codes() {
    let d = Dir::new("exit_codes");
    assert_eq!(d.run(&["check"]).0, 2, "the file is missing");
    assert_eq!(d.run(&[]).0, 2);
    assert_eq!(d.run(&["check", "--nope"]).0, 2);
    for (body, code) in [
        ("model m grain id as select id from orders;", 0),
        ("model m grain amount as select id, amount from orders;", 1),
        ("model m grain id as select id from orders order by id;", 2),
        ("model m grain id as select nope from orders;", 2),
    ] {
        d.write("a.sqpt", &format!("{SOURCE}{body}"));
        assert_eq!(d.run(&["check"]).0, code, "{body}");
    }
}

#[test]
fn missing_grain_is_an_error_with_candidates() {
    let d = Dir::new("missing_grain");
    d.write("a.sqpt", &format!("{SOURCE}model m as\nselect id, amount from orders;"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 2);
    assert!(out.contains("grains that can be proven: grain id"), "{out}");
    assert!(out.contains("a.sqpt:2:7"), "{out}");
}

#[test]
fn strict_rejects_tested_claims() {
    let d = Dir::new("strict");
    d.write(
        "a.sqpt",
        &format!("{SOURCE}model m grain id tested amount > 0 because 'x' as select id, amount from orders;"),
    );
    assert_eq!(d.run(&["build"]).0, 0);
    assert!(d.files("tests").contains(&"model_m__2.sql".to_string()));
    assert_eq!(d.run(&["build", "--strict"]).0, 1);
    assert!(d.files("models").is_empty());
}

#[test]
fn failed_build_removes_only_generated_sql() {
    let d = Dir::new("stale");
    // Output is in dependency order, whatever the order of models and files
    d.write("a.sqpt", "model z grain id as select id from y;");
    d.write("b.sqpt", &format!("{SOURCE}model y grain id as select id from orders;"));
    assert_eq!(d.run(&["build"]).0, 0);
    assert_eq!(d.files("models"), ["001_y.sql", "002_z.sql"]);
    fs::write(d.0.join("sqpt-out/models/mine.sql"), "select 1;").unwrap();

    d.write("b.sqpt", "これは構文エラー");
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 2);
    assert!(out.contains("Removed"), "{out}");
    assert_eq!(d.files("models"), ["mine.sql"]);
    assert!(d.files("tests").is_empty());
}

#[test]
fn never_overwrites_user_files() {
    let d = Dir::new("overwrite");
    d.write("a.sqpt", &format!("{SOURCE}model m grain id as select id from orders;"));
    fs::create_dir_all(d.0.join("sqpt-out/models")).unwrap();
    fs::write(d.0.join("sqpt-out/models/001_m.sql"), "-- mine").unwrap();
    assert_eq!(d.run(&["build"]).0, 2);
    assert_eq!(fs::read_to_string(d.0.join("sqpt-out/models/001_m.sql")).unwrap(), "-- mine");
    assert_eq!(d.files("models"), ["001_m.sql"]);
}

#[test]
fn fanout_shows_cause_and_data() {
    let d = Dir::new("fanout");
    d.write("a.sqpt", include_str!("../../../examples/fanout/sales.sqpt"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1);
    for want in [
        "one row of `orders` (alias o) can match several rows of `payments` (alias p)",
        "example data that breaks the contract",
        "sum(total) is 2, but sum(orders.amount) is 1",
        "21 | left join payments p on",
        "remove this LEFT JOIN",
    ] {
        assert!(out.contains(want), "{want}\n{out}");
    }
}

#[test]
fn dialect_option() {
    let d = Dir::new("dialect");
    d.write(
        "a.sqpt",
        &format!("{SOURCE}model m grain id as select id, amount / 2 as half from orders;"),
    );
    assert_eq!(d.run(&["build", "--dialect", "oracle"]).0, 2);
    assert_eq!(d.run(&["build", "--schema", "a;b"]).0, 2);

    assert_eq!(d.run(&["build", "--dialect", "postgres", "--schema", "marts"]).0, 0);
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_m.sql")).unwrap();
    assert!(
        sql.contains("view marts.m as") && sql.contains("cast(orders.amount as double precision)"),
        "{sql}"
    );

    // BigQuery requires a schema. On failure, old SQL for another dialect must not remain either
    assert_eq!(d.run(&["check", "--dialect", "bigquery"]).0, 0);
    assert_eq!(d.run(&["build", "--dialect", "bigquery"]).0, 2);
    assert!(d.files("models").is_empty());
    let (code, out) = d.run(&["build", "--dialect", "bigquery", "--schema", "my-project.marts"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("has not been run on a real database yet"), "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_m.sql")).unwrap();
    assert!(sql.contains("view `my-project`.marts.m as"), "{sql}");
}

#[test]
fn compare_dialects() {
    let d = Dir::new("compare");
    let source = "source o from raw.o (id int not null, price decimal not null check (price >= 0.0000001), rate decimal not null check (rate >= 0.0000001)) grain id;\n";
    let model = |claim: &str| format!("{source}model m grain id ensures {claim} as select id, price * rate as tax from o;");
    d.write("a.sqpt", &model("tax >= 0"));
    let (code, out) = d.run(&["check", "--dialect", "all"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("warning: on snowflake, some results of `m` may change: the values of column `tax`"),
        "{out}"
    );
    assert!(!out.contains("warning: on postgres"), "{out}");

    // A bound with 14 decimal places cannot be kept on dialects that round to 12
    d.write("a.sqpt", &model("tax >= 0.00000000000001"));
    assert_eq!(d.run(&["check"]).0, 0);
    let (code, out) = d.run(&["check", "--dialect", "snowflake"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("can be proven on dialects with exact products"), "{out}");
    let (code, out) = d.run(&["check", "--dialect", "all"]);
    // A BigQuery decimal cannot represent this constant at all
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("unproven: on snowflake"), "{out}");
    assert_eq!(d.run(&["build", "--dialect", "all"]).0, 2);
}

#[test]
fn warn_about_case_gaps() {
    let d = Dir::new("gaps");
    let model = |els: &str| {
        format!(
            "source o from raw.o (id int not null, s text not null check (s in ('new', 'refunded'))) grain id;
             model m grain id as select id, case when s = 'new' then 1 {els} end as label from o;"
        )
    };
    d.write("a.sqpt", &model(""));
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("warning: the case in column `label` of `m` does not cover every row"),
        "{out}"
    );
    assert!(out.contains("is 'refunded'"), "{out}");
    // The warning is given only once, even when comparing dialects
    let (_, out) = d.run(&["check", "--dialect", "all"]);
    assert_eq!(out.matches("does not cover every row").count(), 1, "{out}");

    d.write("a.sqpt", &model("else null"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("warning"), "{out}");
}

#[test]
fn grain_explains_the_real_unit_and_the_fix_works() {
    let d = Dir::new("grain");
    let text = include_str!("../../../examples/grain/grain.sqpt");
    d.write("a.sqpt", text);
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1);
    let fix = "with payments_by_order_id
    grain order_id
    as (
      select order_id
      from payments p
      where p.status = 'done'
      group by order_id
    )";
    for want in [
        "the declaration says one row per order_id, but there is actually one row per combination of a row of `o` and a row of `p`",
        "add `p.payment_id` to the output and change the grain to order_id, p.payment_id",
        "rows are multiplied here",
        fix,
        "paid is also used",
    ] {
        assert!(out.contains(want), "{want}\n{out}");
    }
    // Applying the suggested fix makes it provable
    let fix = fix.replace("select order_id\n", "select order_id, sum(paid) as paid\n");
    let fixed = text
        .replace(
            "select o.order_id, o.amount, p.paid",
            &format!("{fix}\nselect o.order_id, o.amount, p.paid"),
        )
        .replace("left join payments p on", "left join payments_by_order_id p on")
        .replace(" and p.status = 'done';", ";");
    d.write("a.sqpt", &fixed);
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    // Fixing the declaration makes it provable too
    let declared = text
        .replace("grain order_id\nas", "grain order_id, payment_id\nas")
        .replace("p.paid\n", "p.paid, p.payment_id\n");
    d.write("a.sqpt", &declared);
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn grain_units_without_fanout() {
    let d = Dir::new("units");
    let source = "source o from raw.o (id int not null, c int not null, m int not null, v int) grain id;\n";
    // The source table is finer
    d.write("a.sqpt", &format!("{source}model m grain c as select c, v from o;"));
    let (_, out) = d.run(&["check"]);
    assert!(out.contains("there is actually one row per row of `o`"), "{out}");
    assert!(out.contains("use GROUP BY to get one row per c"), "{out}");
    // The GROUP BY keys are finer
    d.write(
        "a.sqpt",
        &format!("{source}model m grain c as select c, m, sum(v) as v from o group by c, m;"),
    );
    let (_, out) = d.run(&["check"]);
    assert!(
        out.contains("there is actually one row per combination of `o.c` and `o.m`"),
        "{out}"
    );
    assert!(out.contains("grains that can be proven: grain c, m"), "{out}");
}

#[test]
fn build_mentions_duckdb_bugs() {
    let d = Dir::new("note");
    d.write("a.sqpt", &format!("{SOURCE}model m grain id as select id from orders;"));
    assert!(d.run(&["build"]).1.contains("disabled_optimizers"));
    assert!(!d.run(&["build", "--dialect", "postgres"]).1.contains("disabled_optimizers"));
}

#[test]
fn functions_are_proven_and_expanded() {
    let d = Dir::new("functions");
    let text = include_str!("../../../examples/function/net_amount.sqpt");
    d.write("a.sqpt", text);
    let (code, out) = d.run(&["build", "--dialect", "postgres"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("function net_amount") && out.contains("model sales"), "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_sales.sql")).unwrap();
    assert!(sql.contains("case when") && !sql.contains("net_amount"), "{sql}");

    // If a function contract is violated, no SQL is written
    d.write("a.sqpt", &text.replace("then 0 else amount end", "then amount else 0 end"));
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("parameter") && out.contains("→ result of net_amount"), "{out}");
    assert!(d.files("models").is_empty());
    assert_eq!(d.run(&["check", "--dialect", "all"]).0, 1);

    // A failure can be shown even for a function without parameters
    d.write("a.sqpt", "function f() returns int ensures result > 1 as 1;");
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("→ result of f"), "{out}");
}

#[test]
fn latest_row_per_group() {
    let d = Dir::new("latest");
    let text = include_str!("../../../examples/latest/current_plan.sqpt");
    d.write("a.sqpt", text);
    let (code, out) = d.run(&["build", "--dialect", "postgres"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("warning"), "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_current_plan.sql")).unwrap();
    assert!(sql.contains("changed_at desc nulls last"), "{sql}");

    // Possible ties give a warning with a fix, and do not stop the build
    d.write("a.sqpt", &text.replace("changed_at desc, change_id desc", "changed_at desc"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("can have ties") && out.contains("change_id` to the end"), "{out}");
}

#[test]
fn union_of_two_tables() {
    let d = Dir::new("union");
    let text = include_str!("../../../examples/union/orders.sqpt");
    d.write("a.sqpt", text);
    let (code, out) = d.run(&["build", "--dialect", "postgres"]);
    assert_eq!(code, 0, "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_all_orders.sql")).unwrap();
    assert!(
        sql.contains("\nunion all\n") && sql.contains("cast(null as text) as coupon"),
        "{sql}"
    );
    d.run(&["build", "--dialect", "duckdb"]);
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_all_orders.sql")).unwrap();
    assert!(sql.contains("  null as coupon"), "{sql}");

    // If the distinguishing column is missing from the grain, show the reason and the fix
    d.write("a.sqpt", &text.replace("grain channel, order_id", "grain order_id"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1, "{out}");
    for s in [
        "SELECT 1 and SELECT 2 may return rows with the same order_id",
        "grain channel, order_id",
        "example data that breaks the contract",
    ] {
        assert!(out.contains(s), "{s}\n{out}");
    }
    assert!(!out.contains("SELECT all_orders"), "{out}");
}

#[test]
fn version() {
    let o = Command::new(env!("CARGO_BIN_EXE_sqpt")).arg("--version").output().unwrap();
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8(o.stdout).unwrap().trim(),
        concat!("sqpt ", env!("CARGO_PKG_VERSION"))
    );
}

/// The SQL examples in docs/syntax.md form one project, and every contract in them is proven or tested
#[test]
fn syntax_reference_examples_pass() {
    let doc = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/syntax.md")).unwrap();
    // The text between the fences is in the odd positions
    let blocks: Vec<_> = doc
        .split("```")
        .skip(1)
        .step_by(2)
        .filter_map(|b| b.strip_prefix("sql\n"))
        .collect();
    assert_eq!(blocks.len(), 12);
    let d = Dir::new("syntax_reference");
    d.write("a.sqpt", &blocks.concat());
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("warning"), "{out}");
}

#[test]
fn combine_checks() {
    let d = Dir::new("combine_checks");
    d.write(
        "a.sqpt",
        "source t from raw.t (id int not null, a int not null check (a >= 0)) grain id;
         source u from raw.u (id int not null) grain id;
         model m grain id as select id from t;",
    );
    let tests = |args: &[&str]| {
        let (code, out) = d.run(args);
        assert_eq!(code, 0, "{out}");
        d.files("tests")
    };
    assert!(tests(&["build"]).contains(&"source_t__a_not_null.sql".into()));
    let files = tests(&["build", "--combine-checks"]);
    // A single test stays as it is
    let want = [
        "source_t__a_type.sql",
        "source_t__grain.sql",
        "source_t__id_type.sql",
        "source_t__rows.sql",
        "source_u__grain.sql",
        "source_u__id_not_null.sql",
        "source_u__id_type.sql",
    ];
    assert_eq!(files, want);
    let sql = fs::read_to_string(d.0.join("sqpt-out/tests/source_t__rows.sql")).unwrap();
    assert!(
        sql.contains("--   check_1: check (a >= 0)\n") && sql.contains("id_not_null + a_not_null + check_1 > 0"),
        "{sql}"
    );
    assert_eq!(d.run(&["check", "--combine-checks"]).0, 2);
}
