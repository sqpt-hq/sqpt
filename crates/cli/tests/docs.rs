//! Tests of `sqpt docs`
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        Dir(common::empty_dir(&format!("docs_{name}")))
    }
    fn write(&self, name: &str, text: &str) {
        common::write(&self.0.join(name), text);
    }
    fn docs(&self, args: &[&str]) -> (i32, String) {
        common::sqpt(&self.0, &[&["docs"], args].concat())
    }
    /// All files below `sqpt-out/docs`
    fn site(&self) -> BTreeMap<String, String> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for e in fs::read_dir(dir).into_iter().flatten() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    out.insert(name, fs::read_to_string(&path).unwrap());
                }
            }
        }
        let (root, mut out) = (self.0.join("sqpt-out/docs"), BTreeMap::new());
        walk(&root, &root, &mut out);
        out
    }
    #[track_caller]
    fn build(&self) -> (BTreeMap<String, String>, Value) {
        let (code, out) = self.docs(&[]);
        assert_eq!(code, 0, "{out}");
        let site = self.site();
        check_links(&site);
        let json = serde_json::from_str(&site["catalog.json"]).unwrap();
        (site, json)
    }
}

fn decode(s: &str) -> String {
    let (mut out, mut rest) = (vec![], s.as_bytes());
    while let [b, tail @ ..] = rest {
        if *b == b'%' {
            out.push(u8::from_str_radix(std::str::from_utf8(&tail[..2]).unwrap(), 16).unwrap());
            rest = &tail[2..];
        } else {
            out.push(*b);
            rest = tail;
        }
    }
    String::from_utf8(out).unwrap()
}

/// Every link goes to a file of the site, and to a column that exists
#[track_caller]
fn check_links(site: &BTreeMap<String, String>) {
    for (name, text) in site.iter().filter(|(n, _)| n.ends_with(".html")) {
        assert!(!text.contains("://"), "{name} loads or links to another site");
        for link in text.split("href=\"").skip(1).map(|s| s.split('"').next().unwrap()) {
            let (path, anchor) = link.split_once('#').unwrap_or((link, ""));
            let path = match path.strip_prefix("../") {
                Some(p) => p.to_string(),
                // In the same page
                None if path.is_empty() => name.clone(),
                None => path.to_string(),
            };
            let target = site.get(&decode(&path)).unwrap_or_else(|| panic!("{name}: broken link {link}"));
            let id = format!("id=\"{}\"", decode(anchor));
            assert!(anchor.is_empty() || target.contains(&id), "{name}: broken link {link}");
        }
    }
}

fn find<'a>(list: &'a Value, name: &str) -> &'a Value {
    let mut all = list.as_array().unwrap().iter();
    all.find(|x| x["name"] == name).unwrap_or_else(|| panic!("no {name}"))
}

/// `table.column` for each column in a list
fn names(v: &Value) -> Vec<String> {
    let name = |x: &Value| match x.as_str() {
        Some(s) => s.to_string(),
        None => format!("{}.{}", x["table"].as_str().unwrap(), x["column"].as_str().unwrap()),
    };
    v.as_array().unwrap().iter().map(name).collect()
}

fn known(v: &Value) -> Vec<String> {
    let one = |s: &Value| format!("{} [{}]", s["text"].as_str().unwrap(), s["status"].as_str().unwrap());
    v["known"].as_array().unwrap().iter().map(one).collect()
}

fn example() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/docs/shop.sqpt")).unwrap()
}

#[test]
fn example_site() {
    let d = Dir::new("example");
    d.write("shop.sqpt", &example());
    let (site, json) = d.build();
    let tables = &json["tables"];
    let column = |t: &str, c: &str| find(&find(tables, t)["columns"], c).clone();

    // Descriptions are inherited by columns that are passed on, also through `with`
    let region = column("region_sales", "region");
    assert_eq!(region["description"], "Sales region of the main address");
    assert_eq!(region["description_from"]["table"], "src_customers");
    assert_eq!(column("fact_orders", "sales")["description_from"], Value::Null);

    // Lineage leaves out `with`
    let total = column("region_sales", "total");
    assert_eq!(names(&total["from"]), ["fact_orders.sales"]);
    assert_eq!(names(&total["origins"]), ["src_orders.status", "src_orders.amount"]);
    assert_eq!(names(&column("src_orders", "amount")["used_in_columns"]), ["fact_orders.sales"]);
    assert_eq!(total["calculation"][0]["code"], "sum(active.sales)");
    assert_eq!(column("fact_orders", "status")["calculation"].as_array().unwrap().len(), 0);
    // `where` decides rows, not values
    let status = column("fact_orders", "status");
    assert_eq!(
        (names(&status["used_in_columns"]).len(), names(&status["used_for_rows_in"])),
        (0, vec!["region_sales".into()])
    );

    // Counts
    let count = |v: &Value| v["use_count"].as_u64().unwrap();
    assert_eq!(count(find(tables, "src_orders")), 1);
    assert_eq!(names(&find(tables, "src_orders")["affects"]), ["fact_orders", "region_sales"]);
    assert_eq!((count(&status), count(&column("src_orders", "coupon"))), (1, 0));
    let f = find(&json["functions"], "net_sales");
    assert_eq!(
        (count(f), f["call_count"].as_u64(), names(&f["used_in_models"])),
        (1, Some(1), vec!["fact_orders".into()])
    );

    // What is known, with and without a contract
    assert_eq!(
        known(&status),
        [
            "Always has a value [proven]",
            "One of: new, paid, cancelled [proven]",
            "Where status = 'cancelled': sales always has a value, which is 0 [proven]"
        ]
    );
    assert_eq!(
        known(&column("fact_orders", "sales")),
        [
            "Always has a value [proven]",
            "At least 0 [tested]",
            "Where status = 'cancelled': sales always has a value, which is 0 [proven]"
        ]
    );
    assert_eq!(
        known(&column("region_sales", "total")),
        ["Always has a value [proven]", "At least 0 [conditional]"]
    );
    assert_eq!(
        known(&column("src_orders", "amount")),
        [
            "Always has a value [declared]",
            "Every value of amount can be converted to int [declared]"
        ]
    );
    assert!(known(&column("src_orders", "coupon")).is_empty());
    assert!(known(&column("fact_orders", "customer_id")).contains(&"Every value exists in dim_customers.customer_id [proven]".into()));

    let page = &site["tables/model.fact_orders.html"];
    for want in [
        "One row per order, including cancelled orders",
        "Not proven, because: refunds are kept in another system",
        "<svg",
    ] {
        assert!(page.contains(want), "{want}");
    }
    // The lineage of tables: one line for each table that a model reads
    let all = &site["lineage.html"];
    assert_eq!((all.matches("<rect").count(), all.matches("<path").count()), (5, 4));
    assert!(site["index.html"].contains("href=\"lineage.html\"") && page.contains("href=\"../lineage.html\""));
    assert!(site["index.html"].contains("href=\"icon.svg\"") && page.contains("href=\"../icon.svg\""));
    assert!(site["icon.svg"].starts_with("<!-- generated by sqpt -->\n<svg"));
    // The same input gives the same files
    assert_eq!(d.build().0, site);
}

#[test]
fn calculations_are_in_the_lineage() {
    let d = Dir::new("calculations");
    d.write(
        "a.sqpt",
        "source s from raw.s (id int not null, k text not null, n int not null, 長い列の名前 int) grain id;
         model m grain k as
         with a grain id as (select id, k, cast(n as decimal) as n, 長い列の名前 + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n as w from s),
              b grain id as (select id, k, n, n * 2 as twice, w from a)
         select k, sum(b.twice) as total, min(n) as n, max(w) as w from b group by k;
         model last grain k as select k, total from m;",
    );
    let (site, json) = d.build();
    let steps = |t: &str, c: &str| -> Vec<(String, String)> {
        let column = find(&find(&json["tables"], t)["columns"], c);
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let all = column["calculation"].as_array().unwrap().iter();
        all.map(|s| (text(&s["with_column"]), text(&s["code"]))).collect()
    };
    let step = |a: &str, b: &str| (a.to_string(), b.to_string());
    // Every step in `with`, also behind columns that are passed on
    assert_eq!(
        steps("m", "total"),
        [
            step("", "sum(b.twice)"),
            step("b.twice", "a.n * 2"),
            step("a.n", "cast(s.n as decimal)")
        ]
    );
    assert_eq!(steps("m", "n"), [step("", "min(b.n)"), step("b.n", "cast(s.n as decimal)")]);
    assert!(steps("m", "k").is_empty() && steps("last", "total").is_empty());
    // The diagram of a later model shows the calculations of earlier ones
    let page = &site["tables/model.last.html"];
    let diagram = page
        .split("aria-label=\"Lineage of total\"")
        .nth(1)
        .unwrap()
        .split("</svg>")
        .next()
        .unwrap();
    for want in [
        ">sum(b.twice)</text>",
        ">b.twice = a.n * 2</text>",
        ">a.n = cast(s.n as decimal)</text>",
    ] {
        assert!(diagram.contains(want), "{want}\n{diagram}");
    }
    // On the page of the model itself, each query in `with` is a box with its own calculation
    let page = &site["tables/model.m.html"];
    let diagram = |label: &str| {
        let s = page.split(&format!("aria-label=\"{label}\"")).nth(1).unwrap();
        s.split("</svg>").next().unwrap().to_string()
    };
    let total = diagram("Lineage of total");
    // s.n, a.n, b.twice, m.total and last.total
    assert_eq!((total.matches("<rect").count(), total.matches("<path").count()), (5, 4), "{total}");
    for want in [
        ">sum(b.twice)</text>",
        ">a.n * 2</text>",
        ">cast(s.n as decimal)</text>",
        "href=\"#with%3Ab\"",
    ] {
        assert!(total.contains(want), "{want}\n{total}");
    }
    let tables = diagram("Tables before and after m");
    assert_eq!((tables.matches("<rect").count(), tables.matches("<path").count()), (5, 4));
    assert!(page.contains("id=\"with:a\""));
    let m = find(&json["tables"], "m");
    let step = &find(&find(&m["with"], "b")["columns"], "twice")["last_step"];
    assert_eq!(
        (step["calculation"][0].as_str(), step["from"][0]["with"].as_str()),
        (Some("a.n * 2"), Some("a"))
    );
    // Long ones are cut in the box, but complete in its title
    assert!(site["tables/model.m.html"].contains("…</text>"));
}

#[test]
fn large_diagrams_show_less() {
    let d = Dir::new("large");
    let sum = |t: &str, n: usize| (0..n).map(|i| format!("{t}.c{i}")).collect::<Vec<_>>().join(" + ");
    let write = |n: usize| {
        let list = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join(", ");
        d.write(
            "a.sqpt",
            &format!(
                "source s from raw.s (id int not null, {}) grain id;
                 model m grain id as with a grain id as (select id, {} from s) select id, {} as total from a;",
                list(&|i| format!("c{i} int")),
                list(&|i| format!("c{i}")),
                sum("a", n)
            ),
        );
        let page = d.build().0["tables/model.m.html"].clone();
        let s = page
            .split("aria-label=\"Lineage of total\"")
            .nth(1)
            .unwrap()
            .split("</details>")
            .next()
            .unwrap()
            .to_string();
        (
            s.matches("<rect").count(),
            s.contains("are not shown"),
            s.contains("Only the closest"),
        )
    };
    assert_eq!(write(19), (39, false, false));
    assert_eq!(write(25), (26, true, false));
    assert_eq!(write(50), (51, false, true));
}

#[test]
fn text_cannot_become_html() {
    let d = Dir::new("escape");
    d.write(
        "a.sqpt",
        "source s from raw.s (id int not null, k text not null check (k in ('<b>', '\"&''')) description '<script>alert(1)</script>') grain id;
         model 売上 description '</p><img src=x onerror=1>' grain id tested because '<i>' as select id, k, case when k = '<b>' then 1 else 0 end as 数 from s;",
    );
    let (code, out) = d.docs(&["--title", "<u>T</u>"]);
    assert_eq!(code, 0, "{out}");
    let site = d.site();
    check_links(&site);
    for (name, text) in site.iter().filter(|(n, _)| n.ends_with(".html")) {
        for bad in ["<script>alert", "<img", "<i>", "<b>'", "<u>", "'<b>"] {
            assert!(!text.contains(bad), "{name}: {bad}");
        }
    }
    assert!(site["index.html"].contains("<title>&lt;u&gt;T&lt;/u&gt;</title>"));
}

#[test]
fn files_of_the_user_are_kept() {
    let d = Dir::new("files");
    let two = "source s from raw.s (id int not null) grain id; model a grain id as select id from s; model b grain id as select id from a;";
    d.write("a.sqpt", two);
    d.build();
    d.write("sqpt-out/docs/tables/mine.html", "<p>mine</p>");
    d.write("sqpt-out/docs/CNAME", "example.com");
    // The page of a removed model goes away
    d.write("a.sqpt", two.split(" model b").next().unwrap());
    assert_eq!(d.docs(&[]).0, 0);
    let site = d.site();
    assert!(!site.contains_key("tables/model.b.html") && site.contains_key("tables/model.a.html"));
    assert_eq!(
        (site["tables/mine.html"].as_str(), site["CNAME"].as_str()),
        ("<p>mine</p>", "example.com")
    );
    // A file that sqpt did not write stops everything
    d.write("sqpt-out/docs/index.html", "<p>my page</p>");
    d.write("a.sqpt", two);
    let (code, out) = d.docs(&[]);
    assert!(code == 2 && out.contains("index.html was not written by sqpt"), "{out}");
    let site = d.site();
    assert!(site["index.html"] == "<p>my page</p>" && !site.contains_key("tables/model.b.html"));
}

#[test]
fn unproven_contracts_write_nothing() {
    let d = Dir::new("unproven");
    d.write(
        "a.sqpt",
        "source s from raw.s (id int not null, k int) grain id; model a grain k as select id, k from s;",
    );
    let (code, out) = d.docs(&[]);
    assert!(code == 1 && out.contains("grain k"), "{out}");
    assert!(d.site().is_empty());
}

#[test]
fn projects_unions_and_functions() {
    let d = Dir::new("project");
    d.write("sqpt.toml", "schema = \"marts\"\n");
    d.write(
        "sqls/raw/a.sqpt",
        "source src_a from shop.a (id int not null, x int description 'X') grain id;
         source src_b from shop.b (id int not null, x int) grain id;
         model a grain id as select id, x from src_a;
         model b grain id as select id, x from src_b;",
    );
    d.write(
        "sqls/logic/f.sqpt",
        "function half(n int) returns float as n / 2;
         function quarter(n int) returns float description n 'Any number' as half(n) / 2;",
    );
    d.write(
        "sqls/facts/a.sqpt",
        "model a materialization table grain kind, id as
         select 'a' as kind, id, x, ../logic/quarter(x) as q, ../logic/half(x) as h from ../raw/a
         union all
         select 'b' as kind, id, null as x, ../logic/half(id) as q, 0.5 / 1 as h from ../raw/b;",
    );
    let (site, json) = d.build();
    assert!(site["index.html"].contains("<title>docs_project</title>"));
    let a = find(&json["tables"], "/facts/a");
    assert_eq!(
        (a["database_name"].as_str(), a["storage"].as_str(), a["file"].as_str()),
        (Some("marts.facts__a"), Some("table"), Some("sqls/facts/a.sqpt"))
    );
    let column = |c: &str| find(&a["columns"], c);
    // The other SELECT has only NULL, so there is one description
    assert_eq!(column("x")["description"], "X");
    assert_eq!(names(&column("q")["from"]), ["/raw/a.x", "/raw/b.id"]);
    assert_eq!(known(column("kind")), ["Always has a value [proven]", "One of: a, b [proven]"]);
    let half = find(&json["functions"], "/logic/half");
    assert_eq!(
        (names(&half["used_in_models"]), names(&half["used_in_functions"])),
        (vec!["/facts/a".into()], vec!["/logic/quarter".into()])
    );
    assert_eq!((half["use_count"].as_u64(), half["call_count"].as_u64()), (Some(2), Some(3)));
    assert_eq!(
        find(&json["functions"], "/logic/quarter")["parameters"][0]["description"],
        "Any number"
    );
}

#[test]
fn description_errors() {
    let source = "source s from raw.s (id int not null, description text) grain id;";
    for (model, want) in [
        ("model m description '' grain id as select id from s;", "the description is empty"),
        (
            "model m description 'a' description 'b' grain id as select id from s;",
            "two descriptions",
        ),
        (
            "model m description id 'a' description id 'b' grain id as select id from s;",
            "column `id` has two descriptions",
        ),
        ("model m description zz 'a' grain id as select id from s;", "`zz`"),
        (
            "model m description id grain id as select id from s;",
            "a string with the description",
        ),
    ] {
        let d = Dir::new("errors");
        d.write("a.sqpt", &format!("{source}{model}"));
        let (code, out) = d.docs(&[]);
        assert!(code == 2 && out.contains(want), "{model}\n{out}");
    }
    // It is still a name for columns
    let d = Dir::new("errors");
    d.write(
        "a.sqpt",
        &format!("{source}model m description description 'x' grain id, description ensures description is null or description = 'a' as select id, description from s where description = 'a';"),
    );
    let (_, json) = d.build();
    assert_eq!(find(&find(&json["tables"], "m")["columns"], "description")["description"], "x");
}

/// The numbers are the same as those of `check`, and the ones of the models and functions add up to them
#[test]
fn share_of_proven_contracts() {
    let d = Dir::new("share");
    let check = || {
        let o = Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(["check", "a.sqpt"])
            .current_dir(&d.0)
            .output()
            .unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let source = "source s from t (id int not null, a int not null check (a > 0), b int not null) grain id;\n";
    d.write(
        "a.sqpt",
        &format!(
            "{source}function twice(x int) returns int ensures x is not null implies result is not null as x * 2;
            model m grain id tested c > 0 because 'x' as
            with w grain id ensures a > 0 as (select id, a, b from s) select id, a, a - b as c from w;
            model n grain id ensures e > 1 as select id, c + 1 as e from m;
            model only_grain grain id as select id, twice(a) as f from s;"
        ),
    );
    let out = check();
    assert!(
        out.contains("contracts: 6 proven (75%), 1 conditional, 1 tested, 0 unproven\n"),
        "{out}"
    );
    assert!(out.contains("models with a contract other than `grain`: 2 of 3\n"), "{out}");
    let (site, json) = d.build();
    let counts = |v: &Value| ["proven", "conditional", "tested"].map(|k| v["contracts"][k].as_u64().unwrap());
    assert_eq!(counts(&json), [6, 1, 1]);
    assert_eq!((&json["models"], &json["models_with_more_than_grain"]), (&3.into(), &2.into()));
    assert_eq!(counts(find(&json["tables"], "m")), [3, 0, 1]);
    assert_eq!(counts(find(&json["tables"], "n")), [1, 1, 0]);
    assert_eq!(counts(find(&json["tables"], "only_grain")), [1, 0, 0]);
    assert_eq!(counts(find(&json["functions"], "twice")), [1, 0, 0]);
    assert_eq!(find(&json["tables"], "s")["contracts"], Value::Null);
    assert!(site["index.html"].contains("<dd>6 of 8 (75%)</dd>") && site["index.html"].contains("<dd>2 of 3</dd>"));
    assert!(site["tables/model.m.html"].contains("<dt>Proven contracts</dt><dd>3 of 4 (75%)</dd>"));
    assert!(!site["tables/source.s.html"].contains("Proven contracts"));

    // Rounded down, and no share without contracts
    let tested = (0..150).map(|i| format!(" ensures id = id + {i} - {i}")).collect::<String>();
    d.write(
        "a.sqpt",
        &format!("{source}model m grain id{tested} tested b > 0 because 'x' as select id, b from s;"),
    );
    let out = check();
    assert!(out.contains("contracts: 151 proven (99%), 0 conditional, 1 tested"), "{out}");
    d.write("a.sqpt", &format!("{source}function f(x int) returns int as x + 1;"));
    let out = check();
    assert!(
        out.contains("contracts: 0 proven, 0 conditional") && !out.contains("other than"),
        "{out}"
    );
    let (site, json) = d.build();
    assert_eq!((&json["models"], counts(&json)), (&0.into(), [0, 0, 0]));
    assert!(site["index.html"].contains("<td class=\"number\">no contracts</td>"));
    assert!(!site["index.html"].contains("other than"));
}

/// Uses a script in place of the command that opens the browser
#[cfg(unix)]
#[test]
fn opens_the_website() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dir::new("open");
    d.write(
        "a.sqpt",
        "source s from t (id int not null) grain id; model m grain id as select id from s;",
    );
    let opener = d.0.join("bin").join(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
    let script = |text: &str| {
        common::write(&opener, &format!("#!/bin/sh\n{text}\n"));
        fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let docs = |args: &[&str]| {
        common::result(
            Command::new(env!("CARGO_BIN_EXE_sqpt"))
                .arg("docs")
                .args(args)
                .current_dir(&d.0)
                .env("PATH", d.0.join("bin"))
                .output()
                .unwrap(),
        )
    };
    let opened = d.0.join("opened.txt");
    script("echo \"$#:$1\" > opened.txt");
    assert_eq!(docs(&[]).0, 0);
    assert!(!opened.exists());
    let (code, out) = docs(&["--open", "--out", "my site & more"]);
    assert!(code == 0 && !out.contains("cannot open"), "{out}");
    let index = d.0.join("my site & more/index.html");
    assert_eq!(fs::read_to_string(&opened).unwrap(), format!("1:{}\n", index.display()));

    // The website is there, so a missing browser is not an error
    script("exit 3");
    let (code, out) = docs(&["--open"]);
    assert!(code == 0 && out.contains("note: cannot open the web browser"), "{out}");
    fs::remove_file(&opener).unwrap();
    let (code, out) = docs(&["--open"]);
    assert!(code == 0 && out.contains("there is no `"), "{out}");

    // Nothing is opened if nothing was written
    fs::remove_file(&opened).unwrap();
    script("echo > opened.txt");
    d.write(
        "a.sqpt",
        "source s from t (id int) grain unknown; model m grain id as select id from s;",
    );
    assert_eq!(docs(&["--open"]).0, 1);
    assert!(!opened.exists());
}
