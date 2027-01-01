//! Shows errors that point to a line and a column.

use sqpt_syntax::{Diagnostic, SourceFile, Span};

/// Replaces the characters that could change the terminal or the order of the text, such as the start of an escape sequence
pub fn plain(s: &str) -> String {
    let hidden = |c: char| {
        // The others change the direction of the text after them
        (c.is_control() && !matches!(c, '\n' | '\t')) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    s.chars().map(|c| if hidden(c) { '\u{fffd}' } else { c }).collect()
}

/// The width in a terminal. Full-width characters take 2 columns
pub fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd => 2,
            _ => 1,
        })
        .sum()
}

/// The line in question, and the indentation for the notes below it
pub fn snippet(files: &[SourceFile], span: Span) -> (String, String) {
    let f = &files[span.file];
    let start = span.start.min(f.text.len());
    let line_start = f.text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_no = f.text[..start].matches('\n').count() + 1;
    let line = f.text[line_start..].lines().next().unwrap_or("");
    let before = &f.text[line_start..start];
    let end = span.end.clamp(start, line_start + line.len().max(start - line_start));
    let marks = width(&f.text[start..end]).max(1);
    let gutter = " ".repeat(line_no.to_string().len());
    let tabs = |s: &str| s.replace('\t', "    ");
    let s = format!(
        "{gutter}--> {}:{line_no}:{}\n{gutter} |\n{line_no} | {}\n{gutter} | {}{}",
        f.name,
        before.chars().count() + 1,
        tabs(line),
        " ".repeat(width(&tabs(before))),
        "^".repeat(marks)
    );
    (s, gutter)
}

pub fn diagnostic(level: &str, files: &[SourceFile], d: &Diagnostic) -> String {
    let (at, gutter) = snippet(files, d.span);
    let mut s = format!("{level}: {}\n{at}", d.message);
    for n in &d.notes {
        for (i, l) in n.lines().enumerate() {
            s += &format!("\n{gutter} {} {l}", if i == 0 { "=" } else { " " });
        }
    }
    s + "\n"
}

/// A small table
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let w: Vec<usize> = (0..header.len())
        .map(|i| rows.iter().map(|r| width(&r[i])).chain([width(header[i])]).max().unwrap())
        .collect();
    let line = |cells: Vec<&str>| {
        let v: Vec<_> = cells
            .iter()
            .zip(&w)
            .map(|(c, w)| format!("{c}{}", " ".repeat(w - width(c))))
            .collect();
        format!("  {}", v.join(" | ")).trim_end().to_string()
    };
    let mut out = vec![
        line(header.to_vec()),
        format!("  {}", w.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("-+-")),
    ];
    out.extend(rows.iter().map(|r| line(r.iter().map(String::as_str).collect())));
    if rows.is_empty() {
        out.push("  (0 rows)".into());
    }
    out.join("\n")
}
