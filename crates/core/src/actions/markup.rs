//! A small, safe markup for the body of outgoing mail, so agents can format drafts.
//!
//! Blocks: `# `, `## `, `### ` headings, `- ` / `* ` bullet lists, `1. ` / `1) ` numbered
//! lists, paragraphs (separated by a blank line, single line breaks kept). Inline:
//! `**bold**`, `*italic*`, and the tags `<b>`, `<strong>`, `<i>`, `<em>`, `<u>`. A backslash
//! keeps the next `*`, `#`, `-` or `<` literal. Everything else is escaped: no other HTML gets
//! through. Markers without a closing partner stay as they are.
//!
//! `render` gives the HTML body and the plain-text alternative (markers removed).

use crate::util::normalize_newlines;

/// The rendered body: HTML (to put inside `<body>`) and the plain text of the same content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub html: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
enum Block {
    Heading(u8, String),
    Bullets(Vec<String>),
    Numbered(Vec<(String, String)>),
    Paragraph(Vec<String>),
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if !(1..=3).contains(&hashes) {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    let rest = rest.trim();
    (!rest.is_empty()).then_some((hashes as u8, rest))
}

fn bullet(line: &str) -> Option<&str> {
    let l = line.trim_start();
    l.strip_prefix("- ")
        .or_else(|| l.strip_prefix("* "))
        .or_else(|| l.strip_prefix("• "))
        .map(str::trim)
}

/// `(number, item)` for `12. item` or `12) item`.
fn numbered(line: &str) -> Option<(&str, &str)> {
    let l = line.trim_start();
    let digits = l.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let rest = &l[digits..];
    let rest = rest
        .strip_prefix(". ")
        .or_else(|| rest.strip_prefix(") "))?;
    Some((&l[..digits], rest.trim()))
}

fn blocks(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Paragraph(std::mem::take(para)));
        }
    };
    for line in text.split('\n') {
        if line.trim().is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        if let Some((level, h)) = heading(line) {
            flush(&mut para, &mut out);
            out.push(Block::Heading(level, h.to_string()));
        } else if let Some(item) = bullet(line) {
            flush(&mut para, &mut out);
            match out.last_mut() {
                Some(Block::Bullets(items)) => items.push(item.to_string()),
                _ => out.push(Block::Bullets(vec![item.to_string()])),
            }
        } else if let Some((n, item)) = numbered(line) {
            flush(&mut para, &mut out);
            match out.last_mut() {
                Some(Block::Numbered(items)) => items.push((n.to_string(), item.to_string())),
                _ => out.push(Block::Numbered(vec![(n.to_string(), item.to_string())])),
            }
        } else {
            para.push(line.trim_end().to_string());
        }
    }
    flush(&mut para, &mut out);
    out
}

fn escape_char(c: char, html: &mut String) {
    match c {
        '&' => html.push_str("&amp;"),
        '<' => html.push_str("&lt;"),
        '>' => html.push_str("&gt;"),
        '"' => html.push_str("&quot;"),
        '\'' => html.push_str("&#39;"),
        c => html.push(c),
    }
}

const TAGS: [(&str, &str); 5] = [
    ("strong", "strong"),
    ("b", "strong"),
    ("em", "em"),
    ("i", "em"),
    ("u", "u"),
];

/// The tag `<name>` at the start of `s` (any case): `(length, name, html tag)`.
fn open_tag(s: &str) -> Option<(usize, &'static str, &'static str)> {
    TAGS.iter().find_map(|(name, out)| {
        let t = format!("<{name}>");
        let b = s.as_bytes();
        (b.len() >= t.len() && b[..t.len()].eq_ignore_ascii_case(t.as_bytes())).then_some((
            t.len(),
            *name,
            *out,
        ))
    })
}

/// Byte offset of the `</name>` that closes a `<name>` opened before `s`, counting nested
/// `<name>` tags; ASCII case ignored.
fn matching_close(s: &str, name: &str) -> Option<usize> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let (h, o, c) = (s.as_bytes(), open.as_bytes(), close.as_bytes());
    let at =
        |i: usize, t: &[u8]| h.len() >= i + t.len() && h[i..i + t.len()].eq_ignore_ascii_case(t);
    let mut depth = 0usize;
    for i in 0..h.len() {
        if at(i, o) {
            depth += 1;
        } else if at(i, c) {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// The closing `*` of an italic span opened before `s`: not followed by another `*`, not
/// preceded by whitespace, and the span not empty.
fn italic_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.first()
        .is_none_or(|c| c.is_ascii_whitespace() || *c == b'*')
    {
        return None;
    }
    (1..b.len()).find(|&i| {
        b[i] == b'*'
            && !b[i - 1].is_ascii_whitespace()
            && b[i - 1] != b'\\'
            && b.get(i + 1) != Some(&b'*')
    })
}

/// The closing `**` of a bold span opened before `s`.
fn bold_end(s: &str) -> Option<usize> {
    if s.starts_with(char::is_whitespace) || s.is_empty() {
        return None;
    }
    let b = s.as_bytes();
    let i = (1..b.len().saturating_sub(1)).find(|&i| {
        b[i] == b'*' && b[i + 1] == b'*' && !b[i - 1].is_ascii_whitespace() && b[i - 1] != b'\\'
    })?;
    // `***` closes an italic span and the bold one: the bold one ends at the last two.
    Some(if b.get(i + 2) == Some(&b'*') {
        i + 1
    } else {
        i
    })
}

/// Inline markup of one line: `(html, text)`.
fn inline(s: &str, depth: u8) -> (String, String) {
    let mut html = String::with_capacity(s.len());
    let mut text = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().expect("not at the end");
        if c == '\\' {
            if let Some(n) = rest[1..]
                .chars()
                .next()
                .filter(|n| matches!(n, '*' | '#' | '-' | '<' | '\\'))
            {
                escape_char(n, &mut html);
                text.push(n);
                i += 1 + n.len_utf8();
                continue;
            }
        }
        // Nesting is bounded so hostile input cannot recurse deeply.
        if depth < 8 {
            if let Some(inner) = rest.strip_prefix("**") {
                if let Some(end) = bold_end(inner) {
                    let (h, t) = inline(&inner[..end], depth + 1);
                    html.push_str(&format!("<strong>{h}</strong>"));
                    text.push_str(&t);
                    i += 2 + end + 2;
                    continue;
                }
            } else if let Some(inner) = rest.strip_prefix('*') {
                if let Some(end) = italic_end(inner) {
                    let (h, t) = inline(&inner[..end], depth + 1);
                    html.push_str(&format!("<em>{h}</em>"));
                    text.push_str(&t);
                    i += 1 + end + 1;
                    continue;
                }
            } else if let Some((len, name, out)) = open_tag(rest) {
                let inner = &rest[len..];
                if let Some(end) = matching_close(inner, name) {
                    if end > 0 {
                        let (h, t) = inline(&inner[..end], depth + 1);
                        html.push_str(&format!("<{out}>{h}</{out}>"));
                        text.push_str(&t);
                        i += len + end + name.len() + 3;
                        continue;
                    }
                }
            }
        }
        escape_char(c, &mut html);
        text.push(c);
        i += c.len_utf8();
    }
    (html, text)
}

/// Renders the body. Its HTML has no `<html>`/`<body>`; its text ends without a line break.
pub fn render(body: &str) -> Rendered {
    let body = normalize_newlines(body);
    let mut html = String::new();
    let mut text: Vec<String> = Vec::new();
    for b in blocks(&body) {
        match b {
            Block::Heading(level, h) => {
                let (hh, ht) = inline(&h, 0);
                html.push_str(&format!("<h{level}>{hh}</h{level}>\n"));
                text.push(ht);
            }
            Block::Bullets(items) => {
                html.push_str("<ul>\n");
                let mut lines = Vec::new();
                for item in items {
                    let (h, t) = inline(&item, 0);
                    html.push_str(&format!("<li>{h}</li>\n"));
                    lines.push(format!("- {t}"));
                }
                html.push_str("</ul>\n");
                text.push(lines.join("\n"));
            }
            Block::Numbered(items) => {
                let start = items
                    .first()
                    .and_then(|(n, _)| n.parse::<u32>().ok())
                    .filter(|n| *n != 1);
                match start {
                    Some(n) => html.push_str(&format!("<ol start=\"{n}\">\n")),
                    None => html.push_str("<ol>\n"),
                }
                let mut lines = Vec::new();
                for (n, item) in items {
                    let (h, t) = inline(&item, 0);
                    html.push_str(&format!("<li>{h}</li>\n"));
                    lines.push(format!("{n}. {t}"));
                }
                html.push_str("</ol>\n");
                text.push(lines.join("\n"));
            }
            Block::Paragraph(lines) => {
                let rendered: Vec<(String, String)> = lines.iter().map(|l| inline(l, 0)).collect();
                let h: Vec<&str> = rendered.iter().map(|(h, _)| h.as_str()).collect();
                let t: Vec<&str> = rendered.iter().map(|(_, t)| t.as_str()).collect();
                html.push_str(&format!("<p>{}</p>\n", h.join("<br>")));
                text.push(t.join("\n"));
            }
        }
    }
    Rendered {
        html,
        text: text.join("\n\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(s: &str) -> String {
        render(s).html
    }

    #[test]
    fn plain_text_stays_as_before() {
        let r = render("Hallo Anna,\n\ndanke für die Mail.\nBis bald\n\nMarkus");
        assert_eq!(
            r.html,
            "<p>Hallo Anna,</p>\n<p>danke für die Mail.<br>Bis bald</p>\n<p>Markus</p>\n"
        );
        assert_eq!(
            r.text,
            "Hallo Anna,\n\ndanke für die Mail.\nBis bald\n\nMarkus"
        );
    }

    #[test]
    fn inline_formats() {
        let r =
            render("Das ist **wichtig**, *bitte* <u>bis Freitag</u> und <B>fett</B> <em>so</em>.");
        assert_eq!(
            r.html,
            "<p>Das ist <strong>wichtig</strong>, <em>bitte</em> <u>bis Freitag</u> und <strong>fett</strong> <em>so</em>.</p>\n"
        );
        assert_eq!(r.text, "Das ist wichtig, bitte bis Freitag und fett so.");
    }

    #[test]
    fn nested_inline() {
        assert_eq!(
            html("**fett und *kursiv***"),
            "<p><strong>fett und <em>kursiv</em></strong></p>\n"
        );
        assert_eq!(
            html("<u>**beides**</u>"),
            "<p><u><strong>beides</strong></u></p>\n"
        );
    }

    #[test]
    fn headings_and_lists() {
        // A blank line between items keeps one list.
        let r = render("# Titel\n## Unter\n### Klein\n#### keins\n\n- eins\n- **zwei**\n* drei\n\n1. a\n2) b\n\n3. c");
        assert_eq!(
            r.html,
            "<h1>Titel</h1>\n<h2>Unter</h2>\n<h3>Klein</h3>\n<p>#### keins</p>\n\
             <ul>\n<li>eins</li>\n<li><strong>zwei</strong></li>\n<li>drei</li>\n</ul>\n\
             <ol>\n<li>a</li>\n<li>b</li>\n<li>c</li>\n</ol>\n"
        );
        assert_eq!(
            r.text,
            "Titel\n\nUnter\n\nKlein\n\n#### keins\n\n- eins\n- zwei\n- drei\n\n1. a\n2. b\n3. c"
        );
    }

    #[test]
    fn numbered_list_keeps_its_start() {
        assert_eq!(
            html("3. drei\n4. vier"),
            "<ol start=\"3\">\n<li>drei</li>\n<li>vier</li>\n</ol>\n"
        );
    }

    #[test]
    fn list_right_after_a_paragraph_line() {
        assert_eq!(
            html("Punkte:\n- a\n- b\nDanach"),
            "<p>Punkte:</p>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n<p>Danach</p>\n"
        );
    }

    #[test]
    fn other_html_is_escaped() {
        assert_eq!(
            html("<script>alert(1)</script> <a href=\"x\">y</a> <u onclick=x>z</u>"),
            "<p>&lt;script&gt;alert(1)&lt;/script&gt; &lt;a href=&quot;x&quot;&gt;y&lt;/a&gt; &lt;u onclick=x&gt;z&lt;/u&gt;</p>\n"
        );
        // A tag cannot be smuggled through a format.
        assert_eq!(
            html("**<img src=x>**"),
            "<p><strong>&lt;img src=x&gt;</strong></p>\n"
        );
    }

    #[test]
    fn unmatched_and_ordinary_stars_stay() {
        assert_eq!(html("5 * 3 = 15"), "<p>5 * 3 = 15</p>\n");
        assert_eq!(html("**offen"), "<p>**offen</p>\n");
        assert_eq!(html("<u>offen"), "<p>&lt;u&gt;offen</p>\n");
        assert_eq!(html("a ** b ** c"), "<p>a ** b ** c</p>\n");
        assert_eq!(render("Preis: 10 €*").text, "Preis: 10 €*");
    }

    #[test]
    fn backslash_keeps_markers() {
        let r = render("\\*nicht kursiv\\* und \\# kein Titel\n\\- kein Punkt");
        assert_eq!(
            r.html,
            "<p>*nicht kursiv* und # kein Titel<br>- kein Punkt</p>\n"
        );
        assert_eq!(r.text, "*nicht kursiv* und # kein Titel\n- kein Punkt");
    }

    #[test]
    fn hostile_nesting_is_bounded() {
        let s = format!("{}x{}", "<u>".repeat(500), "</u>".repeat(500));
        let r = render(&s);
        assert!(r.html.starts_with("<p><u><u>"));
        assert!(!r.html.contains("<script"));
    }

    #[test]
    fn crlf_and_umlauts() {
        let r = render("Grüße\r\n\r\n**Ä**");
        assert_eq!(r.html, "<p>Grüße</p>\n<p><strong>Ä</strong></p>\n");
    }
}
