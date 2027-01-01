//! Small parts of HTML

use sqpt_core::NAME;

pub(super) fn escape(s: &str) -> String {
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
pub(super) fn url(s: &str) -> String {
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

pub(super) fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `root` is the way from the page to the top directory
pub(super) fn page(root: &str, title: &str, site: &str, body: &str) -> String {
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
<link rel=\"icon\" type=\"image/svg+xml\" href=\"{root}icon.svg\">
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
