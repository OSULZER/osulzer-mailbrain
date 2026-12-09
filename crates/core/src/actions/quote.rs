//! Tidies the text of a mail before it is quoted in a reply. The plain-text part that mail
//! programs such as Outlook write next to the designed one carries leftovers of the design:
//! `[cid:…]` where a picture was, the target of every link again in angle brackets, and runs
//! of empty lines where layout tables were.

/// `input` (line breaks as `\n`) without picture placeholders, without link targets that only
/// repeat the text before them, and with every run of empty lines reduced to one.
pub(super) fn tidy(input: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut gap = false;
    for line in input.split('\n') {
        if line.trim().is_empty() {
            gap = !lines.is_empty();
            continue;
        }
        let line = tidy_line(line);
        let line = line.trim_end();
        // A line that held nothing but leftovers goes without leaving an empty one.
        if line.trim().is_empty() {
            continue;
        }
        if gap {
            lines.push(String::new());
            gap = false;
        }
        lines.push(line.to_string());
    }
    lines.join("\n")
}

/// What a leftover starts with, and the bracket that ends it.
const LEFTOVERS: [(&str, char); 5] = [
    ("[cid:", ']'),
    ("<mailto:", '>'),
    ("<tel:", '>'),
    ("<http://", '>'),
    ("<https://", '>'),
];

fn tidy_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(['[', '<']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match leftover(tail, &out) {
            Some(len) => {
                rest = &tail[len..];
                // "a [cid:x] b" leaves one space, not two.
                if out.ends_with(' ') && rest.starts_with(' ') {
                    rest = &rest[1..];
                }
            }
            None => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The byte length of the leftover `tail` starts with, given the text `before` it on the
/// line: a picture placeholder, or a link target that repeats what stands before it.
fn leftover(tail: &str, before: &str) -> Option<usize> {
    let (prefix, close) = LEFTOVERS.into_iter().find(|(p, _)| {
        tail.get(..p.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(p))
    })?;
    // The first bracket or white space decides, so a line of unclosed starts stays linear.
    let end = tail[1..].find(|c: char| c.is_whitespace() || "[]<>".contains(c))? + 1;
    if !tail[end..].starts_with(close) {
        return None;
    }
    // Without the bracket: "mailto:a@b.c", "http://x.y/".
    let target = &tail[1..end];
    let before = before.trim_end();
    let repeats = match prefix {
        "[cid:" => true,
        "<mailto:" => {
            let address = target["mailto:".len()..].split('?').next().unwrap_or("");
            ends_with_ignore_case(before, address)
        }
        "<tel:" => same_number(before, &target["tel:".len()..]),
        _ => {
            let bare = &target[target.find("//").map_or(0, |i| i + 2)..];
            [target, bare]
                .iter()
                .any(|u| ends_with_ignore_case(before, u.trim_end_matches('/')))
                || [target, bare]
                    .iter()
                    .any(|u| ends_with_ignore_case(before, u))
        }
    };
    repeats.then_some(end + close.len_utf8())
}

fn ends_with_ignore_case(text: &str, end: &str) -> bool {
    !end.is_empty()
        && text.len() >= end.len()
        && text.is_char_boundary(text.len() - end.len())
        && text[text.len() - end.len()..].eq_ignore_ascii_case(end)
}

/// Whether the phone number written at the end of `before` is the one in `target`, with or
/// without the country code ("0664/123 45 67" and "+436641234567").
fn same_number(before: &str, target: &str) -> bool {
    let dialled: String = target
        .replace("%20", "")
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let mut written: Vec<char> = before
        .chars()
        .rev()
        .take(40)
        .take_while(|c| c.is_ascii_digit() || " +-()/.\u{a0}".contains(*c))
        .filter(char::is_ascii_digit)
        .collect();
    written.reverse();
    let written: String = written.into_iter().collect();
    let national = written.trim_start_matches('0');
    national.len() >= 5 && (dialled.ends_with(national) || national.ends_with(&dialled))
}

#[cfg(test)]
mod tests {
    use super::tidy;

    #[test]
    fn ordinary_text_is_kept() {
        for t in [
            "Hallo Olli,\n\ndanke für die Info.\n\nLG Peter",
            "a < b und c > d, Liste [1] und [siehe unten]",
            "> älteres Zitat\n>\n> zweite Zeile",
            "Mail an <peter@firma.at> oder <https://firma.at/kontakt>",
        ] {
            assert_eq!(tidy(t), t);
        }
    }

    #[test]
    fn picture_placeholders_are_removed() {
        assert_eq!(
            tidy("Peter Muster\n[cid:image001.png@01DC6A2B.4F3C1D20]\nFirma GmbH"),
            "Peter Muster\nFirma GmbH"
        );
        assert_eq!(
            tidy("[cid:a.png] [CID:b.png]\nText [cid:c.png] weiter"),
            "Text weiter"
        );
    }

    #[test]
    fn link_targets_that_repeat_the_text_are_removed() {
        for (input, want) in [
            ("peter@firma.at<mailto:peter@firma.at>", "peter@firma.at"),
            (
                "E: Peter@Firma.at <mailto:peter@firma.at?subject=Hallo> | x",
                "E: Peter@Firma.at | x",
            ),
            (
                "T: +43 664 123 45 67<tel:+436641234567>",
                "T: +43 664 123 45 67",
            ),
            (
                "T: 0664/123 45 67<tel:+43%20664%201234567>",
                "T: 0664/123 45 67",
            ),
            ("www.firma.at<http://www.firma.at/>", "www.firma.at"),
            (
                "https://firma.at/kontakt<https://firma.at/kontakt>",
                "https://firma.at/kontakt",
            ),
        ] {
            assert_eq!(tidy(input), want, "{input}");
        }
    }

    #[test]
    fn link_targets_that_say_something_new_are_kept() {
        for t in [
            "Schreib mir<mailto:peter@firma.at>",
            "Zur Umfrage<https://firma.at/umfrage?id=7>",
            "Zentrale<tel:+4311234567>",
            "anna@firma.at<mailto:peter@firma.at>",
            "<mailto:peter@firma.at>",
        ] {
            assert_eq!(tidy(t), t);
        }
    }

    #[test]
    fn a_picture_link_keeps_its_target() {
        assert_eq!(
            tidy("[cid:linkedin.png]<https://linkedin.com/in/peter>"),
            "<https://linkedin.com/in/peter>"
        );
    }

    #[test]
    fn runs_of_empty_lines_become_one() {
        assert_eq!(
            tidy("\n\nHallo\n\n\n \u{a0}\n\t\nWelt\n[cid:x.png]\n\n[cid:y.png]\nEnde\n\n\n"),
            "Hallo\n\nWelt\n\nEnde"
        );
    }

    #[test]
    fn unclosed_and_nested_brackets_stay_and_stay_fast() {
        assert_eq!(tidy("[cid:offen"), "[cid:offen");
        assert_eq!(tidy("x<mailto:offen"), "x<mailto:offen");
        assert_eq!(tidy("[cid:a b]"), "[cid:a b]");
        let hostile = "[cid:<mailto:".repeat(50_000);
        let start = std::time::Instant::now();
        assert_eq!(tidy(&hostile), hostile);
        let tel = format!("{}<tel:1>", " ".repeat(200_000)).repeat(3);
        tidy(&tel);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn non_ascii_text_around_placeholders_survives() {
        assert_eq!(
            tidy("Grüße – Jörg [cid:ö.png]\nbüro@firma.at<mailto:büro@firma.at>"),
            "Grüße – Jörg\nbüro@firma.at"
        );
    }
}
