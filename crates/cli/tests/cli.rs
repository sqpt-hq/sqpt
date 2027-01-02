use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const SOURCE: &str = "source orders from raw.orders (id int not null, amount int) grain id;\n";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        Dir(common::empty_dir(name))
    }
    fn write(&self, name: &str, text: &str) {
        common::write(&self.0.join(name), text);
    }
    fn run(&self, args: &[&str]) -> (i32, String) {
        common::sqpt(&self.0, args)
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
fn the_last_line_says_whether_it_passed() {
    let d = Dir::new("last_line");
    let last = |body: &str, args: &[&str]| {
        d.write("a.sqpt", &format!("{SOURCE}{body}"));
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(args)
            .current_dir(&d.0)
            .output()
            .unwrap();
        let out = String::from_utf8(o.stdout).unwrap();
        (out.lines().last().unwrap_or_default().to_string(), out)
    };
    let (line, out) = last("model m grain id as select id from orders;", &["check"]);
    assert_eq!(line, "✓ passed: the contract is proven");
    assert!(out.contains("  ✓ proven       grain id\n"), "{out}");

    let tested = "model m grain id tested amount > 0 because 'x' as select id, amount from orders;";
    let (line, out) = last(tested, &["check"]);
    assert!(
        line.starts_with("✓ passed: 1 of 2 contracts are proven. The others depend on"),
        "{line}"
    );
    assert!(out.contains("  • tested       tested amount > 0"), "{out}");
    let (line, _) = last(tested, &["check", "--strict"]);
    assert!(line.starts_with("✗ failed: with --strict"), "{line}");

    let wrong = "model m grain amount ensures id > 0 as select id, amount from orders;";
    let (line, out) = last(wrong, &["check"]);
    assert_eq!(line, "✗ failed: 2 contracts are not proven");
    assert!(out.contains("  ✗ unproven     grain amount\n"), "{out}");
    assert_eq!(last(wrong, &["build"]).0, line);
    let (line, _) = last("model m grain id as select cast('x' as int) as n, id from orders;", &["check"]);
    assert_eq!(line, "✗ failed: 1 `cast` could fail");
    assert_eq!(
        last("model m grain id as select nope from orders;", &["check"]).0,
        "✗ failed: 1 error"
    );
    // An error that stops the command
    let good = "model m grain id as select id from orders;";
    assert_eq!(last(good, &["check", "missing.sqpt"]).0, "✗ failed: 1 error");
    assert_eq!(last(good, &["run", "--database", "missing.db"]).0, "✗ failed: 1 error");
}

#[test]
fn suggests_the_contracts_missing_upstream() {
    let d = Dir::new("missing_upstream");
    let check = |ctes: &str| {
        d.write(
            "a.sqpt",
            &format!(
                "source lines from raw.lines (id int not null, k int not null, x int not null check (x >= 0), y bool not null) grain id;
                 model up grain k as select k, sum(x) as total, sum(case when y then x else 0 end) as part from lines group by k;
                 model m grain k ensures p <= t as with {ctes} select c.k, c.total as t, c.part as p from c;"
            ),
        );
        d.run(&["check"])
    };
    let (code, out) = check("c grain k as (select k, total, part from up)");
    assert_eq!(code, 1);
    assert!(out.contains("to prove it, add these contracts:"), "{out}");
    assert!(out.contains("in model `up`: ensures part <= total"), "{out}");
    assert!(out.contains("in CTE `m.c`: ensures part <= total"), "{out}");
    assert!(!out.contains("tested ..."), "{out}");
    // Nothing is suggested if it would not help
    let (code, out) = check("c grain k as (select k, sum(x) as total, max(k) as part from lines group by k)");
    assert_eq!(code, 1);
    assert!(!out.contains("to prove it"), "{out}");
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

/// The links could come with a project from someone else
#[cfg(unix)]
#[test]
fn links_in_the_output_are_not_followed() {
    use std::os::unix::fs::symlink;
    let d = Dir::new("links");
    d.write("p/a.sqpt", &format!("{SOURCE}model m grain id as select id from orders;"));
    d.write("other/models/mine.sql", "-- generated by sqpt; do not edit\n");
    let p = Dir(d.0.join("p"));
    let untouched = || {
        let names = |sub: &str| fs::read_dir(d.0.join(sub)).unwrap().count();
        assert_eq!((names("other"), names("other/models")), (1, 1));
    };
    // The whole directory
    symlink(d.0.join("other"), p.0.join("sqpt-out")).unwrap();
    for command in ["build", "docs"] {
        let (code, out) = p.run(&[command]);
        assert!(code == 2 && out.contains("sqpt-out is a symbolic link"), "{out}");
        untouched();
    }
    // Something in it
    fs::remove_file(p.0.join("sqpt-out")).unwrap();
    fs::create_dir_all(p.0.join("sqpt-out/docs")).unwrap();
    symlink(d.0.join("other/models"), p.0.join("sqpt-out/models")).unwrap();
    symlink(d.0.join("other/new.css"), p.0.join("sqpt-out/docs/style.css")).unwrap();
    for command in ["build", "docs"] {
        let (code, out) = p.run(&[command]);
        assert!(code == 2 && out.contains("is a symbolic link"), "{out}");
        untouched();
    }
    // Also after an error, when old files are removed
    p.write("a.sqpt", "model");
    assert_eq!(p.run(&["build"]).0, 2);
    untouched();
    // A link that the user names is fine
    p.write("a.sqpt", &format!("{SOURCE}model m grain id as select id from orders;"));
    symlink(d.0.join("other"), p.0.join("named")).unwrap();
    assert_eq!(p.run(&["build", "--out", "named"]).0, 0);
    assert!(d.0.join("other/models/001_m.sql").exists());
}

#[test]
fn control_characters_are_not_printed() {
    let d = Dir::new("control");
    d.write(
        "a.sqpt",
        "model m grain id as select id from nowhere where k = '\u{1b}]0;title\u{7}\u{1b}[2J\u{9b}1m\u{202e}\r売上';",
    );
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 2);
    assert!(out.contains("売上") && out.contains('\u{fffd}'), "{out}");
    assert!(!out.contains(['\u{1b}', '\u{7}', '\u{9b}', '\u{202e}', '\r']), "{out:?}");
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
    let note = "has not been run on a real database yet";
    assert!(!out.contains(note), "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_m.sql")).unwrap();
    assert!(sql.contains("view `my-project`.marts.m as"), "{sql}");
    let (code, out) = d.run(&["build", "--dialect", "snowflake"]);
    assert!(code == 0 && out.contains(note), "{out}");
}

#[test]
fn a_file_with_one_column_on_bigquery() {
    let d = Dir::new("one_column");
    d.write("codes.csv", "code\nA\nB\n");
    d.write(
        "a.sqpt",
        "source codes from 'codes.csv' (code text not null) grain code; model m grain code as select code from codes;",
    );
    let (code, out) = d.run(&["build", "--dialect", "bigquery", "--schema", "marts"]);
    assert_eq!(code, 0, "{out}");
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_codes.sql")).unwrap();
    // `('B')` would be a text and not a row
    assert!(sql.contains("  struct('B')\n"), "{sql}");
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
fn truncated_dates() {
    let d = Dir::new("trunc");
    let source = "source s from raw.s (day date not null, n int not null) grain day;";
    let check = |model: &str| {
        d.write("a.sqpt", &format!("{source}{model}"));
        d.run(&["check"])
    };
    let (code, out) = check(
        "model m grain month ensures month is not null ensures sum(n) = sum(s.n) as
         select date_trunc('month', day) as month, sum(n) as n from s group by date_trunc('month', day);",
    );
    assert_eq!(code, 0, "{out}");
    let (code, out) = check("model m grain month as select date_trunc('month', day) as month from s;");
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("is the same for everything in one month") && out.contains("counterexample found"),
        "{out}"
    );
    // UTC has no times that happen twice, so the grain is kept in both directions
    d.write(
        "a.sqpt",
        "source s from raw.s (at timestamp not null) grain at;
         model a grain t as select at at time zone 'UTC' as t from s;
         model b grain t as select t at time zone 'UTC' as t from a;",
    );
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    d.write(
        "a.sqpt",
        "source s from raw.s (day date not null) grain day; model m grain day as select day, date_trunc('week', day) as week from s;",
    );
    let (code, out) = d.run(&["check", "--dialect", "bigquery"]);
    assert!(code == 2 && out.contains("`date_trunc` is not supported for bigquery yet"), "{out}");
}

/// Anything that would depend on the time zone of the connection is an error
#[test]
fn time_zones_are_required() {
    let d = Dir::new("times");
    let check = |expr: &str, args: &[&str]| {
        d.write(
            "a.sqpt",
            &format!(
                "source o from raw.o (id int not null, t timestamptz not null, l timestamp not null, d date not null) grain id;
                 model m grain id, x as select id, {expr} as x from o;"
            ),
        );
        d.run(&[&["check"], args].concat())
    };
    for ok in [
        "cast(l as date)",
        "cast(t at time zone 'Asia/Tokyo' as date)",
        "t at time zone 'America/New_York' < l",
        "l at time zone 'UTC' at time zone 'Asia/Tokyo'",
        "l at time zone 'UTC' < t",
        "date_trunc('month', d) <= d",
        "date_trunc('hour', l) <= l",
        "t >= timestamptz '2026-01-05 09:00:00+09:00'",
        "coalesce(l, timestamp '2026-01-05 09:00:00.123456')",
    ] {
        let (code, out) = check(ok, &[]);
        assert_eq!(code, 0, "{ok}: {out}");
    }
    for (expr, message) in [
        ("cast(t as date)", "write the time zone, such as"),
        ("t < l", "cannot compare different types (timestamptz and timestamp)"),
        ("d < t", "the result would depend on the time zone of the connection"),
        ("l at time zone 'Asia/Tokyo'", "`at time zone 'UTC' at time zone 'Asia/Tokyo'`"),
        ("d at time zone 'UTC'", "needs timestamptz or timestamp, but this is date"),
        ("date_trunc('month', t)", "convert the timestamptz first"),
        ("date_trunc('day', d)", "this is a date"),
        ("date_trunc('month', id)", "needs a date or timestamp, but this is int"),
        ("date_trunc('decade', d)", "the units are 'year', 'quarter'"),
        ("t at time zone 'Asia/Tokio'", "did you mean 'Asia/Tokyo'?"),
        ("t at time zone 'JST'", "Abbreviations and offsets are not supported"),
        ("t < timestamptz '2026-01-05 09:00:00'", "the offset from UTC is required"),
        ("l < timestamp '2026-02-29 09:00:00'", "write a time that exists"),
    ] {
        let (code, out) = check(expr, &[]);
        assert_eq!(code, 2, "{expr}: {out}");
        assert!(out.contains(message), "{expr}: {out}");
    }
    for dialect in ["bigquery", "snowflake"] {
        let (code, out) = check("cast(l as date)", &["--dialect", dialect]);
        assert_eq!(code, 2, "{out}");
        assert!(
            out.contains(&format!("the type timestamp is not supported for {dialect} yet")),
            "{out}"
        );
    }
    // Two times on the same day
    d.write(
        "a.sqpt",
        "source o from raw.o (t timestamptz not null) grain t; model m grain x as select cast(t at time zone 'Asia/Tokyo' as date) as x from o;",
    );
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("is the same for everything in one day") && out.contains("counterexample found"),
        "{out}"
    );
}

/// A query for one day has exactly the rows of that day
#[test]
fn rows_of_a_day() {
    let d = Dir::new("days");
    let check = |from: &str, contract: &str| {
        d.write(
            "a.sqpt",
            &format!(
                "source c from raw.c (id int not null) grain id;
                 source o from raw.o (id int not null, t timestamptz not null, l timestamp not null, d date, n int) grain id;
                 model m grain id ensures {contract} as select o.id, o.t, o.d from o {from};"
            ),
        );
        d.run(&["check"])
    };
    let tokyo = "all o where cast(t at time zone 'Asia/Tokyo' as date) = today('Asia/Tokyo') - 1";
    let new_york = "all o where cast(t at time zone 'America/New_York' as date) = date '2026-03-08'";
    let range = "where t >= start_of_day(today('Asia/Tokyo') - 1, 'Asia/Tokyo') and t < start_of_day(today('Asia/Tokyo'), 'Asia/Tokyo')";
    for (from, contract) in [
        (range, tokyo),
        (&format!("left join c on c.id = o.id {range}"), tokyo),
        ("where cast(t at time zone 'Asia/Tokyo' as date) = today('Asia/Tokyo') - 1", tokyo),
        // A day with 23 hours
        (
            "where t >= start_of_day(date '2026-03-08', 'America/New_York') and t < start_of_day(date '2026-03-09', 'America/New_York')",
            new_york,
        ),
        // The same moments, written as constants
        (
            "where t >= timestamptz '2026-01-05 00:00:00+09:00' and t < timestamptz '2026-01-05 15:00:00+00:00'",
            "all o where cast(t at time zone 'Asia/Tokyo' as date) = date '2026-01-05'",
        ),
        (
            "where d >= date '2026-01-01' and d < date '2026-02-01'",
            "all o where date_trunc('month', d) = date '2026-01-01'",
        ),
        ("where d = date '2026-01-01' - 1", "d = date '2025-12-31'"),
        (
            "where cast(l as date) = date '2026-01-05'",
            "all o where l >= timestamp '2026-01-05 00:00:00' and l < timestamp '2026-01-06 00:00:00'",
        ),
        (range, "t < start_of_day(today('Asia/Tokyo'), 'Asia/Tokyo')"),
        ("", "all o"),
    ] {
        let (code, out) = check(from, contract);
        assert_eq!(code, 0, "{from}: {out}");
    }
    for (from, contract, reason) in [
        // One day too early, the days of another time zone, the first moment of the next day, and half of the last second
        (
            "where cast(t at time zone 'Asia/Tokyo' as date) = today('Asia/Tokyo') - 2",
            tokyo,
            "can remove rows of `o`",
        ),
        (
            "where cast(t at time zone 'UTC' as date) = today('UTC') - 1",
            tokyo,
            "can remove rows of `o`",
        ),
        (&range.replace("<", "<="), tokyo, "is not true can be used"),
        (
            "where t at time zone 'Asia/Tokyo' between timestamp '2026-01-05 00:00:00' and timestamp '2026-01-05 23:59:59'",
            "all o where cast(t at time zone 'Asia/Tokyo' as date) = date '2026-01-05'",
            "14:59:59.5+00:00",
        ),
        // Other conditions and joins
        (&format!("{range} and n > 0"), tokyo, "`o.n > 0` can remove rows of `o`"),
        (&format!("join c on c.id = o.id {range}"), tokyo, "can remove or repeat rows of `o`"),
        (&format!("left join c on c.id > o.id {range}"), tokyo, "used more than once"),
        ("where n > 0", "all o", "can remove rows of `o`"),
        ("", "d > date '2026-01-01'", "do not limit it to"),
    ] {
        let (code, out) = check(from, contract);
        assert_eq!(code, 1, "{from}: {out}");
        assert!(out.contains(reason) && out.contains("counterexample found"), "{from}: {out}");
    }
    for (from, contract, message) in [
        ("where d = today()", tokyo, "a time zone, such as 'Asia/Tokyo'"),
        ("where d = current_date", tokyo, "write `today('Asia/Tokyo')`"),
        ("where d = today('Asia/Tokio')", tokyo, "did you mean 'Asia/Tokyo'?"),
        ("where t < start_of_day(d, 'America/Havana')", tokyo, "midnight happens twice"),
        ("where t < start_of_day(t, 'UTC')", tokyo, "needs a date, but this is timestamptz"),
        ("where d < d + n", tokyo, "only a whole number of days"),
        ("where d < d + 40000", tokyo, "at most 36500"),
        ("where d < d * 2", tokyo, "can only be used with `+` and `-`"),
        ("", "all c", "needs `c` to be the first table in FROM"),
    ] {
        let (code, out) = check(from, contract);
        assert_eq!(code, 2, "{from}: {out}");
        assert!(out.contains(message), "{from}: {out}");
    }
}

/// The start of a month, quarter, year or week that depends on today
#[test]
fn rows_of_a_month() {
    let d = Dir::new("months");
    let check = |filter: &str, contract: &str| {
        // Shorter names for the dates that are used often
        let long = |s: &str| {
            s.replace("DAY", "cast(t at time zone 'Asia/Tokyo' as date)")
                .replace("MONTH", "date_trunc('month', NOW)")
                .replace("QUARTER", "date_trunc('quarter', NOW)")
                .replace("WEEK", "date_trunc('week', NOW)")
                .replace("NOW", "today('Asia/Tokyo')")
        };
        d.write(
            "a.sqpt",
            &format!(
                "source o from raw.o (id int not null, t timestamptz not null, d date) grain id;
                 model m grain id ensures {} as select id, d from o where {};",
                long(contract),
                long(filter)
            ),
        );
        d.run(&["check"])
    };
    let last = "all o where date_trunc('month', DAY) = MONTH - interval '1 month'";
    let range = "t >= start_of_day(MONTH - interval '1 month', 'Asia/Tokyo') and t < start_of_day(MONTH, 'Asia/Tokyo')";
    for (filter, contract) in [
        (range, last),
        ("date_trunc('month', DAY) = date_trunc('month', MONTH - 1)", last),
        (
            "DAY >= MONTH and DAY < MONTH + interval '1 month'",
            "all o where date_trunc('month', DAY) = MONTH",
        ),
        (
            "DAY >= QUARTER - interval '3 months' and DAY < QUARTER",
            "all o where date_trunc('quarter', DAY) = QUARTER - interval '3 months'",
        ),
        ("DAY >= WEEK - 7 and DAY < WEEK", "all o where date_trunc('week', DAY) = WEEK - 7"),
        // From the first day of the month until yesterday
        (
            "DAY >= MONTH and DAY < NOW",
            "all o where date_trunc('month', DAY) = MONTH and DAY < NOW",
        ),
        (
            "d >= date '2026-01-01' - interval '2 months' and d < date '2026-01-01'",
            "d >= date '2025-11-01'",
        ),
    ] {
        let (code, out) = check(filter, contract);
        assert_eq!(code, 0, "{filter}: {out}");
    }
    for (filter, contract) in [
        (&*range.replace("<", "<="), last),
        ("date_trunc('month', DAY) = MONTH", last),
        (
            "date_trunc('month', cast(t at time zone 'UTC' as date)) = MONTH - interval '1 month'",
            last,
        ),
        ("DAY >= MONTH and DAY <= NOW", "all o where date_trunc('month', DAY) = MONTH"),
        ("DAY >= MONTH and DAY < NOW", "all o where date_trunc('month', DAY) = MONTH"),
    ] {
        let (code, out) = check(filter, contract);
        assert!(code == 1 && out.contains("counterexample found"), "{filter}: {out}");
    }
    for (filter, message) in [
        ("d >= NOW - interval '1 month'", "one month before March 31 does not exist"),
        ("d >= d - interval '1 month'", "only be added to the first day of a month"),
        ("t >= t - interval '1 month'", "only be added to a date, but this is timestamptz"),
        ("d >= MONTH - interval '7 days'", "write the number itself"),
        ("d >= MONTH - interval '0 months'", "write a number of months or years"),
        ("d >= MONTH - interval '1200 years'", "at most 1200 months"),
        ("d >= interval '1 month'", "only be used after a date"),
        ("d >= MONTH * interval '1 month'", "only be used with `+` and `-`"),
    ] {
        let (code, out) = check(filter, last);
        assert!(code == 2 && out.contains(message), "{filter}: {out}");
    }
}

/// A table keeps the day on which it was created, but a view does not
#[test]
fn today_in_a_table() {
    let d = Dir::new("today_table");
    for (kind, code) in [("view", 0), ("table", 1)] {
        d.write(
            "a.sqpt",
            &format!(
                "source o from raw.o (id int not null, d date not null) grain id;
                 model a materialization {kind} grain id ensures d = today('UTC') as select id, d from o where d = today('UTC');
                 model b grain id ensures d = today('UTC') as select id, d from a;"
            ),
        );
        let (got, out) = d.run(&["check"]);
        assert_eq!(got, code, "{kind}: {out}");
    }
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
    assert_eq!(blocks.len(), 29);
    let d = Dir::new("syntax_reference");
    d.write("a.sqpt", &blocks.concat());
    let csv = doc.split("```csv\n").nth(1).unwrap().split("```").next().unwrap();
    d.write("foods.csv", csv);
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("warning"), "{out}");
    // The error in the same section
    d.write(
        "foods.csv",
        &format!("{csv}RI,Rice,0.10\n").replace("TE,\"Tea, green\",0.08\n", "TE,Tea,0.08\n"),
    );
    let (code, out) = d.run(&["check"]);
    let error = doc.split("```text\nerror: more than").nth(1).unwrap().split("```").next().unwrap();
    assert!(code == 2 && out.contains(error), "{out}");
}

/// The text after `start` in the frontmatter of a page
fn frontmatter<'a>(page: &'a str, start: &str) -> &'a str {
    let head = page.strip_prefix("---\n").and_then(|p| p.split_once("\n---\n")).unwrap().0;
    head.lines().find_map(|l| l.strip_prefix(start)).unwrap()
}

/// docs/okf is for AI agents. The examples on each page form one project without errors or warnings,
/// and the index lists every page with its description
#[test]
fn okf_pages_pass() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/okf");
    let index = fs::read_to_string(dir.join("index.md")).unwrap();
    assert_eq!(frontmatter(&index, "okf_version: "), "\"0.3\"");
    let mut examples = 0;
    for file in fs::read_dir(&dir).unwrap() {
        let name = file.unwrap().file_name().into_string().unwrap();
        if name == "index.md" {
            continue;
        }
        let page = fs::read_to_string(dir.join(&name)).unwrap();
        assert!(!frontmatter(&page, "type: ").is_empty());
        let entry = format!(
            "* [{}]({name}) - {}\n",
            frontmatter(&page, "title: "),
            frontmatter(&page, "description: ")
        );
        assert!(index.contains(&entry), "{entry}");
        let sql: String = page
            .split("```")
            .skip(1)
            .step_by(2)
            .filter_map(|b| b.strip_prefix("sql\n"))
            .collect();
        if sql.is_empty() {
            continue;
        }
        let d = Dir::new(&format!("okf_{}", name.trim_end_matches(".md")));
        d.write("a.sqpl", &sql);
        let (code, out) = d.run(&["check"]);
        assert!(code == 0 && !out.contains("warning"), "{name}: {out}");
        examples += 1;
    }
    assert!(examples > 0);
}

/// Both documents about SQPL mention every function, and every word that the editor shows as a keyword
#[test]
fn documents_mention_all_words() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let d = Dir::new("words");
    d.write(
        "a.sqpl",
        "source s from t (a int) grain unknown; model m grain unknown as select nope(a) as b from s;",
    );
    let (_, out) = d.run(&["check"]);
    let functions = out.split("available functions: ").nth(1).unwrap().lines().next().unwrap();
    let mut words: Vec<String> = functions.split(", ").map(str::to_string).collect();
    // The patterns of the editor look like `(?i)\\b(sum|count|current\\s+row)\\b`
    let grammar = fs::read_to_string(root.join("editors/vscode/syntaxes/sqpt.tmLanguage.json")).unwrap();
    for list in grammar.split("(?i)\\\\b(").skip(1) {
        let list = list.split(')').next().unwrap().replace("\\\\s+", " ");
        words.extend(list.split('|').map(str::to_string));
    }
    assert!(words.len() > 100 && words.iter().any(|w| w == "at time zone"), "{words:?}");
    let okf: String = fs::read_dir(root.join("docs/okf"))
        .unwrap()
        .map(|f| fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    for (name, text) in [
        ("docs/okf", okf),
        ("docs/syntax.md", fs::read_to_string(root.join("docs/syntax.md")).unwrap()),
    ] {
        let text = text.to_lowercase();
        let has = |w: &str| {
            text.match_indices(w).any(|(i, _)| {
                let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                !word(text[..i].chars().next_back()) && !word(text[i + w.len()..].chars().next())
            })
        };
        let missing: Vec<_> = words.iter().filter(|w| !has(w)).collect();
        assert!(missing.is_empty(), "{name} does not mention {missing:?}");
    }
}

const RATES: &str =
    "source rates from 'rates.csv' (code text not null, n int check (n > 0), d decimal(4, 2), day date, ok bool) grain code;
    model m grain code as select code, n from rates;";

#[test]
fn files_are_compared_with_their_declarations() {
    let d = Dir::new("csv");
    d.write("a.sqpt", RATES);
    // The order of the columns does not matter, and others are ignored
    let good = "\u{feff}memo,OK,day,d,n,code\r\n\"x\ny\",TRUE,2024-02-29,-12.50,1,a\r\n,,,,,\"\"\r\n";
    d.write("rates.csv", good);
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    for (text, at, message) in [
        ("", "1:1", "the file is empty"),
        ("code,n,d,day\n", "1:1", "no column `ok`"),
        ("code;n;d;day;ok\n", "1:1", "not separated with commas"),
        ("code,n,d,day,ok,Code\n", "1:17", "in the header twice"),
        ("code,n,d,day,ok\na,1,1,,\n\n", "3:1", "this line is empty"),
        ("code,n,d,day,ok\na,1,1,5,,\n", "2:1", "has 6 values, but the header has 5"),
        ("code,n,d,day,ok\n,1,1,,\n", "2:1", "declared `not null`"),
        ("code,n,d,day,ok\na, 1,1,,\n", "2:3", "not int: ' 1'"),
        ("code,n,d,day,ok\na,0,1,,\n", "2:3", "`check (n > 0)`"),
        ("code,n,d,day,ok\na,1,123.5,,\n", "2:5", "not decimal(4, 2): '123.5'"),
        ("code,n,d,day,ok\na,1,1.505,,\n", "2:5", "not decimal(4, 2)"),
        ("code,n,d,day,ok\na,1,1,2023-02-29,\n", "2:7", "not date"),
        ("code,n,d,day,ok\na,1,1,,yes\n", "2:8", "not bool"),
        (
            "code,n,d,day,ok\n\"a\nb\",1,1,,\na,1,1,,\na,2,1,,\n",
            "5:1",
            "the first of these rows is on line 4",
        ),
    ] {
        d.write("rates.csv", text);
        let (code, out) = d.run(&["check"]);
        assert!(
            code == 2 && out.contains(&format!("rates.csv:{at}\n")) && out.contains(message),
            "{text}: {out}"
        );
    }
    // Only the first problems are listed
    d.write("rates.csv", &format!("code,n,d,day,ok\n{}", ",1,1,,\n".repeat(50)));
    let (_, out) = d.run(&["check"]);
    assert!(
        out.contains("the file has 30 more problems") && out.contains("failed: 20 errors"),
        "{out}"
    );
    let rows = |n: usize| (0..n).fold("code,n,d,day,ok\n".to_string(), |s, i| s + &format!("{i},,,,\n"));
    for (n, want) in [(10_000, 0), (10_001, 2)] {
        d.write("rates.csv", &rows(n));
        let (code, out) = d.run(&["check"]);
        assert!(code == want && (want == 0 || out.contains("the limit is 10000")), "{out}");
    }
    d.write("rates.csv", &"x".repeat(1_000_001));
    let (code, out) = d.run(&["check"]);
    assert!(code == 2 && out.contains("the limit is 1000000"), "{out}");
}

#[test]
fn files_that_cannot_be_read() {
    let d = Dir::new("csv_paths");
    d.write("out.csv", "a\n");
    d.write("p/sub/x.csv", "a\n");
    d.write("p/sub/dir.csv/x", "");
    fs::write(d.0.join("p/sub/latin.csv"), b"a\n\xe9\n").unwrap();
    let source = |path: &str| d.write("p/sub/q.sqpt", &format!("source q from '{path}' (a int) grain unknown;"));
    for (path, message) in [
        ("none.csv", "there is no file"),
        ("dir.csv", "is not a file"),
        ("q.sqpt", "is not a .csv file"),
        ("../../out.csv", "outside"),
        ("/etc/x.csv", "must be a path from"),
        ("c:\\\\x.csv", "must be a path from"),
        ("latin.csv", "not UTF-8 (line 2)"),
    ] {
        source(path);
        let (code, out) = d.run(&["check", "p"]);
        assert!(code == 2 && out.contains(message) && out.contains("q.sqpt:1:15"), "{path}: {out}");
    }
    // A project can have the file in another directory
    source("../../out.csv");
    d.write("sqpt.toml", "sqls = \"p\"");
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    d.write("p/sub/q.sqpt", "source q from 'x.csv' (a timestamp) grain unknown;");
    let (code, out) = d.run(&["check"]);
    assert!(code == 2 && out.contains("type timestamp yet"), "{out}");
    // The table would have the same name as another one
    for other in [
        "model q grain unknown as select 1 as a from s;",
        "source t from sub__q (a int) grain a;",
        "model n grain a as with sub__q grain a as (select a from s) select a from sub__q;",
    ] {
        d.write("p/sub/q.sqpt", "source q from 'x.csv' (a int) grain unknown;");
        d.write(
            "p/b.sqpt",
            &format!(
                "source s from s (a int) grain a; {}",
                other.replace("model q", "model sub__q").replace("grain unknown as", "grain a as")
            ),
        );
        let (code, out) = d.run(&["check"]);
        assert!(code == 2 && out.contains("sub__q"), "{other}: {out}");
    }
}

#[test]
fn files_become_sql() {
    let d = Dir::new("csv_sql");
    d.write("a.sqpt", RATES);
    d.write("rates.csv", "code,n,d,day,ok\n\"it's\n\\\",,1,2024-01-01,true\n\"\",5,,,\n");
    for (dialect, parts) in [
        (
            "duckdb",
            &[
                "('it''s' || chr(10) || '\\', cast(null as bigint), 1.0, date '2024-01-01', true)",
                "cast(d as decimal(4, 2)) as d",
            ][..],
        ),
        ("postgres", &["drop table if exists x.rates;", "  ('', 5, null, null, null)\n"]),
        ("snowflake", &["'it''s' || chr(10) || '\\\\'", "number(4, 2)"]),
        (
            "bigquery",
            &["from unnest(array<struct<code string, n int64, d numeric, day date, ok bool>>[\n  ('it\\'s\\n\\\\', "],
        ),
    ] {
        let (code, out) = d.run(&["build", "--dialect", dialect, "--schema", "x"]);
        assert!(code == 0 && out.contains("(tables from files: 1, models: 1, tests: 0)"), "{out}");
        let sql = fs::read_to_string(d.0.join("sqpt-out/models/001_rates.sql")).unwrap();
        for part in parts {
            assert!(sql.contains(part), "{part}\n{sql}");
        }
        assert_eq!(d.files("models"), ["001_rates.sql", "002_m.sql"]);
    }
    // What only the database can decide is a warning, and becomes a test
    d.write("a.sqpt", &RATES.replace("day date", "day date check (day <= today('UTC'))"));
    let (code, out) = d.run(&["build"]);
    assert!(code == 0 && out.contains("only the database can decide"), "{out}");
    assert_eq!(d.files("tests"), ["source_rates__check_2.sql"]);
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

/// A project with the examples in docs/projects.md
fn project(name: &str) -> Dir {
    let d = Dir::new(name);
    assert_eq!(d.run(&["init"]).0, 0);
    let doc = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/projects.md")).unwrap();
    let mut n = 0;
    for b in doc.split("```").skip(1).step_by(2) {
        if let Some((path, text)) = b.strip_prefix("sql\n-- ").and_then(|b| b.split_once('\n')) {
            d.write(path, text);
            n += 1;
        }
    }
    assert_eq!(n, 4);
    d
}

#[test]
fn init_creates_a_project() {
    let d = Dir::new("init");
    d.write("p/README.md", "mine");
    let (code, out) = d.run(&["init", "p"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(fs::read_to_string(d.0.join("p/README.md")).unwrap(), "mine");
    for f in ["raw", "facts", "dimensions"] {
        assert!(d.0.join("p/sqls").join(f).join(".gitkeep").is_file());
    }
    assert_eq!(fs::read_to_string(d.0.join("p/.gitignore")).unwrap(), "/sqpt-out/\n");
    assert!(!out.contains("Add this line") && out.contains("Then run `sqpt check p`"), "{out}");
    // The settings can be read, and there is nothing to check yet. Both messages have an example, and it passes
    let (code, missing) = d.run(&["check", "p"]);
    assert!(code == 2 && missing.contains("no .sqpl or .sqpt files yet"), "{missing}");
    for text in [out, missing] {
        let file = Path::new("p").join("sqls").join("raw").join("orders.sqpl");
        let (_, example) = text.split_once(&format!("in {}:\n", file.display())).expect(&text);
        d.write("p/sqls/raw/orders.sqpl", example.split("The quick start").next().unwrap());
        let (code, out) = d.run(&["check", "p"]);
        assert!(code == 0 && out.contains("1 proven"), "{out}");
    }
    let before = fs::read_to_string(d.0.join("p/sqpt.toml")).unwrap();
    let (code, out) = d.run(&["init", "p"]);
    assert!(code == 2 && out.contains("already exists"), "{out}");
    assert_eq!(fs::read_to_string(d.0.join("p/sqpt.toml")).unwrap(), before);
    // An existing .gitignore is kept
    for (text, complete) in [("*.log\n", false), ("*.log\nsqpt-out\n", true)] {
        d.write("q/.gitignore", text);
        let (code, out) = d.run(&["init", "q"]);
        assert!(code == 0 && out.contains("Add this line") != complete, "{out}");
        assert_eq!(fs::read_to_string(d.0.join("q/.gitignore")).unwrap(), text);
        fs::remove_file(d.0.join("q/sqpt.toml")).unwrap();
    }
    assert_eq!(d.run(&["init", "a", "b"]).0, 2);
    assert_eq!(d.run(&["init", "--nope"]).0, 2);
}

#[test]
fn directories_are_namespaces() {
    let d = project("namespaces");
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        d.files("models"),
        [
            "001_raw__customers.sql",
            "002_dimensions__customers.sql",
            "003_raw__orders.sql",
            "004_facts__orders.sql"
        ]
    );
    let sql = fs::read_to_string(d.0.join("sqpt-out/models/004_facts__orders.sql")).unwrap();
    assert!(
        sql.contains("view facts__orders as\n-- sqpt: sqls/facts/orders.sqpl\nselect") && sql.contains("from raw__orders as orders"),
        "{sql}"
    );
    let test = fs::read_to_string(d.0.join("sqpt-out/tests/source_raw__src_orders__grain.sql")).unwrap();
    assert!(test.contains("-- sqpt: sqls/raw/orders.sqpl\nselect"), "{test}");

    // The whole project is used from any directory inside it, but a part of it cannot be checked alone
    let inner = Dir(d.0.join("sqls/facts"));
    let (code, out) = inner.run(&["build"]);
    assert_eq!(code, 0, "{out}");
    assert!(!inner.0.join("sqpt-out").exists());
    let (code, out) = inner.run(&["check", "orders.sqpl"]);
    assert!(code == 2 && out.contains("is in a project"), "{out}");
    // A project inside a directory that is not a project
    let (code, out) = Dir(d.0.parent().unwrap().into()).run(&["check", "namespaces"]);
    assert_eq!(code, 0, "{out}");
    let outer = Dir::new("namespaces_outer");
    outer.write("a.sqpt", SOURCE);
    outer.write("p/sqpt.toml", "");
    let (code, out) = outer.run(&["check"]);
    assert!(code == 2 && out.contains("separate project"), "{out}");
}

#[test]
fn names_in_projects() {
    let d = project("project_names");
    for (path, text, want) in [
        (
            "facts/x",
            "model x grain order_id as select order_id from ../orders;",
            "the same name exists in another directory: `/facts/orders`, `/raw/orders`",
        ),
        (
            "facts/x",
            "model x grain order_id as select order_id from ../../orders;",
            "above the top directory",
        ),
        (
            "facts/x",
            "model x grain order_id as select order_id from raw/orders;",
            "a path starts with",
        ),
        (
            "facts/x",
            "model orders grain order_id as select order_id from ../raw/orders;",
            "`/facts/orders` is declared twice",
        ),
        (
            "x",
            "model facts__orders grain order_id as select order_id from ./raw/orders;",
            "would both be named `facts__orders`",
        ),
        (
            "facts/x",
            "model x grain order_id as with orders grain order_id as (select order_id from ../raw/orders) select order_id from orders;",
            "CTE `orders`",
        ),
        // In the SQL, this CTE would hide the view of another model
        (
            "x",
            "model x grain order_id as with facts__orders grain order_id as (select order_id from /raw/orders) select order_id from facts__orders;",
            "CTE `facts__orders`",
        ),
        (
            "facts/x",
            "model x grain order_id as select o.order_id from orders join ../raw/orders as o on o.order_id = orders.order_id join ../raw/orders on true;",
            "`orders` is used twice",
        ),
        (
            "facts/my-dir/x",
            "model x grain order_id as select order_id from /raw/orders;",
            "directory name `my-dir`",
        ),
        (
            "facts/x",
            "model x grain order_id as select order_id from y; model y grain order_id as select order_id from ../facts/x;",
            "circular reference: /facts/x → /facts/y → /facts/x",
        ),
    ] {
        let path = format!("sqls/{path}.sqpt");
        d.write(&path, text);
        let (code, out) = d.run(&["check"]);
        assert!(code == 2 && out.contains(want), "{text}\n{want}\n{out}");
        fs::remove_file(d.0.join(path)).unwrap();
    }
    // A CTE can have the name of something in another directory. Functions are found from the file that contains them
    d.write(
        "sqls/facts/deep/x.sqpt",
        "model x grain order_id as with orders grain order_id as (select order_id, /functions/f(amount) as a from ../orders)
         select order_id, a from orders;",
    );
    d.write(
        "sqls/functions/f.sqpt",
        "function f(x int) returns int as g(x) + 1; function g(x int) returns int as x * 2;",
    );
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    let plain = Dir::new("project_names_plain");
    plain.write("a.sqpt", "model x grain id as select id from ../a/b;");
    let (code, out) = plain.run(&["check"]);
    assert!(code == 2 && out.contains("only in a project"), "{out}");
}

#[test]
fn materialization_of_directories() {
    let d = project("materialization");
    let model = |name: &str| format!("model {name} grain order_id as select order_id from /raw/orders;");
    d.write("sqls/facts/daily/a.sqpt", &model("a"));
    d.write("sqls/facts/daily/recent/b.sqpt", &model("b"));
    d.write("sqls/facts/daily/c.sqpt", &model("c materialization table"));
    d.write("sqls/facts_old/d.sqpt", &model("d"));
    let tables = |settings: &str| {
        d.write("sqpt.toml", settings);
        let (code, out) = d.run(&["build"]);
        assert_eq!(code, 0, "{out}");
        let sql = |f: &String| fs::read_to_string(d.0.join("sqpt-out/models").join(f)).unwrap();
        let files = d.files("models").into_iter().filter(|f| sql(f).contains("create or replace table"));
        let mut names: Vec<_> = files.map(|f| f[4..].trim_end_matches(".sql").to_string()).collect();
        names.sort();
        names.join(" ")
    };
    assert_eq!(tables(""), "facts__daily__c");
    assert_eq!(
        tables("[materialization]\n\"facts\" = \"table\""),
        "facts__daily__a facts__daily__c facts__daily__recent__b facts__orders"
    );
    // The deepest directory decides, whatever the order of the lines
    assert_eq!(
        tables("[materialization]\n\"facts/daily\" = \"view\"\n\"/facts/\" = \"table\""),
        "facts__daily__c facts__orders"
    );
    assert_eq!(
        tables("[materialization]\n\".\" = \"table\"\n\"facts\" = \"view\"\n\"facts/daily/recent\" = \"table\""),
        "dimensions__customers facts__daily__c facts__daily__recent__b facts_old__d raw__customers raw__orders"
    );
    // The model decides over all settings, and `check` shows it
    d.write("sqls/facts/daily/a.sqpt", &model("a materialization view"));
    assert_eq!(
        tables("[materialization]\n\".\" = \"table\""),
        "dimensions__customers facts__daily__c facts__daily__recent__b facts__orders facts_old__d raw__customers raw__orders"
    );
    let (_, out) = d.run(&["check"]);
    for want in [
        "/facts/daily/a (view, set in the model)",
        "/facts/daily/c (table, set in the model)",
        "/facts/orders (table)",
    ] {
        assert!(out.contains(&format!("model {want}\n")), "{out}");
    }
    for (settings, want) in [
        ("[materialization]\n\"fact\" = \"table\"", "no directory `fact` in `sqls`"),
        ("[materialization]\n\"facts\" = \"tabel\"", "but found \"tabel\""),
        ("[materialization]\n\"facts\" = true", "expected \"view\" or \"table\""),
        ("[materialization]\n\"facts\" = \"table\"\n\"facts/\" = \"view\"", "is set twice"),
        ("[materialisation]\n\"facts\" = \"table\"", "no setting `materialisation`"),
        ("sqls = \"../x\"", "inside the project"),
        ("sqls = \"nope\"", "no directory `nope`"),
        ("sqls = ", "sqpt.toml:1:"),
    ] {
        d.write("sqpt.toml", settings);
        let (code, out) = d.run(&["build"]);
        assert!(
            code == 2 && out.contains(want) && out.contains("--> sqpt.toml:"),
            "{settings}\n{out}"
        );
        assert!(d.files("models").is_empty(), "old SQL must not remain");
    }
}

#[test]
fn output_settings_of_projects() {
    let d = project("output_settings");
    let build = |settings: &str, args: &[&str]| {
        d.write("sqpt.toml", settings);
        let (code, out) = d.run(&[&["build"], args].concat());
        let sql = fs::read_to_string(d.0.join("sqpt-out/models/003_raw__orders.sql")).unwrap_or_default();
        (code, out, sql)
    };
    let all = "dialect = \"bigquery\"\nschema = \"marts\"\n[env.dev]\nschema = \"dev\"";
    let mut queries = vec![];
    for (args, schema) in [(&[][..], "marts"), (&["--env", "dev"], "dev"), (&["--schema", "mine"], "mine")] {
        let (code, out, sql) = build(all, args);
        assert_eq!(code, 0, "{out}");
        assert!(sql.contains(&format!("view {schema}.raw__orders as")), "{sql}");
        assert!(out.contains(&format!("in the schema {schema}\n")), "{out}");
        queries.push(sql.replace(&format!("{schema}.raw__orders"), "NAME"));
    }
    // Only the name of the output differs
    assert!(queries.iter().all(|q| *q == queries[0]), "{queries:?}");
    let (code, out, sql) = build(all, &["--dialect", "postgres"]);
    assert!(code == 0 && !out.contains("bigquery") && sql.contains("marts."), "{out}");

    let sources = format!("{all}\n[env.dev.source_schemas]\n\"SHOP\" = \"dev-project.shop\"");
    for (args, schema, table) in [
        (&[][..], "marts", "shop.orders"),
        (&["--env", "dev"], "dev", "`dev-project`.shop.orders"),
        (&["--env", "dev", "--schema", "mine"], "mine", "`dev-project`.shop.orders"),
    ] {
        let (code, out, sql) = build(&sources, args);
        assert_eq!(code, 0, "{out}");
        assert!(sql.contains(&format!("from {table} as src_orders")), "{sql}");
        queries.push(sql.replace(&format!("{schema}.raw__orders"), "NAME").replace(table, "shop.orders"));
        let test = fs::read_to_string(d.0.join("sqpt-out/tests/source_raw__src_orders__grain.sql")).unwrap();
        assert!(test.contains(&format!("from {table} ")), "{test}");
    }
    assert!(queries.iter().all(|q| *q == queries[0]), "{queries:?}");

    let only_dev = "[env.dev]\nschema = \"dev\"";
    for (settings, args, want) in [
        (only_dev, &[][..], "choose an environment with --env (dev)"),
        (only_dev, &["--env", "prod"], "Available environments: dev"),
        (
            "[env.dev.source_schemas]\nraw = \"r\"",
            &["--env", "dev"],
            "a section with its schema",
        ),
        (
            "[env.dev]\nschema = \"dev\"\nsource_schemas = 1",
            &[],
            "`source_schemas` as a section",
        ),
        // A misspelling is found even if the environment is not used
        (
            "schema = \"m\"\n[env.dev]\nschema = \"dev\"\nsource_schemas = { shpo = \"r\" }",
            &[],
            "has `shpo`, but no source reads that schema. Schemas in use: shop",
        ),
        ("", &["--env", "dev"], "there are no environments"),
        ("dialect = \"oracle\"", &[], "no dialect `oracle`"),
        ("schema = \"a b\"", &[], "cannot be used as a schema name"),
        (
            "[env.dev]\ndialect = \"duckdb\"",
            &["--env", "dev"],
            "can only set `schema` and `source_schemas`, not `dialect`",
        ),
        ("[env.dev]", &["--env", "dev"], "a section with its schema"),
        ("env = 1", &[], "a section with its schema"),
    ] {
        let (code, out, _) = build(settings, args);
        assert!(code == 2 && out.contains(want), "{settings} {args:?}\n{out}");
    }
    // A model at the top would replace the table that the source reads in this environment
    d.write("sqls/top.sqpt", "model orders grain order_id as select order_id from ./raw/orders;");
    let same = format!("{only_dev}\nsource_schemas = {{ shop = \"dev\" }}");
    let (code, out, _) = build(&same, &["--env", "dev"]);
    assert!(code == 2 && out.contains("the same name as the table of source"), "{out}");
    // `check` and `show` do not create anything, so they need no environment
    d.write("sqpt.toml", only_dev);
    assert_eq!(d.run(&["check"]).0, 0);
    d.write("sqpt.toml", all);
    let (code, out) = d.run(&["run", "--database", "x"]);
    assert!(code == 2 && out.contains("do not support bigquery"), "{out}");
    let plain = Dir::new("output_settings_plain");
    plain.write("a.sqpt", SOURCE);
    let (code, out) = plain.run(&["build", "--env", "dev"]);
    assert!(code == 2 && out.contains("needs a project"), "{out}");
}

#[test]
fn casts_that_could_fail() {
    let d = Dir::new("casts");
    let source = |check: &str| format!("source s from raw.s (id int not null, n text not null{check}, k text) grain id;\n");
    let model = "model m grain id as\nselect id, cast(n as int) as n from s;";
    d.write("a.sqpt", &(source("") + model));
    for args in [&["check"][..], &["build"], &["check", "--dialect", "all"]] {
        let (code, out) = d.run(args);
        assert_eq!(code, 1, "{out}");
        for want in [
            "cannot prove that `cast(s.n as int)` in column `n` of `m` never fails",
            "a.sqpt:3:12",
            "reason: `s.n` can be a text that is not int",
            "add `check (try_cast(n as int) is not null)` to the column in source `s`",
            "write `try_cast`",
        ] {
            assert!(out.contains(want), "{want}\n{out}");
        }
    }
    assert!(!d.0.join("sqpt-out/models").exists());
    // Doing what the message says works
    d.write("a.sqpt", &(source(" check (try_cast(n as int) is not null)") + model));
    assert_eq!(d.run(&["build"]).0, 0);
    d.write("a.sqpt", &(source("") + &model.replace("cast(n", "try_cast(n")));
    assert_eq!(d.run(&["build"]).0, 0);
    // A column that can be NULL, and a column with known values
    d.write("a.sqpt", &(source("") + &model.replace("cast(n", "cast(k")));
    let out = d.run(&["check"]).1;
    assert!(out.contains("add `check (k is null or try_cast(k as int) is not null)`"), "{out}");
    d.write("a.sqpt", &(source(" check (n in ('1', 'x'))") + model));
    let out = d.run(&["check"]).1;
    assert!(out.contains("reason: `s.n` can be 'x'"), "{out}");
}

#[test]
fn help_and_version() {
    let d = Dir::new("help");
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(args)
            .current_dir(&d.0)
            .output()
            .unwrap();
        let text = |b| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    };
    let version = format!("sqpt {}\n", env!("CARGO_PKG_VERSION"));
    for args in [&["--version"][..], &["-V"], &["check", "--version"]] {
        assert_eq!(run(args), (0, version.clone(), String::new()), "{args:?}");
    }
    let (code, short, err) = run(&["--help"]);
    assert!(code == 0 && err.is_empty() && short.lines().count() < 25, "{short}");
    assert_eq!((run(&["-h"]).1, run(&["help"]).1), (short.clone(), short.clone()));
    for c in ["init", "check", "build", "docs", "run", "show", "lsp"] {
        assert!(short.contains(&format!("\n  {c} ")), "{c}: {short}");
        let (code, out, err) = run(&[c, "--help"]);
        assert!(
            code == 0 && err.is_empty() && out.contains(&format!("Usage: sqpt {c}")),
            "{c}: {out}{err}"
        );
        assert_eq!((run(&[c, "-h"]).1, run(&["help", c]).1), (out.clone(), out.clone()));
        // The help lists exactly the options that the command accepts
        if !["init", "lsp"].contains(&c) {
            for o in [
                "--database",
                "--dialect",
                "--schema",
                "--env",
                "--strict",
                "--verify",
                "--combine-checks",
                "--out",
                "--title",
                "--open",
            ] {
                let accepted = !run(&[c, o, "x"]).2.contains("has no option");
                assert_eq!(out.contains(&format!("\n  {o}")), accepted, "{c} {o}");
            }
        }
    }
    // Asking for help changes nothing
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 0);
    let (code, out, err) = run(&["chek"]);
    assert!(code == 2 && out.is_empty() && err.contains("no command `chek`"), "{err}");
    let (code, _, err) = run(&["check", "--nope"]);
    assert!(code == 2 && err.contains("sqpt check --help"), "{err}");
    assert_eq!(run(&[]).0, 2);
}

#[test]
fn not_in_with_null_writes_nothing() {
    let d = Dir::new("not_in");
    let sources = "source a from raw.a (id int not null, k int) grain id; source b from raw.b (x int) grain unknown;";
    d.write(
        "a.sqpt",
        &format!("{sources} model m grain id as select id from a where k not in (select x from b);"),
    );
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 1, "{out}");
    assert!(d.files("models").is_empty());
    for want in [
        "`b.x` can be NULL, and with one NULL, `not in` removes all rows",
        "`a.k` can be NULL, and `not in` removes those rows",
        "`not exists (select 1 from b where a.k = b.x)`",
    ] {
        assert!(out.contains(want), "{out}");
    }
    let fixed = "where k is not null and k not in (select x from b where x is not null)";
    d.write("a.sqpt", &format!("{sources} model m grain id as select id from a {fixed};"));
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn ties_in_qualify_are_a_warning() {
    let d = Dir::new("qualify_ties");
    d.write(
        "a.sqpt",
        "source a from raw.a (id int not null, k int) grain id;
        model m grain k as select k, id from a qualify row_number() over (partition by k order by k) = 1;",
    );
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("the order of QUALIFY in `m` can have ties"), "{out}");
}

/// A `tested` contract that could be proven gets a note, which changes nothing else
#[test]
fn tested_contracts_that_need_no_test() {
    let d = Dir::new("needs_no_test");
    let source = "source o from raw.o (id int not null, a int not null check (a > 0), b int not null, t text not null) grain id;\n";
    let check = |model: &str, args: &[&str]| {
        d.write("a.sqpt", &format!("{source}{model}"));
        d.run(args)
    };
    let (code, out) = check(
        "model m grain id tested a > 0 because 'x' tested b > 0 because 'y' tested a = 1 implies a > 0 because 'z' as select id, a, b from o;",
        &["check", "--dialect", "all"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("note: contract `tested a > 0 because 'x'` can be proven, so it needs no test"),
        "{out}"
    );
    assert!(
        out.contains("= write `ensures a > 0` instead") && out.contains("= write `ensures a = 1 implies a > 0` instead"),
        "{out}"
    );
    assert!(!out.contains("write `ensures b") && !out.contains("warning"), "{out}");
    assert!(out.contains("1 proven (25%), 0 conditional, 3 tested"), "{out}");
    // Only commands that list the contracts show it
    assert!(!d.run(&["docs"]).1.contains("needs no test"));

    // What it suggests works, also for a grain and for a proof that relies on another test
    let (_, out) = check("model m grain id tested because 'x' as select id from o;", &["check"]);
    assert!(out.contains("= write `grain id` instead"), "{out}");
    let two = |last: &str| {
        format!(
            "model m grain id tested b > 0 because 'y' as select id, b from o; model n grain id {last} as select id, b + 1 as c from m;"
        )
    };
    let (_, out) = check(&two("tested c > 1 because 'x'"), &["check"]);
    assert!(
        out.contains("= write `ensures c > 1` instead\n  = the proof relies on m: tested b > 0 because 'y'"),
        "{out}"
    );
    let (code, out) = check(&two("ensures c > 1"), &["check"]);
    assert!(
        code == 0 && out.contains("• conditional  ensures c > 1") && !out.contains("needs no test"),
        "{out}"
    );

    // With several dialects, it must be true on all of them. Some round this product to 0
    let source = "source p from raw.p (id int not null, x decimal not null check (x >= 0.0000001)) grain id;";
    let product = |claim: &str| format!("{source} model q grain id tested {claim} because 'x' as select id, x * x as y from p;");
    assert!(check(&product("y > 0"), &["check"]).1.contains("needs no test"));
    assert!(
        !check(&product("y > 0"), &["check", "--dialect", "snowflake"])
            .1
            .contains("needs no test")
    );
    assert!(!check(&product("y > 0"), &["check", "--dialect", "all"]).1.contains("needs no test"));
    assert!(
        check(&product("y >= 0"), &["check", "--dialect", "all"])
            .1
            .contains("needs no test")
    );
}

#[test]
fn files_can_have_either_extension() {
    let model = "model m grain id as select id from orders;";
    let d = Dir::new("either_extension");
    d.write("a.sqpt", SOURCE);
    d.write("b.sqpl", model);
    // Not the extension of a source file
    d.write("c.sqplx", "not SQPL");
    for args in [&["check"][..], &["check", "a.sqpt", "b.sqpl"]] {
        let (code, out) = d.run(args);
        assert!(code == 0 && out.contains("✓ proven       grain id"), "{out}");
    }
    // The same name in files with both extensions is an error, as in any two files
    d.write("b.sqpt", model);
    let (code, out) = d.run(&["check"]);
    assert!(code == 2 && out.contains("b.sqpt") && out.contains("`m`"), "{out}");

    let p = Dir::new("either_extension_project");
    p.write("sqpt.toml", "");
    p.write("sqls/raw/orders.sqpl", SOURCE);
    p.write("sqls/facts/m.sqpt", &model.replace("from orders", "from ../raw/orders"));
    let (code, out) = p.run(&["check"]);
    assert!(code == 0 && out.contains("model /facts/m"), "{out}");
    assert!(p.run(&["check", "--help"]).1.contains("a .sqpl or .sqpt file or a directory"));
}

#[test]
fn a_project_can_choose_the_extension() {
    let d = Dir::new("choose_extension");
    d.write("sqls/theirs.sqpl", "name: another tool");
    d.write("sqpt.toml", "extension = \"sqpt\"");
    let (code, out) = d.run(&["check"]);
    assert!(
        code == 2 && out.contains("no .sqpt files yet") && out.contains("orders.sqpt:"),
        "{out}"
    );
    d.write("sqls/m.sqpt", &format!("{SOURCE}model m grain id as select id from orders;"));
    let (code, out) = d.run(&["check"]);
    assert!(code == 0 && out.contains("✓ proven       grain id"), "{out}");
    // Without the setting, both are read
    d.write("sqpt.toml", "");
    let (code, out) = d.run(&["check"]);
    assert!(code == 2 && out.contains("theirs.sqpl:1:5"), "{out}");
    for wrong in ["\"sql\"", "\".sqpt\"", "1"] {
        d.write("sqpt.toml", &format!("extension = {wrong}"));
        let (code, out) = d.run(&["check"]);
        assert!(code == 2 && out.contains("expected \"sqpl\" or \"sqpt\""), "{out}");
    }
}

#[test]
fn says_where_it_found_no_files() {
    let d = Dir::new("nothing_found");
    for name in ["a", "b"] {
        fs::create_dir(d.0.join(name)).unwrap();
    }
    let full = |name: &str| d.0.join(name).display().to_string();
    let (code, out) = d.run(&["check", "a", "b"]);
    let wanted = format!("no .sqpl or .sqpt files found in {}, {}\n", full("a"), full("b"));
    assert!(code == 2 && out.contains(&wanted), "{out}");
    let (code, out) = d.run(&["check"]);
    assert!(code == 2 && out.contains(&format!("files found in {}\n", d.0.display())), "{out}");
}
