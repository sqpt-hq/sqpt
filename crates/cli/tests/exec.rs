//! Tests of `run` and `show` on DuckDB. They need the `duckdb` command
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

include!("casts.rs.inc");

const SOURCE: &str = "source orders from raw.orders (id int not null, amount int check (amount >= 0), note text) grain id;\n";
const DATA: &str = "create schema raw; create table raw.orders (id int, amount int, note text);
    insert into raw.orders values (1, 10, 'a'), (2, 20, 'b''c'), (3, null, null);";

struct Db(PathBuf);

impl Db {
    fn new(name: &str) -> Db {
        let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("exec_{name}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let db = Db(d);
        db.sql(DATA);
        db
    }
    /// Runs SQL without sqpt and returns the result
    fn sql(&self, sql: &str) -> String {
        let o = Command::new("duckdb")
            .env("DUCKDB_AGENT_MODE", "0")
            .args(["-no-init", "-batch", "-bail", "-csv", "-noheader", "t.db", sql])
            .current_dir(&self.0)
            .output()
            .expect("the duckdb command is required");
        assert!(o.status.success(), "{sql}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().replace("\r\n", "\n")
    }
    fn views(&self) -> String {
        self.sql("select schema_name || '.' || view_name from duckdb_views() where not internal order by 1")
    }
    fn write(&self, body: &str) {
        fs::write(self.0.join("a.sqpt"), format!("{SOURCE}{body}")).unwrap();
    }
    fn sqpt(&self, args: &[&str]) -> (i32, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        let text = String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap();
        (o.status.code().unwrap(), text)
    }
    fn run(&self) -> (i32, String) {
        self.sqpt(&["run", "--database", "t.db"])
    }
}

const MODELS: &str = "model big grain id as select id, amount from orders where amount > 10;
    model n grain id ensures twice >= 20 as with x grain id as (select id, amount from big) select id, amount * 2 as twice from x;";

#[test]
fn run_creates_views_and_can_be_repeated() {
    let db = Db::new("run");
    db.write(MODELS);
    for _ in 0..2 {
        let (code, out) = db.run();
        assert_eq!(code, 0, "{out}");
        assert_eq!(db.views(), "main.big\nmain.n");
        assert_eq!(db.sql("from n"), "2,40");
    }
    db.sql("create schema marts");
    let (code, out) = db.sqpt(&["run", "--database", "t.db", "--schema", "marts"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.sql("from marts.n"), "2,40");
}

#[test]
fn broken_sources_stop_before_any_change() {
    for (change, want) in [
        ("insert into raw.orders values (1, 5, 'x')", "grain id"),
        ("insert into raw.orders values (null, 5, 'x')", "id not null"),
        ("insert into raw.orders values (9, -5, 'x')", "check (amount >= 0)"),
        // If a type is wrong, it does not get to the comparison
        ("alter table raw.orders alter amount type text", "amount int"),
    ] {
        let db = Db::new("broken");
        db.write("model m grain id as select id from orders;");
        assert_eq!(db.run().0, 0);
        db.sql(change);
        db.write(MODELS);
        for args in [
            &["run", "--database", "t.db"][..],
            &["show", "--database", "t.db", "n"],
            &["run", "--database", "t.db", "--combine-checks"],
            &["show", "--database", "t.db", "--combine-checks", "n"],
        ] {
            let (code, out) = db.sqpt(args);
            assert_eq!(code, 1, "{out}");
            assert!(out.contains(&format!(": `{want}`")), "{want}\n{out}");
        }
        assert_eq!(db.views(), "main.m");
    }
}

#[test]
fn failed_tested_contracts_undo_the_views() {
    let db = Db::new("tested");
    let model = |min: i32| {
        format!("model m grain id tested amount >= {min} because 'reason' as select id, amount from orders where amount is not null;")
    };
    db.write(&model(10));
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    let before = db.sql("select sql from duckdb_views() where view_name = 'm'");
    db.write(&(model(11) + "model extra grain id as select id from orders;"));
    let (code, out) = db.run();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("does not satisfy") && out.contains("the database was not changed"),
        "{out}"
    );
    assert_eq!(db.views(), "main.m");
    assert_eq!(db.sql("select sql from duckdb_views() where view_name = 'm'"), before);
}

#[test]
fn verify_checks_proven_contracts() {
    let db = Db::new("verify");
    let verify = || db.sqpt(&["run", "--database", "t.db", "--verify"]);
    db.write(MODELS);
    let (code, out) = verify();
    assert_eq!(code, 0, "{out}");
    // Three grains, including the one of the CTE, and one ensures
    assert!(out.contains("proven contracts that also hold on the real data: 4"), "{out}");
    // Each view with its time, and the total
    let timed = |start: &str| out.lines().any(|l| l.starts_with(start) && l.ends_with(" s"));
    assert!(timed("  view "), "{out}");
    assert!(timed("saved the changes. Total time: "), "{out}");
    assert!(!db.run().1.contains("also hold"));

    // The data changes once the model exists, so a proven contract does not hold
    db.sql("drop view n; drop view big; create view raw.v as select case when exists (from duckdb_views() where view_name = 'm') then -1 else 1 end as id");
    let write = |claims: &str| {
        let text =
            format!("source v from raw.v (id int not null check (id >= 0)) grain id; model m grain id {claims} as select id from v;");
        fs::write(db.0.join("a.sqpt"), text).unwrap();
    };
    write("ensures id >= 0");
    let (code, out) = verify();
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("does not satisfy the proven contract `ensures id >= 0`"), "{out}");
    assert!(
        out.contains("a proven contract should always hold") && out.contains("the database was not changed"),
        "{out}"
    );
    assert_eq!(db.views(), "raw.v");
    // If a tested contract fails, the proven ones that may rely on it are not blamed
    write("tested id >= 0 because 'reason' ensures id >= 0");
    let (code, out) = verify();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("does not satisfy the contract `tested id >= 0") && !out.contains("proven contract"),
        "{out}"
    );
    let (code, out) = db.sqpt(&["show", "--database", "t.db", "--verify", "m"]);
    assert_eq!(code, 2, "{out}");
}

#[test]
fn references_are_checked_on_the_real_data() {
    let db = Db::new("references");
    db.sql("create table raw.dim (id int); insert into raw.dim values (1); create table raw.fact (id int, k int); insert into raw.fact values (1, 1), (2, null)");
    fs::write(
        db.0.join("a.sqpt"),
        "source dim from raw.dim (id int not null) grain id; source fact from raw.fact (id int not null, k int references dim) grain id;
         model m grain id ensures k references dim as select id, k from fact;",
    )
    .unwrap();
    // NULL is allowed
    let (code, out) = db.sqpt(&["run", "--database", "t.db", "--verify"]);
    assert_eq!(code, 0, "{out}");
    db.sql("insert into raw.fact values (3, 7)");
    let (code, out) = db.run();
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("`k references dim (id)`") && out.contains("  3  | 7"), "{out}");
}

/// The line without the time at its end, which differs on each run
fn any_time(line: &str) -> String {
    match line.trim_end_matches(')').strip_suffix(" s") {
        Some(start) => start.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_string(),
        None => line.to_string(),
    }
}

#[test]
fn combined_checks_find_the_same_violations() {
    let db = Db::new("combined");
    db.sql("create table raw.t (id int, a int, b int); insert into raw.t values (1, 1, 1), (2, null, -1), (3, null, 0)");
    fs::write(
        db.0.join("a.sqpt"),
        "source t from raw.t (id int not null, a int not null, b int check (b >= 0)) grain id; model m grain id as select id from t;",
    )
    .unwrap();
    let run = |more: &[&str]| {
        let (code, out) = db.sqpt(&[&["run", "--database", "t.db"], more].concat());
        (code, out.lines().map(any_time).collect::<Vec<_>>().join("\n"))
    };
    let (code, separate) = run(&[]);
    assert_eq!(code, 1, "{separate}");
    assert!(
        separate.contains("`a not null`") && separate.contains("`check (b >= 0)`"),
        "{separate}"
    );
    assert!(!separate.contains("`id not null`"), "{separate}");
    // The messages, including the example rows, are the same
    assert_eq!(run(&["--combine-checks"]), (code, separate));
    db.sql("delete from raw.t where a is null");
    let (code, separate) = run(&[]);
    assert_eq!(code, 0, "{separate}");
    assert_eq!(run(&["--combine-checks"]), (code, separate));
}

#[test]
fn other_objects_are_not_replaced() {
    let db = Db::new("others");
    db.write(MODELS);
    db.sql("create view N as select 'mine' as x");
    let (code, out) = db.run();
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("it is not replaced"), "{out}");
    assert_eq!(db.sql("from n"), "mine");
    db.sql("drop view n; create table n as select 'table' as x");
    assert_eq!(db.run().0, 2);
    assert_eq!((db.sql("from n").as_str(), db.views().as_str()), ("table", ""));

    // A view would be created in the place of the table of a source
    db.sql("create view orders as from raw.orders");
    let text = "source o from orders (id int) grain id; model orders grain id as select id from o;";
    fs::write(db.0.join("a.sqpt"), text).unwrap();
    let (code, out) = db.run();
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("the same name"), "{out}");
    assert_eq!(db.sql("select count(*) from orders"), "3");
}

#[test]
fn show_prints_rows_without_writing() {
    let db = Db::new("show");
    db.write(&format!(
        "{MODELS} model notes grain id as select id, note from orders; model none grain id as select id from orders where id > 5;"
    ));
    // Even if an old view with the same name exists, the model is calculated from the files
    db.sql("create view big as select 7 as id, 700 as amount");
    let show = |m: &str| db.sqpt(&["show", "--database", "t.db", m]);
    let (code, out) = show("n");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("  id | twice\n  ---+------\n  2  | 40\n"), "{out}");
    assert!(!out.contains("proven"), "{out}");
    let (_, out) = show("notes");
    assert!(out.contains("b'c") && out.contains("NULL"), "{out}");
    assert!(show("none").1.contains("(0 rows)"));
    assert_eq!(db.views(), "main.big");

    db.sql("insert into raw.orders select i, 50, 'a\nb' from range(10, 40) t(i)");
    let (_, out) = show("notes");
    assert!(out.contains("only the first 20 rows"), "{out}");
    let (code, out) = show("x");
    assert_eq!(code, 2);
    assert!(out.contains("big, n, notes, none"), "{out}");
}

#[test]
fn errors() {
    let db = Db::new("errors");
    db.write(MODELS);
    for (args, want) in [
        (&["run"][..], "--database"),
        (&["run", "--database"], "--database needs a file"),
        (&["run", "--database", "typo.db"], "typo.db does not exist"),
        (&["run", "--database", "a.sqpt"], "error: "),
        (&["run", "--database", "t.db", "--schema", "nope"], "nope"),
        (&["run", "--database", "t.db", "--dialect", "bigquery"], "only duckdb and postgres"),
        (&["run", "--database", "postgresql://u:secret@h/d"], "add `--dialect postgres`"),
        (&["run", "--database", "t.db", "--dialect", "all"], "only with check"),
        (&["show", "--database", "t.db"], "the name of a model"),
        (&["show", "--database", "t.db", "--schema", "x", "n"], "--schema"),
        (&["build", "--database", "t.db"], "--database"),
    ] {
        let (code, out) = db.sqpt(args);
        assert_eq!(code, 2, "{args:?}\n{out}");
        assert!(out.contains(want), "{args:?}\n{out}");
        assert!(!out.contains("secret"), "{out}");
    }
    assert!(!db.0.join("typo.db").exists());
    // The table does not exist
    db.sql("drop table raw.orders");
    let (code, out) = db.run();
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("cannot check") && out.contains("orders"), "{out}");
    // If a contract is unproven, the database is not opened
    db.write("model m grain amount as select id, amount from orders;");
    let (code, out) = db.sqpt(&["run", "--database", "typo.db"]);
    assert_eq!(code, 1, "{out}");
    // The command does not exist
    db.write(MODELS);
    for (dialect, command) in [("duckdb", "duckdb"), ("postgres", "psql")] {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(["run", "--database", "t.db", "--dialect", dialect])
            .current_dir(&db.0)
            .env("PATH", "")
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&o.stderr).contains(&format!("cannot find the `{command}` command")));
    }
    assert_eq!(db.views(), "");
}

#[test]
fn materialized_models_become_tables() {
    let db = Db::new("materialized");
    let write = |a: &str, b: &str| {
        db.write(
            &MODELS
                .replace("model big", &format!("model big{a}"))
                .replace("model n", &format!("model n{b}")),
        )
    };
    let tables = || db.sql("select table_name from duckdb_tables() where schema_name = 'main' order by 1");
    write(" materialization table", "");
    for _ in 0..2 {
        let (code, out) = db.run();
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("table big") && out.contains("view n"), "{out}");
        assert_eq!((tables().as_str(), db.views().as_str()), ("big", "main.n"));
        assert_eq!(db.sql("from n"), "2,40");
    }
    // The saved result does not change until the next run. show calculates from the current data
    db.sql("insert into raw.orders values (4, 30, 'd')");
    assert_eq!(db.sql("select count(*) from n"), "1");
    assert!(db.sqpt(&["show", "--database", "t.db", "n"]).1.contains("| 60"));
    assert_eq!(db.sql("select count(*) from big"), "1");
    assert_eq!(db.run().0, 0);
    assert_eq!(db.sql("select count(*) from n"), "2");
    // Switching between a view and a table replaces what sqpt created
    write("", " materialization table");
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    assert_eq!((tables().as_str(), db.views().as_str()), ("n", "main.big"));
    // After a failure, a view is still a view and a table is still a table
    db.sql("insert into raw.orders values (5, -1, 'e')");
    write(" materialization table", "");
    assert_eq!(db.run().0, 1);
    assert_eq!((tables().as_str(), db.views().as_str()), ("n", "main.big"));
    // What sqpt did not create is never touched, whether a view or a table
    db.sql("delete from raw.orders where id = 5; drop view big; create table big as select 'mine' as x");
    let (code, out) = db.run();
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("table big already exists"), "{out}");
    assert_eq!((db.sql("from big").as_str(), tables().as_str()), ("mine", "big\nn"));
}

/// Runs the commands in docs/quickstart.md and checks that the output shown there is right
#[cfg(unix)]
#[test]
fn quickstart_works_as_written() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("exec_quickstart");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_sqpt")).parent().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let doc = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/quickstart.md")).unwrap();
    let (mut output, mut checked) = (String::new(), 0);
    // The text between the fences is in the odd positions
    for block in doc.split("```").skip(1).step_by(2) {
        let (kind, body) = block.split_once('\n').unwrap();
        if kind == "sh" {
            let o = Command::new("sh")
                .args(["-c", body])
                .current_dir(&dir)
                .env("PATH", &path)
                .env("DUCKDB_AGENT_MODE", "0")
                .output()
                .unwrap();
            output = String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap();
            // Only sqpt may fail, with the exit code for a violated contract or declaration
            let code = o.status.code().unwrap();
            assert!(code == 0 || (code == 1 && body.contains("sqpt run")), "{body}\n{output}");
            continue;
        }
        assert_eq!(kind, "text");
        // The order of rows is not fixed, so compare line by line
        for line in body.lines().filter(|l| !l.is_empty() && *l != "...") {
            assert!(
                output.lines().any(|l| any_time(l) == any_time(line)),
                "not in the output: {line}\n{output}"
            );
        }
        checked += 1;
    }
    assert_eq!(checked, 5);
}

#[test]
fn projects() {
    let db = Db::new("project");
    for (path, text) in [
        ("sqpt.toml", "[materialization]\n\"facts\" = \"table\""),
        ("sqls/sources/a.sqpt", SOURCE),
        (
            "sqls/facts/a.sqpt",
            "model orders grain id tested amount > 0 because 'x' as select id, amount from ../sources/orders where amount > 0;",
        ),
        ("sqls/b.sqpt", "model orders grain id as select id from ./facts/orders;"),
    ] {
        let path = db.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    for args in [
        &["run", "--database", "t.db"][..],
        &["run", "--database", "t.db", "--verify", "--combine-checks"],
    ] {
        let (code, out) = db.sqpt(args);
        assert_eq!(code, 0, "{out}");
    }
    assert_eq!(db.views(), "main.orders");
    assert_eq!(db.sql("from facts__orders order by id"), "1,10\n2,20");
    for name in ["facts/orders", "/facts/orders", "facts__orders"] {
        let (code, out) = db.sqpt(&["show", "--database", "t.db", name]);
        assert!(code == 0 && out.contains("| 20"), "{out}");
    }
    db.sql("create schema dev");
    fs::write(db.0.join("sqpt.toml"), "[env.dev]\nschema = \"dev\"").unwrap();
    let (code, out) = db.sqpt(&["run", "--database", "t.db", "--env", "dev"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.views(), "dev.facts__orders\ndev.orders\nmain.orders");
    // Sources read the tables of the environment, and their declarations are checked there
    db.sql("create schema raw_dev; create table raw_dev.orders as select 7 as id, 70 as amount, 'x' as note");
    let settings = "[env.dev]\nschema = \"dev\"\n[env.dev.source_schemas]\nraw = \"raw_dev\"";
    fs::write(db.0.join("sqpt.toml"), settings).unwrap();
    let (code, out) = db.sqpt(&["run", "--database", "t.db", "--env", "dev"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.sql("select id from dev.facts__orders"), "7");
    for (args, want) in [(&["--env", "dev"][..], "| 70"), (&[], "| 20")] {
        let (code, out) = db.sqpt(&[&["show", "--database", "t.db", "facts/orders"], args].concat());
        assert!(code == 0 && out.contains(want), "{out}");
    }
    db.sql("insert into raw_dev.orders values (7, 1, 'y')");
    let (code, out) = db.sqpt(&["run", "--database", "t.db", "--env", "dev"]);
    assert!(code == 1 && out.contains("`grain id`"), "{out}");
}

/// DuckDB itself accepts more texts, such as `' 12 '`
#[test]
fn casts_accept_the_same_texts_everywhere() {
    let db = Db::new("casts");
    db.sql(&cast_tables("raw"));
    db.write(&cast_models("raw"));
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.sql(&cast_differences("raw")), "");
}

/// The same dates and clock times in every time zone of the connection
#[test]
fn times_do_not_depend_on_the_connection() {
    let db = Db::new("times");
    db.sql(&time_table("raw"));
    db.write(&time_model("raw"));
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    for zone in ["UTC", "Asia/Tokyo", "America/New_York"] {
        assert_eq!(db.sql(&format!("set timezone = '{zone}'; {TIME_DIFFERENCES}")), "");
    }
    // Not the type that is declared
    db.sql("create or replace table raw.times as select 1 as id, timestamp '2026-01-01 00:00:00' as \"at\"");
    let (code, out) = db.run();
    assert!(code == 1 && out.contains("`at timestamptz`") && out.contains("TIMESTAMP"), "{out}");
}

/// Yesterday in Tokyo is the same in every time zone of the connection
#[test]
fn yesterday() {
    let db = Db::new("yesterday");
    db.sql(&day_table("raw"));
    db.write(&day_model("raw", "", &format!("ensures {YESTERDAY}")));
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    for zone in ["UTC", "Asia/Tokyo", "America/New_York"] {
        assert_eq!(
            db.sql(&format!("set timezone = '{zone}'; select id from yesterday where id not in (2, 3)")),
            ""
        );
    }
    // The SQL that checks the contract on real data finds the missing row
    let tested = format!("tested {YESTERDAY} because 'a test'");
    db.write(&day_model("raw", "", &tested));
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    db.write(&day_model("raw", "and id <> 3", &tested));
    let (code, out) = db.run();
    assert!(code == 1 && out.contains("missing"), "{out}");
}

/// A value that breaks the `check` is found before a view is created
#[test]
fn checks_on_conversions_are_tested() {
    let db = Db::new("cast_check");
    db.sql("create table raw.sales (id text, day text); insert into raw.sales values ('1', '2026-01-05'), ('02', null)");
    db.write(
        "source sales from raw.sales (
           id text not null check (try_cast(id as int) is not null),
           day text check (day is null or try_cast(day as date) is not null)
         ) grain id;
         model s grain id tested because 'the shop system numbers the sales' ensures id is not null as
         select cast(id as int) as id, cast(day as date) as day from sales;",
    );
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.sql("from s order by id"), "1,2026-01-05\n2,NULL");
    db.sql("insert into raw.sales values ('3', '2026/01/05')");
    let (code, out) = db.run();
    assert!(code == 1 && out.contains("try_cast(day as date)"), "{out}");
}

#[test]
fn digits_of_decimals() {
    let db = Db::new("digits");
    let write = |ty: &str| {
        let source = format!("source t from raw.t (id int not null, d {ty}, e decimal(6, 4)) grain id;");
        let model = "model m grain x tested because 'one row' as select coalesce(sum(d * e), sum(d)) as x from t where id > 1
            union all select sum(d) as x from t;";
        fs::write(db.0.join("a.sqpt"), source + model).unwrap();
    };
    db.sql("create table raw.t (id int, d decimal(12, 3), e decimal(6, 4)); insert into raw.t values (1, 0.125, 1), (2, 1.5, 0.0625)");
    write("decimal(12, 3)");
    let (code, out) = db.run();
    assert_eq!(code, 0, "{out}");
    assert_eq!(db.sql("from m order by x"), "0.0937500\n1.6250000");
    // Fewer decimal places, or fewer digits before the decimal point, than the column has
    for ty in ["decimal(12, 2)", "decimal(11, 3)"] {
        write(ty);
        let (code, out) = db.run();
        assert!(code == 1 && out.contains("DECIMAL(12,3)"), "{ty}: {code} {out}");
    }
    write("decimal");
    assert_eq!(db.run().0, 0);
    for ty in ["decimal(20, 10)", "int", "double"] {
        db.sql(&format!("drop view if exists m; alter table raw.t alter d type {ty}"));
        let (code, out) = db.run();
        assert!(code == 1 && !out.contains("Conversion Error"), "{ty}: {code} {out}");
    }
}

/// sqpt reads the same values from a CSV file as DuckDB, and the table and `show` have them too
#[test]
fn csv_files_become_tables() {
    let db = Db::new("csv");
    let csv = "code,name,n,d,day,ok\r\n\
        a,\"Rice, \"\"brown\"\"\",1,0.10,2024-01-31,true\r\n\
        b,\"x\r\ny\n.quit\n;\n/\ngo\n\\q 'é𠮷\",-999999999999999999,-123.45,0001-01-01,FALSE\r\n\
        c,\"\",,,,\r\n\
        d,, 5 ,,,\r\n"
        .replace(" 5 ", "5");
    fs::write(db.0.join("t.csv"), csv).unwrap();
    let source = "source t from 't.csv' (code text not null, name text, n int, d decimal(5, 2), day date, ok bool) grain code;
        source orders from raw.orders (id int not null, note text references t) grain id;";
    let model =
        "model m grain code as select code, name, n, d, day, ok from t; model v materialization table grain code as select code from m;";
    fs::write(db.0.join("a.sqpt"), format!("{source}{model}")).unwrap();
    db.sql("update raw.orders set note = 'b' where id = 2");
    let expected =
        "read_csv('t.csv', header = true, quote = '\"', escape = '\"', delim = ',', allow_quoted_nulls = false, parallel = false,
        columns = {code: 'varchar', name: 'varchar', n: 'bigint', d: 'decimal(5, 2)', day: 'date', ok: 'boolean'})";
    for args in [
        &["run", "--database", "t.db"][..],
        &["run", "--database", "t.db", "--verify", "--combine-checks"],
    ] {
        let (code, out) = db.sqpt(args);
        assert!(code == 0 && out.contains("table t"), "{out}");
        for name in ["t", "m"] {
            assert_eq!(db.sql(&format!("select count(*) from {name}")), "4");
            assert_eq!(db.sql(&format!("from {name} except from {expected}")), "", "{name}");
        }
    }
    assert_eq!(
        db.sql("select string_agg(typeof(columns(*)), '') from t where code = 'a'"),
        "VARCHAR,VARCHAR,BIGINT,\"DECIMAL(5,2)\",DATE,BOOLEAN"
    );
    // `show` uses the file, not the table
    fs::write(db.0.join("t.csv"), "code,name,n,d,day,ok\na,new,,,,\nb,,,,,\n").unwrap();
    let (code, out) = db.sqpt(&["show", "--database", "t.db", "m"]);
    assert!(code == 0 && out.contains("| new"), "{out}");
    // A table of the database that refers to a value that is no longer in the file
    fs::write(db.0.join("t.csv"), "code,name,n,d,day,ok\na,new,,,,\n").unwrap();
    let (code, out) = db.run();
    assert!(code == 1 && out.contains("`note references t (code)`"), "{out}");
    assert_eq!(db.sql("select count(*) from t"), "4");
    // A file without rows, and then a model in its place
    db.sql("update raw.orders set note = null");
    fs::write(db.0.join("t.csv"), "code,name,n,d,day,ok\n").unwrap();
    let (code, out) = db.run();
    assert!(code == 0 && db.sql("select count(*) from v") == "0", "{out}");
    db.write("model t grain id as select id from orders;");
    let (code, out) = db.run();
    assert!(code == 0 && db.views().contains("main.t"), "{out}");
}

#[test]
fn csv_files_and_other_tables() {
    let db = Db::new("csv_other");
    fs::write(db.0.join("t.csv"), "day\n2024-01-01\n9999-01-01\n").unwrap();
    let source = "source t from 't.csv' (day date check (day <= today('UTC'))) grain day; model m grain day as select day from t;";
    fs::write(db.0.join("a.sqpt"), source).unwrap();
    for option in ["--verify", "--combine-checks"] {
        let (code, out) = db.sqpt(&["run", "--database", "t.db", option]);
        assert!(
            code == 1 && out.contains("the data in t.csv does not match") && out.contains("9999-01-01"),
            "{out}"
        );
    }
    fs::write(db.0.join("t.csv"), "day\n2024-01-01\n").unwrap();
    db.sql("create table t (x int)");
    let (code, out) = db.run();
    assert!(code == 2 && out.contains("table t already exists"), "{out}");
}
