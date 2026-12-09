//! The small markup subset agents may use in mail text: `**bold**`, `*italic*`,
//! `<u>underline</u>` and `#`/`##`/`###` heading lines. Everything else stays literal text.
//!
//! One pass per line builds both renderings, so the HTML part and the plain part always agree
//! on what was a marker and what was text.

use super::compose::escape_html;

/// Agent text in both renderings: an HTML fragment of `<p>` and `<h1>`..`<h3>` blocks, and the
/// same text without the markers that were recognised.
pub(crate) struct Rendered {
    pub html: String,
    pub text: String,
}

/// `input` has `\n` line breaks only. Text without markup gives exactly one `<p>` per paragraph
/// with `<br>` between its lines, and an unchanged plain text.
pub(crate) fn render(input: &str) -> Rendered {
    let mut html = String::new();
    let mut text = String::new();
    let mut paragraph: Vec<String> = Vec::new();
    for (i, line) in input.split('\n').enumerate() {
        if i > 0 {
            text.push('\n');
        }
        if line.is_empty() {
            flush(&mut paragraph, &mut html);
        } else if let Some((level, title)) = heading(line) {
            flush(&mut paragraph, &mut html);
            let (h, t) = inline(title);
            html.push_str(&format!("<h{level}>{h}</h{level}>\n"));
            text.push_str(&t);
        } else {
            // `\# Title` is the way to write a line that would otherwise be a heading.
            let escaped = line.strip_prefix('\\').filter(|l| heading(l).is_some());
            let (h, t) = inline(escaped.unwrap_or(line));
            paragraph.push(h);
            text.push_str(&t);
        }
    }
    flush(&mut paragraph, &mut html);
    Rendered { html, text }
}

fn flush(paragraph: &mut Vec<String>, html: &mut String) {
    if !paragraph.iter().all(|l| l.trim().is_empty()) {
        html.push_str(&format!("<p>{}</p>\n", paragraph.join("<br>")));
    }
    paragraph.clear();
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

enum Token {
    Char(char),
    /// A run of `len` stars. `close` and `open` hold the sizes (1 = em, 2 = strong) of the tags
    /// this run closes and opens, in the order they were matched; stars left over are literal.
    Stars {
        len: usize,
        close: Vec<usize>,
        open: Vec<usize>,
    },
    /// `<u>` or `</u>` as written; literal unless matched.
    Underline {
        raw: String,
        closing: bool,
        matched: bool,
    },
}

/// A marker that may still be closed further right on the line. `stars` is 0 for `<u>`.
struct Opener {
    token: usize,
    stars: usize,
}

/// Open markers of one line, with a count per class so a closer that cannot match costs nothing.
#[derive(Default)]
struct Openers {
    stack: Vec<Opener>,
    /// Indexed by `class`: `<u>`, one star, two stars, three or more.
    count: [usize; 4],
}

fn class(stars: usize) -> usize {
    stars.min(3)
}

impl Openers {
    fn push(&mut self, token: usize, stars: usize) {
        self.count[class(stars)] += 1;
        self.stack.push(Opener { token, stars });
    }

    fn pop(&mut self) {
        if let Some(o) = self.stack.pop() {
            self.count[class(o.stars)] -= 1;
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
        let [_, one, two, more] = self.count;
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
        } else if let Some((raw, closing)) = underline_tag(&chars[i..]) {
            i += raw.chars().count();
            underline(&mut tokens, &mut openers, raw, closing);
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
    let [_, one, two, more] = openers.count;
    can_open(before, after) || (can_close(before, after) && (escaped || one + two + more > 0))
}

fn underline_tag(rest: &[char]) -> Option<(String, bool)> {
    let is = |tag: &str| {
        rest.len() >= tag.len()
            && rest
                .iter()
                .zip(tag.chars())
                .all(|(a, b)| a.eq_ignore_ascii_case(&b))
    };
    let (len, closing) = if is("<u>") {
        (3, false)
    } else if is("</u>") {
        (4, true)
    } else {
        return None;
    };
    Some((rest[..len].iter().collect(), closing))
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
            openers.push(token, stars - size);
        }
    }
    tokens.push(Token::Stars {
        len,
        close,
        open: Vec::new(),
    });
    if can_open && left > 0 {
        openers.push(me, left);
    }
}

fn underline(tokens: &mut Vec<Token>, openers: &mut Openers, raw: String, closing: bool) {
    let me = tokens.len();
    let mut matched = false;
    if !closing {
        openers.push(me, 0);
    } else if openers.count[0] > 0 {
        let at = openers.stack.iter().rposition(|o| o.stars == 0);
        // `<u></u>` has nothing to underline and stays text.
        if let Some(at) = at.filter(|at| openers.stack[*at].token + 1 != me) {
            while openers.stack.len() > at + 1 {
                openers.pop();
            }
            if let Token::Underline { matched, .. } = &mut tokens[openers.stack[at].token] {
                *matched = true;
            }
            openers.pop();
            matched = true;
        }
    }
    tokens.push(Token::Underline {
        raw,
        closing,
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
            Token::Underline {
                closing,
                matched: true,
                ..
            } => {
                html.push_str(&escape_html(&literal));
                text.push_str(&literal);
                literal.clear();
                html.push_str(if *closing { "</u>" } else { "<u>" });
            }
            Token::Underline { raw, .. } => literal.push_str(raw),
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
            "<b>fett</b>",
            "<u>offen",
            "offen</u>",
            "<u></u>",
            "<u class=x>a</u>",
            "**offen",
            "offen**",
            "****",
            "** x **",
            "* Punkt eins",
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
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
