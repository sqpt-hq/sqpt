//! Reads the CSV files of sources, as in RFC 4180, and compares them with the declarations.
//!
//! Beyond the RFC, lines can also end with LF, the text can start with a byte order mark, and an empty field without quotes is NULL.

use crate::eval::{Value, check_row, convert};
use crate::ir::*;
use sqpt_syntax::ast::Type;
use sqpt_syntax::{Diagnostic, Span};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The values become a part of the SQL, so files cannot be large
pub const MAX_ROWS: usize = 10_000;
pub const MAX_BYTES: usize = 1_000_000;
/// The number of problems shown for one file
const MAX_PROBLEMS: usize = 20;

#[derive(Debug, PartialEq)]
struct Field {
    text: String,
    quoted: bool,
    span: Span,
}

/// Splits a text into records. Stops at the first mistake, because the rest could be read in the wrong way
fn records(file: usize, text: &str) -> Result<Vec<Vec<Field>>, Diagnostic> {
    let b = text.as_bytes();
    let at = |start: usize, end: usize| Span { file, start, end };
    if let Some(i) = text.find('\0') {
        return Err(Diagnostic::new(
            at(i, i + 1),
            "the file contains a NUL character, which databases cannot save",
        ));
    }
    let mut i = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let (mut out, mut record) = (vec![], vec![]);
    while i < b.len() || !record.is_empty() {
        let start = i;
        let (mut value, quoted) = (String::new(), b.get(i) == Some(&b'"'));
        if quoted {
            i += 1;
            loop {
                let Some(n) = text[i..].find('"') else {
                    return Err(Diagnostic::new(at(start, start + 1), "this quoted value has no closing `\"`"));
                };
                value += &text[i..i + n];
                i += n + 1;
                if b.get(i) != Some(&b'"') {
                    break;
                }
                value.push('"');
                i += 1;
            }
        } else {
            i += text[i..].find([',', '\n', '\r', '"']).unwrap_or(text.len() - i);
            value += &text[start..i];
        }
        record.push(Field {
            text: value,
            quoted,
            span: at(start, i),
        });
        match b.get(i) {
            Some(b',') => {
                i += 1;
                continue;
            }
            None => {}
            Some(b'\n') => i += 1,
            Some(b'\r') if b.get(i + 1) == Some(&b'\n') => i += 2,
            Some(b'\r') => {
                return Err(Diagnostic::new(at(i, i + 1), "a line cannot end with only a carriage return (CR)")
                    .note("save the file with the line breaks of Unix (LF) or Windows (CRLF)"));
            }
            Some(_) if quoted => {
                return Err(Diagnostic::new(at(i, i + 1), "there is something after the closing `\"`")
                    .note("write a `\"` inside a quoted value twice, as in \"5\"\" pipe\""));
            }
            Some(_) => {
                return Err(Diagnostic::new(at(i, i + 1), "there is a `\"` in a value without quotes")
                    .note("put the whole value in quotes, and write a `\"` in it twice, as in \"5\"\" pipe\""));
            }
        }
        out.push(std::mem::take(&mut record));
    }
    Ok(out)
}

/// The value of a field, or how to write one
fn value(f: &Field, ty: Type, digits: Option<(u32, u32)>) -> Result<Value, String> {
    if f.text.is_empty() && !f.quoted {
        return Ok(Value::Null);
    }
    let form = match ty {
        Type::Text => return Ok(Value::Text(f.text.clone())),
        Type::Bool if f.text.eq_ignore_ascii_case("true") => return Ok(Value::Bool(true)),
        Type::Bool if f.text.eq_ignore_ascii_case("false") => return Ok(Value::Bool(false)),
        // `convert` has no rule for it
        Type::Bool => return Err("write `true` or `false`".into()),
        Type::Int => "write up to 18 digits without spaces or separators, such as 1200",
        Type::Decimal => "write up to 18 digits, and up to 9 decimal places after a `.`, without spaces or separators, such as 1200.5",
        Type::Date => "write a date that exists as YYYY-MM-DD, such as 2024-01-31",
        Type::Timestamp | Type::TimestampTz | Type::Float => unreachable!("checked when resolving"),
    };
    let v = convert(Value::Text(f.text.clone()), ty);
    if v == Value::Null {
        return Err(form.into());
    }
    if let (Value::Num(n), Some((all, places))) = (&v, digits) {
        let text = n.to_string();
        let before = text
            .trim_start_matches('-')
            .split('.')
            .next()
            .unwrap_or("")
            .trim_start_matches('0')
            .len();
        if n.scale() > places || before as u32 > all - places {
            return Err(format!(
                "`decimal({all}, {places})` has up to {} digits before the decimal point and {places} after it",
                all - places
            ));
        }
    }
    Ok(v)
}

fn name(c: &Col) -> String {
    format!("`{}`", c.name)
}

/// The position of each declared column in the header
fn header(rel: &Rel, file: usize, first: Option<&Vec<Field>>) -> Result<Vec<usize>, Vec<Diagnostic>> {
    let Some(first) = first else {
        let start = Span { file, start: 0, end: 0 };
        return Err(vec![Diagnostic::new(
            start,
            "the file is empty. The first line must have the names of the columns",
        )]);
    };
    let line = first[0].span.to(first[first.len() - 1].span);
    if let [one] = &first[..]
        && one.text.contains([';', '\t'])
    {
        return Err(vec![
            Diagnostic::new(line, "the columns are not separated with commas")
                .note("separate the values with commas, not with semicolons or tabs"),
        ]);
    }
    let (mut out, mut errors) = (vec![], vec![]);
    for c in &rel.cols {
        let mut found = (0..first.len()).filter(|i| first[*i].text.to_ascii_lowercase() == c.name);
        match (found.next(), found.next()) {
            (Some(i), None) => out.push(i),
            (Some(_), Some(j)) => errors.push(Diagnostic::new(first[j].span, format!("column {} is in the header twice", name(c)))),
            (None, _) => {
                let d = Diagnostic::new(
                    line,
                    format!("the file has no column {}, which source `{}` declares", name(c), rel.name),
                );
                let names: Vec<_> = first.iter().map(|f| f.text.as_str()).collect();
                errors.push(d.note(format!(
                    "the first line must have the names of the columns. It has: {}",
                    names.join(", ")
                )));
            }
        }
    }
    if errors.is_empty() { Ok(out) } else { Err(errors) }
}

type Cells = Vec<Vec<(Value, Span)>>;

/// Reads the values of a source
fn cells(rel: &Rel, file: usize, text: &str) -> Result<Cells, Vec<Diagnostic>> {
    let RelKind::Source { not_null, digits, .. } = &rel.kind else {
        unreachable!("a source")
    };
    let records = records(file, text).map_err(|e| vec![e])?;
    let places = header(rel, file, records.first())?;
    let (width, rows) = (records[0].len(), &records[1..]);
    if let Some(extra) = rows.get(MAX_ROWS) {
        return Err(vec![
            Diagnostic::new(
                extra[0].span,
                format!("the file has {} rows, but the limit is {MAX_ROWS}", rows.len()),
            )
            .note("load larger data into the database with another tool, and declare the table with `source name from schema.table`"),
        ]);
    }
    let (mut out, mut errors) = (vec![], vec![]);
    for row in rows {
        if row.len() != width {
            let span = row[0].span.to(row[row.len() - 1].span);
            errors.push(if row.len() == 1 && row[0].span.start == row[0].span.end {
                Diagnostic::new(span, "this line is empty. Remove it")
            } else {
                Diagnostic::new(
                    span,
                    format!("this row has {} values, but the header has {width} columns", row.len()),
                )
                .note("put a value that contains a comma in quotes, as in \"Tea, green\"")
            });
            continue;
        }
        let mut values = vec![];
        for (c, i) in places.iter().enumerate() {
            let (f, col) = (&row[*i], &rel.cols[c]);
            let v = value(f, col.ty, digits[c]).unwrap_or_else(|form| {
                let message = format!("the value of {} is not {}: '{}'", name(col), rel.type_text(c), f.text);
                errors.push(Diagnostic::new(f.span, message).note(form));
                Value::Null
            });
            if v == Value::Null && f.text.is_empty() && !f.quoted && not_null[c] {
                errors.push(
                    Diagnostic::new(
                        f.span,
                        format!("the value of {} is empty, but it is declared `not null`", name(col)),
                    )
                    .note("an empty field is NULL. For an empty text, write \"\""),
                );
            }
            values.push((v, f.span));
        }
        out.push(values);
    }
    if errors.is_empty() { Ok(out) } else { Err(errors) }
}

/// Finds rows that do not match the grain and the checks. Also returns the checks that only a database can decide
fn compare(p: &Program, r: RelId, cells: &Cells, text: &str) -> (Vec<Diagnostic>, Vec<usize>) {
    let rel = &p.rels[r];
    let RelKind::Source { grain, checks, .. } = &rel.kind else {
        unreachable!("a source")
    };
    let mut errors = vec![];
    if let Some(g) = grain {
        let mut seen: HashMap<Vec<&Value>, Span> = HashMap::new();
        for row in cells {
            let key: Vec<_> = g.iter().map(|c| &row[*c].0).collect();
            let at = row[g[0]].1;
            if let Some(first) = seen.get(&key) {
                let names: Vec<_> = g.iter().map(|c| rel.cols[*c].name.as_str()).collect();
                let values: Vec<_> = key.iter().map(|v| v.to_string()).collect();
                errors.push(
                    Diagnostic::new(at, format!("more than one row has {} = {}", names.join(", "), values.join(", "))).note(format!(
                        "the grain is `{}`, and the first of these rows is on line {}",
                        names.join(", "),
                        text[..first.start].matches('\n').count() + 1
                    )),
                );
            } else {
                seen.insert(key, at);
            }
        }
    }
    let mut undecided = vec![];
    for (i, check) in checks.iter().enumerate() {
        let column = check.columns().into_iter().map(|c| c.1).next().unwrap_or(0);
        for row in cells {
            let values: Vec<Value> = row.iter().map(|c| c.0.clone()).collect();
            match check_row(check, &values) {
                Some(true) => {}
                Some(false) => errors.push(Diagnostic::new(
                    row[column].1,
                    format!("this row does not match `check ({})`", p.condition_text(r, check)),
                )),
                None => {
                    undecided.push(i);
                    break;
                }
            }
        }
    }
    (errors, undecided)
}

fn csv_mut(p: &mut Program, r: RelId) -> &mut CsvFile {
    match &mut p.rels[r].kind {
        RelKind::Source { csv: Some(f), .. } => f,
        _ => unreachable!("a source with a file"),
    }
}

/// Reads the files of all sources. `find` gives the index and the text of a file, or why it cannot be read
pub fn load<'a>(p: &mut Program, find: impl Fn(&CsvFile) -> Result<(usize, &'a str), String>) -> Vec<Diagnostic> {
    let mut errors = vec![];
    let mut loaded: HashMap<RelId, Cells> = HashMap::new();
    let mut add = |mut found: Vec<Diagnostic>| {
        found.sort_by_key(|d| d.span.start);
        let more = found.len().saturating_sub(MAX_PROBLEMS);
        found.truncate(MAX_PROBLEMS);
        if more > 0 {
            let last = found.pop().expect("not empty");
            found.push(last.note(format!("the file has {more} more problems")));
        }
        errors.extend(found);
    };
    for r in 0..p.rels.len() {
        let Some(csv) = p.rels[r].csv() else { continue };
        let (file, text) = match find(csv) {
            Ok(x) => x,
            Err(e) => {
                add(vec![Diagnostic::new(csv.span, e)]);
                continue;
            }
        };
        let cells = match cells(&p.rels[r], file, text) {
            Ok(x) => x,
            Err(e) => {
                add(e);
                continue;
            }
        };
        let (wrong, undecided) = compare(p, r, &cells, text);
        add(wrong);
        for i in &undecided {
            let RelKind::Source { checks, .. } = &p.rels[r].kind else {
                continue;
            };
            let w = Diagnostic::new(
                p.rels[r].span,
                format!(
                    "only the database can decide whether the file matches `check ({})`",
                    p.condition_text(r, &checks[*i])
                ),
            );
            p.warnings
                .push(w.note("`sqpt run` checks it, and `sqpt build` writes a test for it"));
        }
        let csv = csv_mut(p, r);
        csv.undecided = undecided;
        csv.rows = Arc::new(cells.iter().map(|row| row.iter().map(|c| c.0.clone()).collect()).collect());
        loaded.insert(r, cells);
    }
    for r in 0..p.rels.len() {
        let (Some(cells), RelKind::Source { references, .. }) = (loaded.get(&r), &p.rels[r].kind) else {
            continue;
        };
        let mut wrong = vec![];
        for (c, x) in references.iter().enumerate() {
            let Some((t, j)) = x else { continue };
            let Some(other) = loaded.get(t) else { continue };
            let known: HashSet<&Value> = other.iter().map(|row| &row[*j].0).collect();
            for (v, span) in cells.iter().map(|row| &row[c]) {
                if *v != Value::Null && !known.contains(v) {
                    let (rel, other) = (&p.rels[r], &p.rels[*t]);
                    wrong.push(Diagnostic::new(
                        *span,
                        format!(
                            "{v} is not in `{} ({})`, which {} references",
                            other.name,
                            other.cols[*j].name,
                            name(&rel.cols[c])
                        ),
                    ));
                }
            }
        }
        add(wrong);
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Result<Vec<Vec<(String, bool)>>, String> {
        let all = records(0, s).map_err(|e| e.message)?;
        Ok(all
            .into_iter()
            .map(|r| r.into_iter().map(|f| (f.text, f.quoted)).collect())
            .collect())
    }

    #[test]
    fn rfc_4180() {
        let plain = |rows: &[&[&str]]| -> Result<Vec<Vec<(String, bool)>>, String> {
            Ok(rows.iter().map(|r| r.iter().map(|s| (s.to_string(), false)).collect()).collect())
        };
        // With or without a line break at the end
        assert_eq!(texts("a,b\r\n1,2\r\n"), plain(&[&["a", "b"], &["1", "2"]]));
        assert_eq!(texts("a,b\n1,2"), plain(&[&["a", "b"], &["1", "2"]]));
        assert_eq!(texts("\u{feff}a\n"), plain(&[&["a"]]));
        // Spaces are a part of the value
        assert_eq!(texts("a , b\n,"), plain(&[&["a ", " b"], &["", ""]]));
        assert_eq!(texts("a\n\nb"), plain(&[&["a"], &[""], &["b"]]));
        assert_eq!(texts(""), plain(&[]));
        let quoted = texts("\"a\"\"b\",\"x,\r\ny\",\"\"\n").unwrap();
        assert_eq!(quoted, [[("a\"b".into(), true), ("x,\r\ny".into(), true), (String::new(), true)]]);
        for (s, message) in [
            ("a\n\"b", "no closing"),
            ("\"a\"b", "after the closing"),
            ("\"a\" ,b", "after the closing"),
            ("a\"b", "without quotes"),
            ("a\rb", "carriage return"),
            ("a\0", "NUL"),
        ] {
            assert!(texts(s).unwrap_err().contains(message), "{s:?}");
        }
    }
}
