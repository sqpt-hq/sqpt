//! Draws diagrams as SVG, without any library

use super::html::escape;
use std::collections::{BTreeMap, BTreeSet};

/// Splits text into lines of at most `max` characters, and cuts it after `lines` lines
pub(super) fn wrap(s: &str, max: usize, lines: usize) -> Vec<String> {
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

pub(super) struct Node {
    pub(super) lines: [String; 2],
    /// Calculations, shown below the names
    pub(super) code: Vec<String>,
    pub(super) class: String,
    pub(super) href: String,
}

/// More boxes than this are hard to read
pub(super) const MAX_NODES: usize = 40;

/// The levels of everything before and after `here`, or only of what is next to it
pub(super) fn levels<K: Ord + Copy>(
    here: K,
    before: &dyn Fn(K) -> BTreeSet<K>,
    after: &dyn Fn(K) -> BTreeSet<K>,
    deep: bool,
) -> BTreeMap<K, i32> {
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
pub(super) fn graph<K: Ord + Copy>(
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
pub(super) fn draw<K: Ord + Copy>(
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
