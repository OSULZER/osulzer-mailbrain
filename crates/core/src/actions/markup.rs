//! The small markup subset agents may use in mail text: `**bold**`, `*italic*`, the tags
//! `<b>`/`<strong>`, `<i>`/`<em>` and `<u>`, `#`/`##`/`###` heading lines, bullet lists
//! (`- `, `* `, `• `) and numbered lists (`1. `, `1) `). Everything else stays literal text.
//!
//! One pass per line builds both renderings, so the HTML part and the plain part always agree
//! on what was a marker and what was text. The plain part keeps list markers as written.

use super::compose::escape_html;

/// Agent text in both renderings: an HTML fragment of `<p>`, `<h1>`..`<h3>`, `<ul>` and `<ol>`
/// blocks, and the same text without the inline markers that were recognised.
pub(crate) struct Rendered {
    pub html: String,
    pub text: String,
}

/// The block being collected, as the HTML of its lines or items.
enum Block {
    None,
    Paragraph(Vec<String>),
    Bullets(Vec<String>),
    /// The first item's number as written, and the items.
    Numbered(String, Vec<String>),
}

/// `input` has `\n` line breaks only. Text without markup gives exactly one `<p>` per paragraph
/// with `<br>` between its lines, and an unchanged plain text.
pub(crate) fn render(input: &str) -> Rendered {
    let lines: Vec<&str> = input.split('\n').collect();
    // One numbered line alone is a sentence ("1. Mai ist Feiertag"), two in a row are a list.
    let in_numbered_list = |i: usize| {
        i.checked_sub(1)
            .is_some_and(|p| numbered(lines[p]).is_some())
            || lines.get(i + 1).is_some_and(|l| numbered(l).is_some())
    };
    let mut html = String::new();
    let mut text = String::new();
    let mut block = Block::None;
    for (i, line) in lines.iter().copied().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        if line.is_empty() {
            close(&mut block, &mut html);
        } else if let Some((level, title)) = heading(line) {
            close(&mut block, &mut html);
            let (h, t) = inline(title);
            html.push_str(&format!("<h{level}>{h}</h{level}>\n"));
            text.push_str(&t);
        } else if let Some(item) = bullet(line) {
            if !matches!(block, Block::Bullets(_)) {
                close(&mut block, &mut html);
                block = Block::Bullets(Vec::new());
            }
            let h = list_item(line, item, &mut text);
            if let Block::Bullets(items) = &mut block {
                items.push(h);
            }
        } else if let Some((number, item)) = numbered(line).filter(|_| in_numbered_list(i)) {
            if !matches!(block, Block::Numbered(..)) {
                close(&mut block, &mut html);
                block = Block::Numbered(number.to_string(), Vec::new());
            }
            let h = list_item(line, item, &mut text);
            if let Block::Numbered(_, items) = &mut block {
                items.push(h);
            }
        } else {
            // `\# Title` and `\- item` write a line that would otherwise be a heading or bullet.
            let escaped = line
                .strip_prefix('\\')
                .filter(|l| heading(l).is_some() || bullet(l).is_some());
            let (h, t) = inline(escaped.unwrap_or(line));
            if !matches!(block, Block::Paragraph(_)) {
                close(&mut block, &mut html);
                block = Block::Paragraph(Vec::new());
            }
            if let Block::Paragraph(lines) = &mut block {
                lines.push(h);
            }
            text.push_str(&t);
        }
    }
    close(&mut block, &mut html);
    Rendered { html, text }
}

/// Writes the collected block to `html` and starts over.
fn close(block: &mut Block, html: &mut String) {
    let items = |items: Vec<String>, html: &mut String| {
        for item in items {
            html.push_str(&format!("<li>{item}</li>\n"));
        }
    };
    match std::mem::replace(block, Block::None) {
        Block::None => {}
        Block::Paragraph(lines) => {
            if !lines.iter().all(|l| l.trim().is_empty()) {
                html.push_str(&format!("<p>{}</p>\n", lines.join("<br>")));
            }
        }
        Block::Bullets(list) => {
            html.push_str("<ul>\n");
            items(list, html);
            html.push_str("</ul>\n");
        }
        Block::Numbered(first, list) => {
            match first.parse::<u32>().ok().filter(|n| *n != 1) {
                Some(n) => html.push_str(&format!("<ol start=\"{n}\">\n")),
                None => html.push_str("<ol>\n"),
            }
            items(list, html);
            html.push_str("</ol>\n");
        }
    }
}

/// The HTML of a list line's `item` (the end of `line`); the plain text gets the line as
/// written, without the item's inline markers.
fn list_item(line: &str, item: &str, text: &mut String) -> String {
    let content = item.trim_end();
    let (h, t) = inline(content);
    text.push_str(&line[..line.len() - item.len()]);
    text.push_str(&t);
    text.push_str(&item[content.len()..]);
    h
}

/// One to three `#`, a space, then text: the level and the title.
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    if !(1..=3).contains(&level) {
        return None;
    }
    let rest = &line[level..];
    let title = rest.trim();
    (rest.starts_with(' ') && !title.is_empty()).then_some((level, title))
}

/// The item of a `- `, `* ` or `• ` line (may be indented): the rest of the line.
fn bullet(line: &str) -> Option<&str> {
    let l = line.trim_start();
    let item = ["- ", "* ", "• "]
        .iter()
        .find_map(|marker| l.strip_prefix(marker))?
        .trim_start();
    (!item.trim_end().is_empty()).then_some(item)
}

/// Number and item of a `12. item` or `12) item` line (may be indented).
fn numbered(line: &str) -> Option<(&str, &str)> {
    let l = line.trim_start();
    let digits = l.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&digits) {
        return None;
    }
    let rest = &l[digits..];
    let item = rest
        .strip_prefix(". ")
        .or_else(|| rest.strip_prefix(") "))?
        .trim_start();
    (!item.trim_end().is_empty()).then_some((&l[..digits], item))
}

enum Token {
    Char(char),
    /// A run of `len` stars. `close` and `open` hold the sizes (1 = em, 2 = strong) of the tags
    /// this run closes and opens, in the order they were matched; stars left over are literal.
    Stars {
        len: usize,
        close: Vec<usize>,
        open: Vec<usize>,
    },
    /// An opening or closing tag as written; literal unless matched. `kind` indexes `TAGS`.
    Tag {
        raw: String,
        closing: bool,
        kind: usize,
        matched: bool,
    },
}

/// The tags an agent may write, with their index into `TAG_HTML`.
const TAGS: [(&str, usize); 5] = [("u", 0), ("b", 1), ("strong", 1), ("i", 2), ("em", 2)];
const TAG_HTML: [&str; 3] = ["u", "strong", "em"];

/// A marker that may still be closed further right on the line: a star run with `stars` left,
/// or (`stars` 0) a tag of kind `tag`.
struct Opener {
    token: usize,
    stars: usize,
    tag: usize,
}

/// Open markers of one line, with a count per class so a closer that cannot match costs nothing.
#[derive(Default)]
struct Openers {
    stack: Vec<Opener>,
    /// Indexed by `class`: the three tag kinds, then one star, two stars, three or more.
    count: [usize; 6],
}

fn class(stars: usize, tag: usize) -> usize {
    if stars == 0 {
        tag
    } else {
        2 + stars.min(3)
    }
}

impl Openers {
    fn push(&mut self, token: usize, stars: usize, tag: usize) {
        self.count[class(stars, tag)] += 1;
        self.stack.push(Opener { token, stars, tag });
    }

    fn pop(&mut self) {
        if let Some(o) = self.stack.pop() {
            self.count[class(o.stars, o.tag)] -= 1;
        }
    }

    /// Whether some star opener fits a closer that still has `left` stars: one star closes
    /// italic and so never pairs with a plain `**`, two stars need at least two.
    fn star_fits(stars: usize, left: usize) -> bool {
        stars > 0
            && match left {
                1 => stars != 2,
                2 => stars >= 2,
                _ => true,
            }
    }

    fn has_star_for(&self, left: usize) -> bool {
        let [_, _, _, one, two, more] = self.count;
        match left {
            1 => one + more > 0,
            2 => two + more > 0,
            _ => one + two + more > 0,
        }
    }
}

/// HTML and plain text of one line (or heading title).
fn inline(line: &str) -> (String, String) {
    let chars: Vec<char> = line.chars().collect();
    let mut tokens: Vec<Token> = Vec::new();
    let mut openers = Openers::default();
    // Whether a `\*` was honoured earlier on the line: its partner may then be escaped too.
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '\\' && next == Some('*') && escapes_a_marker(&chars, i, &openers, escaped) {
            tokens.push(Token::Char('*'));
            escaped = true;
            i += 2;
        } else if c == '*' {
            let len = chars[i..].iter().take_while(|c| **c == '*').count();
            let before = i.checked_sub(1).map(|p| chars[p]);
            let after = chars.get(i + len).copied();
            star_run(&mut tokens, &mut openers, len, before, after);
            i += len;
        } else if c == '\\' && tag_at(&chars[i + 1..]).is_some() {
            // An escaped tag is text; the backslash is not.
            i += 1;
            tokens.push(Token::Char(chars[i]));
            i += 1;
        } else if let Some((raw, closing, kind)) = tag_at(&chars[i..]) {
            i += raw.chars().count();
            tag(&mut tokens, &mut openers, raw, closing, kind);
        } else {
            tokens.push(Token::Char(c));
            i += 1;
        }
    }
    emit(&tokens)
}

/// Whether a star run between `before` and `after` may open formatting: it leans on the text
/// to its right and does not sit inside or behind a word or bracket. Stars in globs, paths
/// and formulas (`*.log`, `(a)*(b)`, `*/2`) are not markers.
fn can_open(before: Option<char>, after: Option<char>) -> bool {
    after.is_some_and(|c| !c.is_whitespace() && !".,;:!?)]}/\\=".contains(c))
        && !before.is_some_and(|c| c.is_alphanumeric() || ")]}\\".contains(c))
}

/// The mirror of `can_open` for the closing side (`temp*`, `COUNT(*)`, `/tmp/*` do not close).
fn can_close(before: Option<char>, after: Option<char>) -> bool {
    before.is_some_and(|c| !c.is_whitespace() && !"([{/\\=".contains(c))
        && !after.is_some_and(|c| c.is_alphanumeric() || "([{".contains(c))
}

/// Whether the backslash at `at` (a star follows) escapes a star that would otherwise be a
/// marker: one that could open, or one that could close something opened (or escaped) before
/// it. Where the star is text anyway (`C:\temp\*.pdf`, `a\*b`) the backslash is text too.
fn escapes_a_marker(chars: &[char], at: usize, openers: &Openers, escaped: bool) -> bool {
    let len = chars[at + 1..].iter().take_while(|c| **c == '*').count();
    let before = at.checked_sub(1).map(|p| chars[p]);
    let after = chars.get(at + 1 + len).copied();
    let [_, _, _, one, two, more] = openers.count;
    can_open(before, after) || (can_close(before, after) && (escaped || one + two + more > 0))
}

/// The tag at the start of `rest` (ASCII case ignored, no attributes): as written, whether it
/// closes, and its kind.
fn tag_at(rest: &[char]) -> Option<(String, bool, usize)> {
    if rest.first() != Some(&'<') {
        return None;
    }
    let closing = rest.get(1) == Some(&'/');
    let name_at = 1 + usize::from(closing);
    TAGS.iter().find_map(|(name, kind)| {
        let end = name_at + name.len();
        let fits = rest.get(end) == Some(&'>')
            && rest[name_at..end]
                .iter()
                .zip(name.chars())
                .all(|(a, b)| a.eq_ignore_ascii_case(&b));
        fits.then(|| (rest[..=end].iter().collect(), closing, *kind))
    })
}

fn star_run(
    tokens: &mut Vec<Token>,
    openers: &mut Openers,
    len: usize,
    before: Option<char>,
    after: Option<char>,
) {
    let can_close = can_close(before, after);
    let can_open = can_open(before, after);
    let me = tokens.len();
    let mut close = Vec::new();
    let mut left = len;
    while can_close && left > 0 && openers.has_star_for(left) {
        // Openers above the match stay unclosed for good: tags never cross.
        while openers
            .stack
            .last()
            .is_some_and(|o| !Openers::star_fits(o.stars, left))
        {
            openers.pop();
        }
        let Some(top) = openers.stack.last() else {
            break;
        };
        let (token, stars) = (top.token, top.stars);
        // `***x***` is strong around em, so two odd runs pair their single star first.
        let both_odd = stars % 2 == 1 && left % 2 == 1;
        let size = if stars >= 2 && left >= 2 && !both_odd {
            2
        } else {
            1
        };
        if let Token::Stars { open, .. } = &mut tokens[token] {
            open.push(size);
        }
        close.push(size);
        left -= size;
        openers.pop();
        if stars > size {
            openers.push(token, stars - size, 0);
        }
    }
    tokens.push(Token::Stars {
        len,
        close,
        open: Vec::new(),
    });
    if can_open && left > 0 {
        openers.push(me, left, 0);
    }
}

fn tag(tokens: &mut Vec<Token>, openers: &mut Openers, raw: String, closing: bool, kind: usize) {
    let me = tokens.len();
    let mut matched = false;
    if !closing {
        openers.push(me, 0, kind);
    } else if openers.count[kind] > 0 {
        let at = openers
            .stack
            .iter()
            .rposition(|o| o.stars == 0 && o.tag == kind);
        // `<u></u>` has nothing to format and stays text.
        if let Some(at) = at.filter(|at| openers.stack[*at].token + 1 != me) {
            while openers.stack.len() > at + 1 {
                openers.pop();
            }
            if let Token::Tag { matched, .. } = &mut tokens[openers.stack[at].token] {
                *matched = true;
            }
            openers.pop();
            matched = true;
        }
    }
    tokens.push(Token::Tag {
        raw,
        closing,
        kind,
        matched,
    });
}

fn emit(tokens: &[Token]) -> (String, String) {
    let tag = |size: &usize| if *size == 2 { "strong" } else { "em" };
    let mut html = String::new();
    let mut text = String::new();
    // Literal text waiting to be escaped into `html`.
    let mut literal = String::new();
    for token in tokens {
        match token {
            Token::Char(c) => literal.push(*c),
            Token::Stars { len, close, open } => {
                if !close.is_empty() {
                    html.push_str(&escape_html(&literal));
                    text.push_str(&literal);
                    literal.clear();
                    for size in close {
                        html.push_str(&format!("</{}>", tag(size)));
                    }
                }
                let used: usize = close.iter().chain(open).sum();
                literal.extend(std::iter::repeat_n('*', len - used));
                if !open.is_empty() {
                    html.push_str(&escape_html(&literal));
                    text.push_str(&literal);
                    literal.clear();
                    // The first match used the stars next to the content: the innermost tag.
                    for size in open.iter().rev() {
                        html.push_str(&format!("<{}>", tag(size)));
                    }
                }
            }
            Token::Tag {
                closing,
                kind,
                matched: true,
                ..
            } => {
                html.push_str(&escape_html(&literal));
                text.push_str(&literal);
                literal.clear();
                let slash = if *closing { "/" } else { "" };
                html.push_str(&format!("<{slash}{}>", TAG_HTML[*kind]));
            }
            Token::Tag { raw, .. } => literal.push_str(raw),
        }
    }
    html.push_str(&escape_html(&literal));
    text.push_str(&literal);
    (html, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> String {
        render(s).html
    }
    fn t(s: &str) -> String {
        render(s).text
    }

    #[test]
    fn plain_input_is_unchanged() {
        let i = "Hallo <Welt> & Co\nZeile 2\n\n\nAbsatz 2";
        assert_eq!(
            h(i),
            "<p>Hallo &lt;Welt&gt; &amp; Co<br>Zeile 2</p>\n<p>Absatz 2</p>\n"
        );
        assert_eq!(t(i), i);
        assert_eq!(h(""), "");
        assert_eq!(h(" \n\n  "), "");
    }

    #[test]
    fn inline_constructs() {
        assert_eq!(h("a **fett** b"), "<p>a <strong>fett</strong> b</p>\n");
        assert_eq!(h("a *kursiv* b"), "<p>a <em>kursiv</em> b</p>\n");
        assert_eq!(h("a <u>unter</u> b"), "<p>a <u>unter</u> b</p>\n");
        assert_eq!(h("<U>x</U>"), "<p><u>x</u></p>\n");
        assert_eq!(
            h("**fett *und kursiv***"),
            "<p><strong>fett <em>und kursiv</em></strong></p>\n"
        );
        assert_eq!(
            h("*a **b** c*"),
            "<p><em>a <strong>b</strong> c</em></p>\n"
        );
        assert_eq!(h("***x***"), "<p><strong><em>x</em></strong></p>\n");
        assert_eq!(h("<u>**x**</u>"), "<p><u><strong>x</strong></u></p>\n");
        assert_eq!(
            h("(**Frist:** *morgen*)."),
            "<p>(<strong>Frist:</strong> <em>morgen</em>).</p>\n"
        );
        assert_eq!(t("a **fett** *k* <u>u</u> ***x***"), "a fett k u x");
    }

    #[test]
    fn headings() {
        assert_eq!(h("# Eins"), "<h1>Eins</h1>\n");
        assert_eq!(
            h("## Zwei\n\n### Drei **f**"),
            "<h2>Zwei</h2>\n<h3>Drei <strong>f</strong></h3>\n"
        );
        assert_eq!(
            h("vor\n# Titel\nnach\nmehr"),
            "<p>vor</p>\n<h1>Titel</h1>\n<p>nach<br>mehr</p>\n"
        );
        assert_eq!(t("vor\n##  Titel\nnach"), "vor\nTitel\nnach");
    }

    #[test]
    fn literal_stays_literal() {
        for s in [
            "2 * 3 * 4",
            "a*b*c",
            "file_name und __init__",
            "#",
            "# ",
            "#hashtag",
            "C# und F#",
            "#### vier",
            "x # y",
            "<s>durch</s>",
            "<b class=x>fett</b>",
            "<u>offen",
            "offen</u>",
            "<u></u>",
            "<u class=x>a</u>",
            "**offen",
            "offen**",
            "****",
            "** x **",
            "*.txt und *.md",
            "Preis* und *zzgl. MwSt",
            "5* Hotel, 4* Hotel",
            "**a\nb**",
            "C:\\Users\\x",
            "ende\\",
        ] {
            let expected = format!("<p>{}</p>\n", escape_html(s).replace('\n', "<br>"));
            assert_eq!(h(s), expected, "{s}");
            assert_eq!(t(s), s, "{s}");
        }
    }

    #[test]
    fn escapes() {
        assert_eq!(h("\\*kein kursiv\\*"), "<p>*kein kursiv*</p>\n");
        assert_eq!(t("\\*kein kursiv\\*"), "*kein kursiv*");
        assert_eq!(h("\\# kein Titel"), "<p># kein Titel</p>\n");
        assert_eq!(t("\\# kein Titel"), "# kein Titel");
        assert_eq!(h("a \\# b"), "<p>a \\# b</p>\n");
    }

    #[test]
    fn content_is_escaped() {
        assert_eq!(
            h("**<script>x</script>**"),
            "<p><strong>&lt;script&gt;x&lt;/script&gt;</strong></p>\n"
        );
        assert_eq!(
            h("<u>a & \"b\"</u>"),
            "<p><u>a &amp; &quot;b&quot;</u></p>\n"
        );
        assert_eq!(h("# <img src=x>"), "<h1>&lt;img src=x&gt;</h1>\n");
    }

    #[test]
    fn non_ascii_around_markers() {
        assert_eq!(
            h("**Größe** *über* 😀**x**😀"),
            "<p><strong>Größe</strong> <em>über</em> 😀<strong>x</strong>😀</p>\n"
        );
        assert_eq!(h("ä*b*c"), "<p>ä*b*c</p>\n");
    }

    #[test]
    fn crossing_markers_never_produce_crossing_tags() {
        assert_eq!(
            h("**a <u>b** c</u>"),
            "<p><strong>a &lt;u&gt;b</strong> c&lt;/u&gt;</p>\n"
        );
        assert_eq!(h("**a *b**"), "<p><strong>a *b</strong></p>\n");
        assert_eq!(h("*a **b*"), "<p><em>a **b</em></p>\n");
    }

    #[test]
    fn stars_next_to_punctuation_stay_literal() {
        for s in [
            "Bitte *.log und temp* löschen",
            "/var/log/*.log /tmp/*.tmp",
            "Kopiere *.* nach D:",
            "Preis (*) und Versand (*)",
            "SELECT COUNT(*) FROM a; SELECT COUNT(*) FROM b",
            "(Stunden)*(Satz) und (Netto)*(1,2)",
            "0 */2 * * * /pfad/*.sh",
            "f(*args) und g(*args)",
            "Kolleg*innen und Kund*innen",
            "x *= 2 und y *= 3",
        ] {
            let expected = format!("<p>{}</p>\n", escape_html(s));
            assert_eq!(h(s), expected, "{s}");
            assert_eq!(t(s), s, "{s}");
        }
    }

    #[test]
    fn a_backslash_stays_where_there_is_nothing_to_escape() {
        for s in [
            "C:\\Daten\\*.pdf",
            "dir C:\\temp\\*",
            "a\\*b",
            "\\#hashtag",
            "\\#### x",
            "Zeile\\n",
        ] {
            let expected = format!("<p>{}</p>\n", escape_html(s));
            assert_eq!(h(s), expected, "{s}");
            assert_eq!(t(s), s, "{s}");
        }
        assert_eq!(h("# \\#x"), "<h1>\\#x</h1>\n");
    }

    #[test]
    fn symbols_and_emoji_may_start_and_end_formatted_text() {
        assert_eq!(
            h("**€ 500** *+43 1* **😀 Hallo!** **„Zitat“** **100 %**"),
            "<p><strong>€ 500</strong> <em>+43 1</em> <strong>😀 Hallo!</strong> \
             <strong>„Zitat“</strong> <strong>100 %</strong></p>\n"
        );
    }

    #[test]
    fn leftover_stars_stay_as_text() {
        assert_eq!(h("***a* b"), "<p>**<em>a</em> b</p>\n");
        assert_eq!(h("*a***"), "<p><em>a</em>**</p>\n");
        assert_eq!(h("<U>offen"), "<p>&lt;U&gt;offen</p>\n");
    }

    #[test]
    fn bold_and_italic_tags() {
        assert_eq!(
            h("<b>a</b> <strong>b</strong> <i>c</i> <em>d</em> <B>e</B>"),
            "<p><strong>a</strong> <strong>b</strong> <em>c</em> <em>d</em> <strong>e</strong></p>\n"
        );
        assert_eq!(h("<b>a</strong>"), "<p><strong>a</strong></p>\n");
        assert_eq!(h("<b>a</i>"), "<p>&lt;b&gt;a&lt;/i&gt;</p>\n");
        assert_eq!(
            h("<b><i>x</b></i>"),
            "<p><strong>&lt;i&gt;x</strong>&lt;/i&gt;</p>\n"
        );
        assert_eq!(t("<b>a</b> <i>c</i>"), "a c");
        assert_eq!(h("\\<b>x</b>"), "<p>&lt;b&gt;x&lt;/b&gt;</p>\n");
        assert_eq!(t("\\<b>x</b>"), "<b>x</b>");
        assert_eq!(h("C:\\<x>"), "<p>C:\\&lt;x&gt;</p>\n");
    }

    #[test]
    fn bullet_lists() {
        let i = "- eins\n- **zwei**\n* drei\n• vier";
        assert_eq!(
            h(i),
            "<ul>\n<li>eins</li>\n<li><strong>zwei</strong></li>\n<li>drei</li>\n<li>vier</li>\n</ul>\n"
        );
        assert_eq!(t(i), "- eins\n- zwei\n* drei\n• vier");
        assert_eq!(
            h("Punkte:\n- a\n- b\nEnde"),
            "<p>Punkte:</p>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n<p>Ende</p>\n"
        );
        assert_eq!(h("  -  eingerückt  "), "<ul>\n<li>eingerückt</li>\n</ul>\n");
        assert_eq!(t("  -  eingerückt  "), "  -  eingerückt  ");
        assert_eq!(
            h("- a\n\n- b"),
            "<ul>\n<li>a</li>\n</ul>\n<ul>\n<li>b</li>\n</ul>\n"
        );
        assert_eq!(h("- <script>"), "<ul>\n<li>&lt;script&gt;</li>\n</ul>\n");
    }

    #[test]
    fn numbered_lists_need_two_items() {
        assert_eq!(
            h("1. eins\n2. *zwei*"),
            "<ol>\n<li>eins</li>\n<li><em>zwei</em></li>\n</ol>\n"
        );
        assert_eq!(t("1. eins\n2. *zwei*"), "1. eins\n2. zwei");
        assert_eq!(
            h("3) drei\n4) vier"),
            "<ol start=\"3\">\n<li>drei</li>\n<li>vier</li>\n</ol>\n"
        );
        assert_eq!(h("1. Mai ist Feiertag"), "<p>1. Mai ist Feiertag</p>\n");
        assert_eq!(
            h("Am\n1. Mai ist frei\nund sonst nie"),
            "<p>Am<br>1. Mai ist frei<br>und sonst nie</p>\n"
        );
    }

    #[test]
    fn list_lookalikes_stay_literal() {
        for s in [
            "-- ",
            "-kein Punkt",
            "- ",
            "12.5 kg\n13.5 kg",
            "2024. Das Jahr\n2025. Noch eins",
            "1.Punkt\n2.Punkt",
            "•kein Punkt",
        ] {
            let expected = format!("<p>{}</p>\n", escape_html(s).replace('\n', "<br>"));
            assert_eq!(h(s), expected, "{s}");
            assert_eq!(t(s), s, "{s}");
        }
        assert_eq!(h("\\- kein Punkt"), "<p>- kein Punkt</p>\n");
        assert_eq!(t("\\- kein Punkt"), "- kein Punkt");
        assert_eq!(h("\\* kein Punkt"), "<p>* kein Punkt</p>\n");
    }

    #[test]
    fn hostile_input_is_fast() {
        let start = std::time::Instant::now();
        let a = "*a ".repeat(20_000);
        assert_eq!(t(&a), a);
        let b = "**x ".repeat(5_000);
        assert_eq!(t(&b), b);
        let c = format!("{}x{}", "<u>".repeat(5_000), "*".repeat(5_000));
        let _ = render(&c);
        let d = format!("{}{}", "**a *b ".repeat(10_000), "c* d** ".repeat(10_000));
        let _ = render(&d);
        let e = format!("{}{}", "<b>".repeat(10_000), "</i>".repeat(10_000));
        let _ = render(&e);
        let f = "1. x\n".repeat(20_000);
        let _ = render(&f);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
