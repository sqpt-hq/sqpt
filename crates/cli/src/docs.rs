//! Writes the documentation as a static site: HTML, CSS, and `catalog.json` with the same information.
//!
//! The pages are complete without scripts and load nothing from other sites, so they work on any web server and as local files.
//! The same input gives the same output, so that changes can be reviewed.

use crate::catalog::{Catalog, Column, ColumnDoc, FunctionDoc, Statement, Status, Step, TableDoc, WithDoc, one_row};
use sqpt_core::NAME;
use sqpt_core::ir::RelId;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Error, ErrorKind};
use std::path::Path;

const CSS: &str = include_str!("docs.css");

/// Hides the rows of the index that do not contain every word. Without scripts, only the search box is missing
const SEARCH: &str = "<script>
const box = document.querySelector('input[type=search]'), none = document.getElementById('none');
box.hidden = false;
box.addEventListener('input', () => {
  const words = box.value.toLowerCase().split(/\\s+/);
  let found = 0;
  for (const row of document.querySelectorAll('[data-search]')) {
    row.hidden = !words.every(w => row.dataset.search.includes(w));
    found += !row.hidden;
  }
  for (const s of document.querySelectorAll('section')) s.hidden = !s.querySelector('[data-search]:not([hidden])');
  none.hidden = found > 0;
});
</script>
";

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&quot;",
            '\'' => out += "&#39;",
            c => out.push(c),
        }
    }
    out
}

/// A path or an anchor in a link
fn url(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `root` is the way from the page to the top directory
fn page(root: &str, title: &str, site: &str, body: &str) -> String {
    let title = if title == site {
        title.to_string()
    } else {
        format!("{title} - {site}")
    };
    format!(
        "<!doctype html>
<html lang=\"en\">
<head>
<meta charset=\"utf-8\">
<meta name=\"generator\" content=\"{NAME}\">
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">
<title>{}</title>
<link rel=\"stylesheet\" href=\"{root}style.css\">
</head>
<body>
<header class=\"site\"><nav><a class=\"title\" href=\"{root}index.html\">{}</a><a href=\"{root}lineage.html\">Lineage</a></nav></header>
<main>
{body}</main>
</body>
</html>
",
        escape(&title),
        escape(site)
    )
}

fn description(d: Option<&str>) -> String {
    match d {
        Some(d) => format!("<p class=\"description\">{}</p>\n", escape(d)),
        None => "<p class=\"none\">No description</p>\n".into(),
    }
}

fn statements<'a>(list: impl Iterator<Item = &'a Statement>) -> String {
    let mut out = String::new();
    for s in list {
        let why = match &s.status {
            Status::Conditional(tests) => format!("Holds if these tests pass: {}", tests.join("; ")),
            Status::Tested(why) => format!("Not proven, because: {why}"),
            _ => String::new(),
        };
        let label = match s.status {
            Status::Proven => "Proven",
            Status::Conditional(_) => "Proven if tests pass",
            Status::Tested(_) => "Checked by a test",
            Status::Declared => "Declared",
        };
        out += &format!("<li>{} <span class=\"status {}\">{label}</span>", escape(&s.text), s.status.name());
        if !why.is_empty() {
            out += &format!("<span class=\"why\">{}</span>", escape(&why));
        }
        out += "</li>\n";
    }
    if out.is_empty() {
        out
    } else {
        format!("<ul class=\"known\">\n{out}</ul>\n")
    }
}

const LEGEND: &str = "<p class=\"note\"><b>Proven</b>: holds for any data that matches the declarations of the sources. \
<b>Proven if tests pass</b>: the proof uses a statement that is only checked by a test. \
<b>Checked by a test</b>: held for the data when the test ran. \
<b>Declared</b>: stated about a table of the database, and checked by <code>sqpt run</code>.</p>\n";

/// Splits text into lines of at most `max` characters, and cuts it after `lines` lines
fn wrap(s: &str, max: usize, lines: usize) -> Vec<String> {
    let (mut out, mut line, mut width) = (vec![], String::new(), 0);
    // Characters outside ASCII are about twice as wide
    let size = |s: &str| s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>();
    for word in s.split_whitespace() {
        if width > 0 && width + 1 + size(word) > max {
            out.push(std::mem::take(&mut line));
            width = 0;
        } else if width > 0 {
            line.push(' ');
            width += 1;
        }
        for c in word.chars() {
            let w = if c.is_ascii() { 1 } else { 2 };
            if width + w > max {
                out.push(std::mem::take(&mut line));
                width = 0;
            }
            line.push(c);
            width += w;
        }
    }
    out.push(line);
    if out.len() > lines {
        out.truncate(lines);
        let last = out.last_mut().expect("at least one line");
        while size(last) + 1 > max {
            last.pop();
        }
        last.push('…');
    }
    out
}

/// The id of a query in `with` on the page of its model. No column has a colon in its name
fn with_id(name: &str) -> String {
    format!("with:{name}")
}

fn with_href(name: &str) -> String {
    format!("#{}", url(&with_id(name)))
}

struct Node {
    lines: [String; 2],
    /// Calculations, shown below the names
    code: Vec<String>,
    class: String,
    href: String,
}

/// More boxes than this are hard to read
const MAX_NODES: usize = 40;

/// The levels of everything before and after `here`, or only of what is next to it
fn levels<K: Ord + Copy>(here: K, before: &dyn Fn(K) -> BTreeSet<K>, after: &dyn Fn(K) -> BTreeSet<K>, deep: bool) -> BTreeMap<K, i32> {
    let reach = |next: &dyn Fn(K) -> BTreeSet<K>| {
        // The longest way from `here`, so that every line goes in one direction
        let mut level = BTreeMap::from([(here, 0i32)]);
        let mut now = BTreeSet::from([here]);
        for n in 1.. {
            now = now.iter().flat_map(|k| next(*k)).collect();
            level.extend(now.iter().map(|k| (*k, n)));
            if now.is_empty() || !deep {
                break;
            }
        }
        level
    };
    let mut level: BTreeMap<K, i32> = reach(before).into_iter().map(|(k, n)| (k, -n)).collect();
    level.extend(reach(after));
    level
}

/// Draws what comes before and after `here`, from left to right. `before` and `node` say whether to go through each query in
/// `with` of this model
fn graph<K: Ord + Copy>(
    here: K,
    before: &dyn Fn(K, bool) -> BTreeSet<K>,
    after: &dyn Fn(K) -> BTreeSet<K>,
    node: &dyn Fn(K, bool) -> Node,
    label: &str,
) -> String {
    let mut out = String::new();
    // With less detail if there are too many boxes
    for (with, deep, note) in [
        (true, true, ""),
        (
            false,
            true,
            "The queries in <code>with</code> are not shown, because there are many boxes.",
        ),
        (false, false, "Only the closest ones are shown, because there are many."),
    ] {
        let before = |k: K| before(k, with);
        let level = levels(here, &before, after, deep);
        if level.len() == 1 {
            break;
        }
        if level.len() <= MAX_NODES || !deep {
            out = draw(&level, Some(here), &before, &|k| node(k, with), label);
            if !note.is_empty() {
                out += &format!("<p class=\"note\">{note}</p>\n");
            }
            break;
        }
    }
    out
}

/// Draws boxes in columns by their level, with lines from what comes before each one
fn draw<K: Ord + Copy>(
    level: &BTreeMap<K, i32>,
    here: Option<K>,
    before: &dyn Fn(K) -> BTreeSet<K>,
    node: &dyn Fn(K) -> Node,
    label: &str,
) -> String {
    let first = *level.values().min().expect("not empty");
    let mut layers: Vec<Vec<K>> = vec![vec![]; (level.values().max().expect("not empty") - first + 1) as usize];
    for (k, n) in level {
        layers[(n - first) as usize].push(*k);
    }
    let (w, gap_x, gap_y) = (220, 40, 14);
    // Each box is as high as its calculations need
    let nodes: BTreeMap<K, (Node, Vec<String>)> = level
        .keys()
        .map(|k| {
            let n = node(*k);
            let mut code: Vec<_> = n.code.iter().take(3).flat_map(|c| wrap(c, 29, 5)).collect();
            if n.code.len() > 3 {
                code.push("…".into());
            }
            (*k, (n, code))
        })
        .collect();
    let high = |k: &K| match nodes[k].1.len() as i32 {
        0 => 44,
        n => 52 + 15 * n,
    };
    let total = |layer: &[K]| layer.iter().map(|k| high(k) + gap_y).sum::<i32>() - gap_y;
    let height = layers.iter().map(|l| total(l)).max().expect("not empty") + 4;
    let mut at: BTreeMap<K, (i32, i32)> = BTreeMap::new();
    for (x, layer) in layers.iter_mut().enumerate() {
        // Near the average height of what comes before, so that fewer lines cross
        layer.sort_by_key(|k| {
            let from: Vec<i32> = before(*k).iter().filter_map(|b| Some(at.get(b)?.1 + high(b) / 2)).collect();
            from.iter().sum::<i32>() / from.len().max(1) as i32
        });
        let mut y = (height - total(layer)) / 2;
        for k in layer.iter() {
            at.insert(*k, (2 + x as i32 * (w + gap_x), y));
            y += high(k) + gap_y;
        }
    }
    let mut body = String::new();
    for (k, (x, y)) in &at {
        for (a, b) in before(*k).iter().filter_map(|b| at.get(b).map(|p| (p.0, p.1 + high(b) / 2))) {
            // Lines go only to the right. Others are part of a longer way that was cut
            if a < *x {
                let (x1, y1, y2, mid) = (a + w, b, y + high(k) / 2, (a + w + x) / 2);
                body += &format!("<path d=\"M{x1} {y1}C{mid} {y1} {mid} {y2} {x} {y2}\"/>\n");
            }
        }
    }
    for (k, (x, y)) in &at {
        let (n, code) = &nodes[k];
        let h = high(k);
        let class = if Some(*k) == here {
            format!("{} here", n.class)
        } else {
            n.class.clone()
        };
        let fit = |s: &str, max: usize| wrap(s, max, 1).remove(0);
        body += &format!(
            "<a href=\"{}\"><g class=\"{class}\"><title>{}</title><rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"5\"/>",
            n.href,
            escape(&[&n.lines[..], &n.code[..]].concat().join("\n"))
        );
        body += &format!(
            "<text x=\"{0}\" y=\"{1}\">{2}</text><text class=\"small\" x=\"{0}\" y=\"{3}\">{4}</text>",
            x + 10,
            y + 19,
            escape(&fit(&n.lines[0], 26)),
            y + 35,
            escape(&fit(&n.lines[1], 32))
        );
        for (i, line) in code.iter().enumerate() {
            body += &format!(
                "<text class=\"code\" x=\"{}\" y=\"{}\">{}</text>",
                x + 10,
                y + 55 + 15 * i as i32,
                escape(line)
            );
        }
        body += "</g></a>\n";
    }
    let width = layers.len() as i32 * (w + gap_x) - gap_x + 4;
    format!(
        "<div class=\"graph\"><svg width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"group\" aria-label=\"{}\">\n{body}</svg></div>\n",
        escape(label)
    )
}

/// Writes the pages in `tables/` and `functions/`, which are one level below the top
struct Pages<'a> {
    c: &'a Catalog,
}

impl Pages<'_> {
    fn table_link(&self, r: RelId) -> String {
        let t = &self.c.tables[&r];
        format!("<a href=\"../{}\">{}</a>", url(&t.page), escape(&t.name))
    }
    fn column_href(&self, (r, c): Column) -> String {
        let t = &self.c.tables[&r];
        format!("../{}#{}", url(&t.page), url(&t.columns[c].name))
    }
    fn column_link(&self, x: Column) -> String {
        let name = format!("{}.{}", self.c.tables[&x.0].name, self.c.column(x).name);
        format!("<a href=\"{}\">{}</a>", self.column_href(x), escape(&name))
    }
    fn tables(&self, v: &BTreeSet<RelId>) -> String {
        v.iter().map(|r| self.table_link(*r)).collect::<Vec<_>>().join(", ")
    }
    fn columns(&self, v: &BTreeSet<Column>) -> String {
        v.iter().map(|x| self.column_link(*x)).collect::<Vec<_>>().join(", ")
    }
    fn functions(&self, v: &BTreeSet<usize>) -> String {
        let link = |f: &FunctionDoc| format!("<a href=\"../{}\">{}</a>", url(&f.page), escape(&f.name));
        v.iter().map(|f| link(&self.c.functions[*f])).collect::<Vec<_>>().join(", ")
    }

    fn column(&self, t: &TableDoc, i: usize, c: &ColumnDoc) -> String {
        let users = c.users();
        let key = t.grain.as_ref().is_some_and(|g| g.contains(&c.name));
        let mut s = format!(
            "<details class=\"column\" id=\"{0}\"><summary><span class=\"name\">{0}{1}</span><span>{2}</span><span class=\"about\">{3}</span><span class=\"uses\">{4}</span></summary>\n<div>\n",
            escape(&c.name),
            if key {
                " <span class=\"key\">identifies the row</span>"
            } else {
                ""
            },
            c.ty,
            c.description
                .as_ref()
                .map_or("<span class=\"none\">No description</span>".into(), |d| escape(&d.text)),
            if users.is_empty() {
                "not used".into()
            } else {
                format!("used by {}", count(users.len(), "model", "models"))
            }
        );
        if let Some(from) = c.description.as_ref().and_then(|d| d.from) {
            s += &format!("<p class=\"note\">The description is from {}</p>\n", self.column_link(from));
        }
        if !c.known.is_empty() {
            s += &format!("<h3>What is known</h3>\n{}", statements(c.known.iter()));
        }
        if !c.calculation.is_empty() {
            s += "<h3>Calculation</h3>\n";
            s.extend(c.calculation.iter().map(|x| format!("<pre>{}</pre>\n", escape(&x.text()))));
        }
        let mut rows = String::new();
        let mut row = |name: &str, value: String| {
            if !value.is_empty() {
                rows += &format!("<dt>{name}</dt><dd>{value}</dd>\n");
            }
        };
        row("Comes from", self.columns(&c.from));
        if c.origins != c.from {
            row("Starts at", self.columns(&c.origins));
        }
        row("Used to calculate", self.columns(&c.to));
        row("Used to choose, join or group rows in", self.tables(&c.filters));
        if !rows.is_empty() {
            s += &format!("<h3>Lineage</h3>\n<dl class=\"facts\">\n{rows}</dl>\n");
        }
        s += &graph(
            (t.id, i),
            &|x, with| match t.with.get(&x.0) {
                Some(w) => w.columns[x.1].inside.from.clone(),
                None if with && x.0 == t.id => t.inside[x.1].from.clone(),
                None => self.c.column(x).from.clone(),
            },
            &|x| self.c.column(x).to.clone(),
            &|x, with| match t.with.get(&x.0) {
                Some(w) => Node {
                    lines: [w.columns[x.1].name.clone(), format!("{} (with)", w.name)],
                    code: w.columns[x.1].inside.code.clone(),
                    class: "with".into(),
                    href: with_href(&w.name),
                },
                None => Node {
                    lines: [self.c.column(x).name.clone(), self.c.tables[&x.0].name.clone()],
                    code: match with && x.0 == t.id {
                        true => t.inside[x.1].code.clone(),
                        false => self.c.column(x).calculation.iter().map(Step::text).collect(),
                    },
                    class: self.c.tables[&x.0].kind.into(),
                    href: self.column_href(x),
                },
            },
            &format!("Lineage of {}", c.name),
        );
        s + "</div>\n</details>\n"
    }

    fn with(&self, t: &TableDoc, w: &WithDoc) -> String {
        let mut s = format!(
            "<details class=\"column\" id=\"{}\"><summary><span class=\"name\">{}</span><span></span><span class=\"about\">{}</span><span class=\"uses\">{}</span></summary>\n<div>\n",
            escape(&with_id(&w.name)),
            escape(&w.name),
            match &w.description {
                Some(d) => escape(d),
                None => "<span class=\"none\">No description</span>".into(),
            },
            count(w.columns.len(), "column", "columns")
        );
        if let Some(g) = &w.grain {
            s += &format!("<p>{}</p>\n", escape(&one_row(g)));
        }
        s += &statements(w.statements.iter().filter(|s| !s.code.starts_with("grain ")));
        s += "<div class=\"scroll\"><table>\n<tr><th>Column</th><th>Type</th><th>Description</th><th>What is known</th><th>Comes from</th><th>Calculation</th></tr>\n";
        for c in &w.columns {
            let from = c.inside.from.iter().map(|x| match t.with.get(&x.0) {
                Some(w) => {
                    let name = format!("{}.{}", w.name, w.columns[x.1].name);
                    format!("<a href=\"{}\">{}</a>", with_href(&w.name), escape(&name))
                }
                None => self.column_link(*x),
            });
            let code = c.inside.code.iter().map(|x| format!("<code>{}</code>", escape(x)));
            s += &format!(
                "<tr><td class=\"name\">{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                escape(&c.name),
                c.ty,
                escape(c.description.as_deref().unwrap_or("")),
                statements(c.known.iter()),
                from.collect::<Vec<_>>().join(", "),
                code.collect::<Vec<_>>().join("<br>")
            );
        }
        s + "</table></div>\n</div>\n</details>\n"
    }

    fn table(&self, t: &TableDoc) -> String {
        let mut s = format!(
            "<span class=\"kind {0}\">{0}</span>\n<h1>{1}</h1>\n{2}<dl class=\"facts\">\n",
            t.kind,
            escape(&t.name),
            description(t.description.as_deref())
        );
        let mut row = |name: &str, value: String| {
            if !value.is_empty() {
                s += &format!("<dt>{name}</dt><dd>{value}</dd>\n");
            }
        };
        let rows = t.grain.as_ref().map_or("Not known what one row is".into(), |g| escape(&one_row(g)));
        row("Rows", rows);
        row(
            "In the database",
            format!(
                "<code>{}</code>{}",
                escape(&t.database_name),
                t.storage.map_or(String::new(), |s| format!(" ({s})"))
            ),
        );
        row("Defined in", format!("<code>{}</code>", escape(&t.file)));
        row("Reads", self.tables(&t.reads));
        let direct = t.read_by.len();
        row(
            "Used by",
            match direct {
                0 => "no model".into(),
                n => format!("{}: {}", count(n, "model", "models"), self.tables(&t.read_by)),
            },
        );
        if t.affects.len() > direct {
            let further = t.affects.difference(&t.read_by).copied().collect::<BTreeSet<_>>();
            row(
                "Also affects",
                format!("{}: {}", count(further.len(), "model", "models"), self.tables(&further)),
            );
        }
        row("Functions", self.functions(&t.functions));
        s += "</dl>\n";
        if !t.statements.is_empty() {
            s += &format!("<h2>What is known</h2>\n{}{LEGEND}", statements(t.statements.iter()));
        }
        let lineage = graph(
            t.id,
            &|r, with| match t.with.get(&r) {
                Some(w) => w.reads.clone(),
                None if with && r == t.id => t.reads_inside.clone(),
                None => self.c.tables[&r].reads.clone(),
            },
            &|r| self.c.tables[&r].read_by.clone(),
            &|r, _| {
                if let Some(w) = t.with.get(&r) {
                    return Node {
                        lines: [w.name.clone(), "with".into()],
                        code: vec![],
                        class: "with".into(),
                        href: with_href(&w.name),
                    };
                }
                let t = &self.c.tables[&r];
                Node {
                    lines: [t.name.clone(), t.kind.into()],
                    code: vec![],
                    class: t.kind.into(),
                    href: format!("../{}", url(&t.page)),
                }
            },
            &format!("Tables before and after {}", t.name),
        );
        if !lineage.is_empty() {
            s += &format!("<h2>Lineage</h2>\n{lineage}<p class=\"note\"><a href=\"../lineage.html\">Lineage of all tables</a></p>\n");
        }
        s += "<h2>Columns</h2>\n<p class=\"note\">Open a column to see what is known about it and where it comes from. \
In the lineage, a box shows how the column is calculated. A model column without a calculation is passed on unchanged. Dashed boxes are queries in <code>with</code>.</p>\n";
        s.extend(t.columns.iter().enumerate().map(|(i, c)| self.column(t, i, c)));
        if !t.with.is_empty() {
            s +=
                "<h2>Queries in <code>with</code></h2>\n<p class=\"note\">The steps inside this model. They are not in the database.</p>\n";
            s.extend(t.with.values().map(|w| self.with(t, w)));
        }
        if let Some(sql) = &t.sql {
            s += &format!(
                "<h2>SQL</h2>\n<details><summary>Show the SQL</summary>\n<pre>{}</pre>\n</details>\n",
                escape(sql)
            );
        }
        // A link to a column opens it
        s + "<script>
const open = () => { const c = document.getElementById(decodeURIComponent(location.hash.slice(1))); if (c) { c.open = true; c.scrollIntoView(); } };
addEventListener('hashchange', open);
open();
</script>
"
    }

    fn function(&self, f: &FunctionDoc) -> String {
        let mut s = format!(
            "<span class=\"kind function\">function</span>\n<h1>{}</h1>\n{}<dl class=\"facts\">\n<dt>Defined in</dt><dd><code>{}</code></dd>\n",
            escape(&f.name),
            description(f.description.as_deref()),
            escape(&f.file)
        );
        let (models, functions) = (self.tables(&f.models), self.functions(&f.functions));
        let users: Vec<_> = [models, functions].into_iter().filter(|x| !x.is_empty()).collect();
        s += &match users.is_empty() {
            true => "<dt>Used by</dt><dd>nothing</dd>\n</dl>\n".to_string(),
            false => format!(
                "<dt>Used by</dt><dd>{}</dd>\n<dt>Called in</dt><dd>{}</dd>\n</dl>\n",
                users.join(", "),
                count(f.calls, "place", "places")
            ),
        };
        s += "<h2>Parameters and result</h2>\n<div class=\"scroll\"><table>\n<tr><th>Name</th><th>Type</th><th>Description</th></tr>\n";
        for (name, ty, d) in &f.params {
            s += &format!(
                "<tr><td class=\"name\">{}</td><td>{ty}</td><td>{}</td></tr>\n",
                escape(name),
                escape(d.as_deref().unwrap_or(""))
            );
        }
        s += "</table></div>\n";
        if !f.statements.is_empty() {
            s += &format!("<h2>What is known</h2>\n{}{LEGEND}", statements(f.statements.iter()));
        }
        s + &format!("<h2>Calculation</h2>\n<pre>{}</pre>\n", escape(&f.calculation))
    }
}

/// All tables, from the sources on the left to the last models on the right
fn lineage(c: &Catalog) -> String {
    let mut level: BTreeMap<RelId, i32> = BTreeMap::new();
    // Tables are in dependency order
    for t in c.tables.values() {
        let n = t.reads.iter().map(|r| level[r] + 1).max().unwrap_or(0);
        level.insert(t.id, n);
    }
    let node = |r: RelId| {
        let t = &c.tables[&r];
        Node {
            lines: [t.name.clone(), t.kind.into()],
            code: vec![],
            class: t.kind.into(),
            href: url(&t.page),
        }
    };
    let diagram = match level.is_empty() {
        true => "<p class=\"none\">No tables</p>\n".into(),
        false => draw(&level, None, &|r| c.tables[&r].reads.clone(), &node, "Lineage of all tables"),
    };
    format!(
        "<h1>Lineage</h1>\n<p class=\"note\">From the sources on the left to the models that read them. Open a table to see the lineage of its columns.</p>\n{diagram}"
    )
}

fn index(c: &Catalog) -> String {
    let mut s = format!(
        "<h1>{}</h1>\n<p><input type=\"search\" aria-label=\"Search\" placeholder=\"Search names, columns and descriptions\" hidden></p>\n<p id=\"none\" class=\"none\" hidden>Nothing found</p>\n",
        escape(&c.title)
    );
    let row = |href: &str, name: &str, d: Option<&str>, middle: String, uses: usize, search: String| {
        format!(
            "<tr data-search=\"{}\"><td class=\"name\"><a href=\"{}\">{}</a></td><td>{}</td>{middle}<td class=\"number\">{uses}</td></tr>\n",
            escape(&search.to_lowercase()),
            url(href),
            escape(name),
            d.map_or("<span class=\"none\">No description</span>".into(), escape)
        )
    };
    for (title, kind) in [("Models", "model"), ("Sources", "source")] {
        let mut rows = String::new();
        for t in c.tables.values().filter(|t| t.kind == kind) {
            let mut search = format!("{} {} {}", t.name, t.database_name, t.description.as_deref().unwrap_or(""));
            for x in &t.columns {
                search += &format!(" {} {}", x.name, x.description.as_ref().map_or("", |d| &d.text));
            }
            let grain = t.grain.as_ref().map_or("not known".into(), |g| escape(&g.join(", ")));
            let middle = format!("<td>{grain}</td><td class=\"number\">{}</td>", t.columns.len());
            rows += &row(&t.page, &t.name, t.description.as_deref(), middle, t.read_by.len(), search);
        }
        if !rows.is_empty() {
            s += &format!(
                "<section><h2>{title}</h2>\n<div class=\"scroll\"><table>\n<thead><tr><th>Name</th><th>Description</th><th>One row for each</th><th class=\"number\">Columns</th><th class=\"number\">Used by</th></tr></thead>\n<tbody>\n{rows}</tbody></table></div></section>\n"
            );
        }
    }
    let mut rows = String::new();
    for f in &c.functions {
        let search = format!("{} {}", f.name, f.description.as_deref().unwrap_or(""));
        let uses = f.models.len() + f.functions.len();
        rows += &row(&f.page, &f.name, f.description.as_deref(), String::new(), uses, search);
    }
    if !rows.is_empty() {
        s += &format!(
            "<section><h2>Functions</h2>\n<div class=\"scroll\"><table>\n<thead><tr><th>Name</th><th>Description</th><th class=\"number\">Used by</th></tr></thead>\n<tbody>\n{rows}</tbody></table></div></section>\n"
        );
    }
    s + "<p class=\"note\">Used by: the number of models and functions that use it directly. The same information is in <a href=\"catalog.json\">catalog.json</a>.</p>\n"
        + SEARCH
}

/// The path and contents of each file
pub fn files(c: &Catalog) -> BTreeMap<String, String> {
    let pages = Pages { c };
    let json = serde_json::to_string_pretty(&c.json()).expect("a catalog has only text and numbers");
    let mut out = BTreeMap::from([
        ("index.html".to_string(), page("", &c.title, &c.title, &index(c))),
        ("lineage.html".into(), page("", "Lineage", &c.title, &lineage(c))),
        ("style.css".into(), CSS.into()),
        ("catalog.json".into(), json + "\n"),
    ]);
    for t in c.tables.values() {
        out.insert(t.page.clone(), page("../", &t.name, &c.title, &pages.table(t)));
    }
    for f in &c.functions {
        out.insert(f.page.clone(), page("../", &f.name, &c.title, &pages.function(f)));
    }
    out
}

/// Whether sqpt wrote the file
fn is_generated(path: &Path) -> std::io::Result<bool> {
    let mark = match path.extension().and_then(|x| x.to_str()) {
        Some("html") => format!("<meta name=\"generator\" content=\"{NAME}\">"),
        Some("css") => format!("/* generated by {NAME} */"),
        Some("json") => format!("{{\n  \"generator\": \"{NAME}\","),
        _ => return Ok(false),
    };
    let text = fs::read(path)?;
    let start = &text[..text.len().min(300)];
    Ok(start.windows(mark.len()).any(|w| w == mark.as_bytes()))
}

/// Writes the site, and removes the pages of tables and functions that no longer exist. Files of the user are never changed
pub fn write(out: &Path, files: &BTreeMap<String, String>) -> std::io::Result<()> {
    // Look at everything first, so that nothing is changed if there is a problem
    for name in files.keys() {
        let path = out.join(name);
        if path.exists() && !is_generated(&path)? {
            let what = format!(
                "{} was not written by {NAME}. Move it away, or choose another directory with --out",
                path.display()
            );
            return Err(Error::new(ErrorKind::AlreadyExists, what));
        }
    }
    let mut old = vec![];
    for dir in ["tables", "functions"] {
        let entries = match fs::read_dir(out.join(dir)) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for e in entries {
            let e = e?;
            if e.file_type()?.is_file() && is_generated(&e.path())? {
                old.push(e.path());
            }
        }
    }
    for path in old {
        fs::remove_file(path)?;
    }
    for (name, text) in files {
        let path = out.join(name);
        fs::create_dir_all(path.parent().expect("inside the directory"))?;
        fs::write(path, text)?;
    }
    Ok(())
}
