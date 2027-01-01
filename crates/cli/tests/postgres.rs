//! Tests of `run` and `show` on PostgreSQL. They need the `psql` command and a server
//!
//! The environment variable `SQPT_TEST_POSTGRES` gives the connection. Without it, they do nothing (in CI, they fail).
//! They drop and create schemas that start with `sqpt_`, so use a database that is only for tests
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

include!("casts.rs.inc");

struct Db {
    dir: PathBuf,
    /// The output schema. The tables of the sources are in the schema with `_raw` added
    schema: String,
    url: String,
}

impl Db {
    fn new(name: &str) -> Option<Db> {
        let Ok(url) = std::env::var("SQPT_TEST_POSTGRES") else {
            assert!(std::env::var_os("CI").is_none(), "SQPT_TEST_POSTGRES is not set");
            eprintln!("skipped: SQPT_TEST_POSTGRES is not set");
            return None;
        };
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("postgres_{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let schema = format!("sqpt_{name}");
        let db = Db { dir, schema, url };
        let (s, raw) = (&db.schema, db.raw());
        db.sql(&format!(
            "set client_min_messages = warning; drop schema if exists {s} cascade; drop schema if exists {raw} cascade;
             create schema {s}; create schema {raw};
             create table {raw}.orders (id int, amount numeric(30, 2), note text);
             insert into {raw}.orders values (1, 10, 'a'), (2, 12345678901234567890.25, E'b''c\\n\\\\|d'), (3, null, null);"
        ));
        Some(db)
    }
    fn raw(&self) -> String {
        format!("{}_raw", self.schema)
    }
    fn command(&self, program: &str) -> Command {
        let mut c = Command::new(program);
        c.current_dir(&self.dir).env("PGOPTIONS", format!("-c search_path={}", self.schema));
        c
    }
    /// Runs SQL without sqpt and returns the result
    fn sql(&self, sql: &str) -> String {
        let o = self
            .command("psql")
            .args(["-X", "-q", "-A", "-t", "-w", "-v", "ON_ERROR_STOP=1", "-d", &self.url, "-c", sql])
            .output()
            .expect("the psql command is required");
        assert!(o.status.success(), "{sql}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().into()
    }
    /// What is in the output schema: the kind (v or r) and the name
    fn objects(&self) -> String {
        self.sql(&format!(
            "select string_agg(relkind::text || ' ' || relname, ', ' order by relname) from pg_class where relkind in ('v', 'r') and relnamespace = '{}'::regnamespace",
            self.schema
        ))
    }
    fn id(&self, name: &str) -> String {
        self.sql(&format!("select '{name}'::regclass::oid::text"))
    }
    fn write(&self, models: &str) {
        let source = format!(
            "source orders from {}.orders (id int not null, amount decimal check (amount >= 0), note text) grain id;\n",
            self.raw()
        );
        fs::write(self.dir.join("a.sqpt"), source + models).unwrap();
    }
    fn sqpt(&self, args: &[&str]) -> (i32, String) {
        let c = &mut self.command(env!("CARGO_BIN_EXE_sqpt"));
        c.args(&args[..1]).args(["--dialect", "postgres", "--database", &self.url]);
        text(c.args(&args[1..]).output().unwrap())
    }
    #[track_caller]
    fn run(&self, want: i32) -> String {
        let (code, out) = self.sqpt(&["run"]);
        assert_eq!(code, want, "{out}");
        out
    }
}

fn text(o: Output) -> (i32, String) {
    let text = String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap();
    (o.status.code().unwrap(), text)
}

const BIG: &str = "model big grain id as select id, amount from orders where amount > 10;";
const N: &str =
    "model n grain id ensures twice >= 20 as with x grain id as (select id, amount from big) select id, amount * 2 as twice from x;";

#[test]
fn run_creates_and_replaces_models() {
    let Some(db) = Db::new("run") else { return };
    db.write(&format!("{BIG}{N}"));
    let (code, out) = db.sqpt(&["run", "--verify", "--combine-checks"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("proven contracts that also hold on the real data: 4"), "{out}");
    let out = db.run(0);
    assert!(out.contains("view big") && !out.contains("DuckDB"), "{out}");
    assert_eq!(db.sql("select * from n"), "2|24691357802469135780.50");
    // If the columns stay the same or are only added at the end, views are replaced without dropping them
    let (big, n) = (db.id("big"), db.id("n"));
    db.run(0);
    db.write(&format!("{}{N}", BIG.replace("amount from", "amount, note from")));
    db.run(0);
    assert_eq!((db.id("big"), db.id("n")), (big.clone(), n));
    // If the type or name of a column changes, the views that read it are created again too
    db.write(&format!("{}{N}", BIG.replace("amount from", "amount * 1.5 as amount from")));
    db.run(0);
    assert_ne!(db.id("big"), big);
    assert_eq!(db.objects(), "v big, v n");
    // Switching to a table. It can be created again even if a view reads it
    let table = BIG.replace("model big", "model big materialization table");
    db.write(&format!("{table}{N}"));
    for _ in 0..2 {
        let out = db.run(0);
        assert!(out.contains("table big") && out.contains("view n"), "{out}");
        assert_eq!(db.objects(), "r big, v n");
    }
    db.write(&format!("{BIG}{}", N.replace("model n", "model n materialization table")));
    db.run(0);
    assert_eq!(db.objects(), "v big, r n");
}

#[test]
fn schema_option() {
    let Some(db) = Db::new("schema") else { return };
    db.write(&format!("{BIG}{N}"));
    let raw = db.raw();
    for _ in 0..2 {
        let (code, out) = db.sqpt(&["run", "--schema", &raw]);
        assert_eq!(code, 0, "{out}");
    }
    assert_eq!(db.objects(), "");
    assert_eq!(db.sql(&format!("select id from {raw}.n")), "2");
    // The same place as the table of a source
    let text = format!("source o from {raw}.orders (id int) grain id; model orders grain id as select id from o;");
    fs::write(db.dir.join("a.sqpt"), text).unwrap();
    let (code, out) = db.sqpt(&["run", "--schema", &raw]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("same name"), "{out}");
}

#[test]
fn failures_change_nothing() {
    let Some(db) = Db::new("failures") else { return };
    let raw = db.raw();
    let model = |min: i32| {
        format!(
            "model m materialization table grain id tested amount >= {min} because 'x' as select id, amount from orders where amount is not null;"
        )
    };
    db.write(&model(10));
    db.run(0);
    let before = db.id("m");
    db.write(&(model(11) + BIG));
    let out = db.run(1);
    assert!(
        out.contains("does not satisfy") && out.contains("the database was not changed"),
        "{out}"
    );
    db.write(&(model(1) + BIG));
    for (change, undo, want) in [
        ("insert into {} values (1, 5, 'x')", "delete from {} where note = 'x'", "grain id"),
        (
            "insert into {} values (null, 5, 'x')",
            "delete from {} where note = 'x'",
            "id not null",
        ),
        (
            "insert into {} values (9, -5, 'x')",
            "delete from {} where note = 'x'",
            "check (amount >= 0)",
        ),
        (
            "insert into {} values (9, 'NaN', 'x')",
            "delete from {} where note = 'x'",
            "amount decimal",
        ),
        (
            "alter table {} alter id type text",
            "alter table {} alter id type int using id::int",
            "id int",
        ),
    ] {
        let orders = format!("{raw}.orders");
        // A view would prevent changing the type, but m is a table, so it does not matter
        db.sql(&change.replace("{}", &orders));
        for args in [&["run"][..], &["show", "big"]] {
            let (code, out) = db.sqpt(args);
            assert_eq!(code, 1, "{want}\n{out}");
            assert!(out.contains(&format!(": `{want}`")), "{want}\n{out}");
        }
        db.sql(&undo.replace("{}", &orders));
    }
    assert_eq!((db.id("m"), db.objects().as_str()), (before, "r m"));
}

#[test]
fn other_objects_are_kept() {
    let Some(db) = Db::new("others") else { return };
    db.write(&format!("{BIG}{N}"));
    for (create, drop) in [
        ("create view n as select 'mine' as x", "drop view n"),
        ("create table n as select 'mine' as x", "drop table n"),
        ("create materialized view n as select 'mine' as x", "drop materialized view n"),
    ] {
        db.sql(create);
        let out = db.run(2);
        assert!(out.contains("already exists") && out.contains("it is not replaced"), "{out}");
        assert_eq!(db.sql("select * from n"), "mine");
        db.sql(drop);
    }
    // What other people's views read is not dropped
    db.run(0);
    db.sql("create view mine as select id from big");
    db.run(0);
    db.write(&BIG.replace("model big", "model big materialization table"));
    let out = db.run(2);
    assert!(out.contains("cannot replace view big") && out.contains("mine"), "{out}");
    assert_eq!(db.objects(), "v big, v mine, v n");
    // Without a schema, a name that is also in the system catalog means the system table
    db.write("model pg_class grain id as select id from orders;");
    let out = db.run(2);
    assert!(out.contains("pg_class already exists"), "{out}");
}

#[test]
fn show_does_not_write() {
    let Some(db) = Db::new("show") else { return };
    db.write(&format!(
        "{BIG}{N} model notes grain id as select id, note from orders; model none grain id as select id from orders where id > 50;"
    ));
    db.sql("create view big as select 7 as id, 700 as amount");
    let (code, out) = db.sqpt(&["show", "n"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("2  | 24691357802469135780.50"), "{out}");
    let (_, out) = db.sqpt(&["show", "notes"]);
    assert!(out.contains("b'c\\n\\|d") && out.contains("NULL"), "{out}");
    assert!(db.sqpt(&["show", "none"]).1.contains("(0 rows)"));
    assert_eq!(db.objects(), "v big");
    db.sql(&format!(
        "insert into {}.orders select i, 50, 'x' from generate_series(10, 40) as i",
        db.raw()
    ));
    let (_, out) = db.sqpt(&["show", "notes"]);
    assert!(out.contains("only the first 20 rows"), "{out}");
}

#[test]
fn errors() {
    let Some(db) = Db::new("errors") else { return };
    db.write(BIG);
    let (code, out) = db.sqpt(&["run", "--schema", "sqpt_nope"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("sqpt_nope"), "{out}");
    db.sql(&format!("drop table {}.orders", db.raw()));
    let out = db.run(2);
    assert!(out.contains("cannot check") && out.contains("orders"), "{out}");
    let sqpt = |url: &str| {
        let c = &mut db.command(env!("CARGO_BIN_EXE_sqpt"));
        text(c.args(["run", "--dialect", "postgres", "--database", url]).output().unwrap())
    };
    let (code, out) = sqpt("sqpt_no_such_database");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("error: "), "{out}");
}

#[test]
fn projects() {
    let Some(db) = Db::new("project") else { return };
    db.write("");
    for d in ["sqls/sources", "sqls/facts"] {
        fs::create_dir_all(db.dir.join(d)).unwrap();
    }
    fs::rename(db.dir.join("a.sqpt"), db.dir.join("sqls/sources/a.sqpt")).unwrap();
    let model = |name: &str| format!("model {name} grain id tested id > 0 because 'x' as select id from ../sources/orders;");
    fs::write(db.dir.join("sqls/facts/a.sqpt"), model("orders")).unwrap();
    for (how, want) in [
        ("table", "r facts__orders"),
        ("view", "v facts__orders"),
        ("view", "v facts__orders"),
    ] {
        fs::write(db.dir.join("sqpt.toml"), format!("[materialization]\nfacts = \"{how}\"")).unwrap();
        db.run(0);
        assert_eq!(db.objects(), want);
    }
    // The limit applies to the name with the directories
    fs::write(db.dir.join("sqls/facts/a.sqpt"), model(&"x".repeat(57))).unwrap();
    assert!(db.run(2).contains("at most 63 bytes"));
}

/// PostgreSQL itself accepts more texts, such as `today`, and its `datestyle` changes how dates are written
#[test]
fn casts_accept_the_same_texts_everywhere() {
    let Some(db) = Db::new("casts") else { return };
    let raw = db.raw();
    db.sql(&cast_tables(&raw));
    db.write(&cast_models(&raw));
    db.run(0);
    for style in ["ISO, MDY", "German, DMY"] {
        assert_eq!(db.sql(&format!("set datestyle = '{style}'; {}", cast_differences(&raw))), "");
    }
}

/// The same dates and clock times in every time zone of the connection
#[test]
fn times_do_not_depend_on_the_connection() {
    let Some(db) = Db::new("times") else { return };
    let raw = db.raw();
    db.sql(&time_table(&raw));
    db.write(&time_model(&raw));
    db.run(0);
    for zone in ["UTC", "Asia/Tokyo", "America/New_York"] {
        assert_eq!(db.sql(&format!("set timezone = '{zone}'; {TIME_DIFFERENCES}")), "");
    }
}

#[test]
fn yesterday() {
    let Some(db) = Db::new("yesterday") else { return };
    let raw = db.raw();
    db.sql(&day_table(&raw));
    db.write(&day_model(&raw, "", &format!("ensures {YESTERDAY}")));
    db.run(0);
    for zone in ["UTC", "Asia/Tokyo", "America/New_York"] {
        assert_eq!(
            db.sql(&format!("set timezone = '{zone}'; select id from yesterday where id not in (2, 3)")),
            ""
        );
    }
    let tested = format!("tested {YESTERDAY} because 'a test'");
    db.write(&day_model(&raw, "", &tested));
    db.run(0);
    db.write(&day_model(&raw, "and id <> 3", &tested));
    db.run(1);
}

#[test]
fn csv_files_become_tables() {
    let Some(db) = Db::new("csv") else { return };
    let csv = "code,name,n,d,day,ok\r\na,,1,0.10,0001-01-01,true\nb,\"x\r\ny\n\\q :v 'é\",-999999999999999999,-123.45,,FALSE\nc,\"\",,,,\n";
    fs::write(db.dir.join("t.csv"), csv).unwrap();
    db.write(
        "source t from 't.csv' (code text not null, name text, n int, d decimal(5, 2), day date, ok bool) grain code;
         source notes from orders_notes (id int not null, code text references t) grain id;
         model m grain code as select code, name from t;",
    );
    db.sql("create table orders_notes as select 1 as id, 'b' as code");
    // The view that reads the table is created again too
    for _ in 0..2 {
        let out = db.run(0);
        assert!(out.contains("table ") && out.contains("view "), "{out}");
    }
    assert_eq!(db.objects(), "v m, r orders_notes, r t");
    let shown = db.sql("select string_agg(concat_ws('|', code, coalesce(encode(convert_to(name, 'UTF8'), 'escape'), 'NULL'), n, d, day, ok), ' / ' order by code) from t");
    assert_eq!(
        shown,
        "a|NULL|1|0.10|0001-01-01|t / b|x\\r\ny\n\\\\q :v '\\303\\251|-999999999999999999|-123.45|f / c|".replace("\\r", "\r")
    );
    let (code, out) = db.sqpt(&["show", "m"]);
    assert!(code == 0 && out.contains("NULL"), "{out}");
    fs::write(db.dir.join("t.csv"), "code,name,n,d,day,ok\n").unwrap();
    let out = db.run(1);
    assert!(out.contains("`code references t (code)`"), "{out}");
    db.sql("delete from orders_notes");
    db.run(0);
    assert_eq!(db.sql("select count(*) from m"), "0");
}
