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
        let o = Command::new(env!("CARGO_BIN_EXE_ensuresql"))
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
        let mut v: Vec<_> = fs::read_dir(self.0.join("ensuresql-out").join(sub))
            .map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }
}

#[test]
fn exit_codes() {
    let d = Dir::new("exit_codes");
    assert_eq!(d.run(&["check"]).0, 2, "ファイルがない");
    assert_eq!(d.run(&[]).0, 2);
    assert_eq!(d.run(&["check", "--nope"]).0, 2);
    for (body, code) in [
        ("model m grain id as select id from orders;", 0),
        ("model m grain amount as select id, amount from orders;", 1),
        ("model m grain id as select id from orders order by id;", 2),
        ("model m grain id as select nope from orders;", 2),
    ] {
        d.write("a.esql", &format!("{SOURCE}{body}"));
        assert_eq!(d.run(&["check"]).0, code, "{body}");
    }
}

#[test]
fn missing_grain_is_an_error_with_candidates() {
    let d = Dir::new("missing_grain");
    d.write("a.esql", &format!("{SOURCE}model m as\nselect id, amount from orders;"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 2);
    assert!(out.contains("証明できる候補: grain id"), "{out}");
    assert!(out.contains("a.esql:2:7"), "{out}");
}

#[test]
fn strict_rejects_tested_claims() {
    let d = Dir::new("strict");
    d.write(
        "a.esql",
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
    // モデルとファイルの順番に関係なく、依存順に出力する
    d.write("a.esql", "model z grain id as select id from y;");
    d.write("b.esql", &format!("{SOURCE}model y grain id as select id from orders;"));
    assert_eq!(d.run(&["build"]).0, 0);
    assert_eq!(d.files("models"), ["001_y.sql", "002_z.sql"]);
    fs::write(d.0.join("ensuresql-out/models/mine.sql"), "select 1;").unwrap();

    d.write("b.esql", "これは構文エラー");
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 2);
    assert!(out.contains("消しました"), "{out}");
    assert_eq!(d.files("models"), ["mine.sql"]);
    assert!(d.files("tests").is_empty());
}

#[test]
fn never_overwrites_user_files() {
    let d = Dir::new("overwrite");
    d.write("a.esql", &format!("{SOURCE}model m grain id as select id from orders;"));
    fs::create_dir_all(d.0.join("ensuresql-out/models")).unwrap();
    fs::write(d.0.join("ensuresql-out/models/001_m.sql"), "-- mine").unwrap();
    assert_eq!(d.run(&["build"]).0, 2);
    assert_eq!(fs::read_to_string(d.0.join("ensuresql-out/models/001_m.sql")).unwrap(), "-- mine");
    assert_eq!(d.files("models"), ["001_m.sql"]);
}

#[test]
fn fanout_shows_cause_and_data() {
    let d = Dir::new("fanout");
    d.write("a.esql", include_str!("../../../examples/fanout/sales.esql"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 1);
    for want in [
        "`orders`（別名 o） の1行に `payments`（別名 p） の行が複数ある",
        "契約が破れるデータの例",
        "sum(total) は 2、sum(orders.amount) は 1",
    ] {
        assert!(out.contains(want), "{want}\n{out}");
    }
}

#[test]
fn dialect_option() {
    let d = Dir::new("dialect");
    d.write(
        "a.esql",
        &format!("{SOURCE}model m grain id as select id, amount / 2 as half from orders;"),
    );
    assert_eq!(d.run(&["build", "--dialect", "oracle"]).0, 2);
    assert_eq!(d.run(&["build", "--schema", "a;b"]).0, 2);

    assert_eq!(d.run(&["build", "--dialect", "postgres", "--schema", "marts"]).0, 0);
    let sql = fs::read_to_string(d.0.join("ensuresql-out/models/001_m.sql")).unwrap();
    assert!(
        sql.contains("view marts.m as") && sql.contains("cast(orders.amount as double precision)"),
        "{sql}"
    );

    // BigQuery は出力先が必須。失敗したら、別の方言で作った古い SQL も残さない
    assert_eq!(d.run(&["check", "--dialect", "bigquery"]).0, 0);
    assert_eq!(d.run(&["build", "--dialect", "bigquery"]).0, 2);
    assert!(d.files("models").is_empty());
    let (code, out) = d.run(&["build", "--dialect", "bigquery", "--schema", "my-project.marts"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("まだ動かしていません"), "{out}");
    let sql = fs::read_to_string(d.0.join("ensuresql-out/models/001_m.sql")).unwrap();
    assert!(sql.contains("view `my-project`.marts.m as"), "{sql}");
}

#[test]
fn compare_dialects() {
    let d = Dir::new("compare");
    let source = "source o from raw.o (id int not null, price decimal not null check (price >= 0.0000001), rate decimal not null check (rate >= 0.0000001)) grain id;\n";
    let model = |claim: &str| format!("{source}model m grain id ensures {claim} as select id, price * rate as tax from o;");
    d.write("a.esql", &model("tax >= 0"));
    let (code, out) = d.run(&["check", "--dialect", "all"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("警告: snowflake では、`m` の列 `tax` の値が変わることがあります"),
        "{out}"
    );
    assert!(!out.contains("警告: postgres"), "{out}");

    // 小数14桁の境界は、12桁に丸める方言では守れない
    d.write("a.esql", &model("tax >= 0.00000000000001"));
    assert_eq!(d.run(&["check"]).0, 0);
    let (code, out) = d.run(&["check", "--dialect", "snowflake"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("duckdb など）では証明できます"), "{out}");
    let (code, out) = d.run(&["check", "--dialect", "all"]);
    // BigQuery の decimal は、この定数自体を表せない
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("未証明: snowflake では"), "{out}");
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
    d.write("a.esql", &model(""));
    let (code, out) = d.run(&["build"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("警告: `m` の列 `label` の case に漏れがあります"), "{out}");
    assert!(out.contains("'refunded' のとき"), "{out}");
    // 方言を比べるときも、警告は1回だけ
    let (_, out) = d.run(&["check", "--dialect", "all"]);
    assert_eq!(out.matches("case に漏れがあります").count(), 1, "{out}");

    d.write("a.esql", &model("else null"));
    let (code, out) = d.run(&["check"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("警告"), "{out}");
}
