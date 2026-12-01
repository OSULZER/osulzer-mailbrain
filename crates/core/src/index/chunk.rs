//! Chunking of cleaned mail text, per-chunk context line and subject normalization.
//! All lengths are in `char`s; slicing only happens on char boundaries.

use time::OffsetDateTime;

use crate::mail::model::name_and_address;

pub const CHUNK_TARGET: usize = 1000;
pub const CHUNK_MAX: usize = 1500;
pub const MAX_CHUNKS: usize = 200;

/// Splits cleaned text into chunks of about `CHUNK_TARGET` chars (never more
/// than `CHUNK_MAX` unless merged paragraphs stay within `CHUNK_TARGET`),
/// at most `MAX_CHUNKS`. Never returns an empty vector.
pub fn chunk_text(clean: &str) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    'outer: for paragraph in paragraphs(clean) {
        let mut pieces = Vec::new();
        split_long(paragraph, &mut pieces);
        for piece in pieces {
            let piece_len = piece.chars().count();
            if current_len > 0 && current_len + 2 + piece_len <= CHUNK_TARGET {
                current.push_str("\n\n");
                current.push_str(piece);
                current_len += 2 + piece_len;
            } else {
                if current_len > 0 {
                    chunks.push(std::mem::take(&mut current));
                    if chunks.len() >= MAX_CHUNKS {
                        break 'outer;
                    }
                }
                current.push_str(piece);
                current_len = piece_len;
            }
        }
    }
    if current_len > 0 && chunks.len() < MAX_CHUNKS {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

/// Trimmed, non-empty paragraphs separated by blank (whitespace-only) lines.
fn paragraphs(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        let line_start = pos;
        pos += line.len();
        if line.trim().is_empty() {
            if let Some(s) = start.take() {
                out.push(text[s..end].trim());
            }
        } else {
            if start.is_none() {
                start = Some(line_start);
            }
            end = pos;
        }
    }
    if let Some(s) = start {
        out.push(text[s..end].trim());
    }
    out
}

/// Splits one paragraph into pieces of at most `CHUNK_MAX` chars: at the last
/// sentence end, else the last whitespace, else hard. Whitespace at the cut is dropped.
fn split_long<'a>(paragraph: &'a str, out: &mut Vec<&'a str>) {
    let mut rest = paragraph;
    loop {
        // Byte offset of the char after the window; None if the rest fits.
        let Some((limit, _)) = rest.char_indices().nth(CHUNK_MAX) else {
            if !rest.is_empty() {
                out.push(rest);
            }
            return;
        };
        let window = &rest[..limit];
        let next_char_ws = rest[limit..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        let mut sentence: Option<usize> = None;
        let mut space: Option<usize> = None;
        let mut iter = window.char_indices().peekable();
        while let Some((i, c)) = iter.next() {
            let next_ws = match iter.peek() {
                Some(&(_, n)) => n.is_whitespace(),
                None => next_char_ws,
            };
            let end = i + c.len_utf8();
            if c == '\n' {
                if i > 0 {
                    sentence = Some(i);
                }
            } else if matches!(c, '.' | '!' | '?') && next_ws {
                sentence = Some(end);
            }
            if c.is_whitespace() && i > 0 {
                space = Some(i);
            }
        }
        let cut = sentence.or(space).unwrap_or(limit);
        let piece = rest[..cut].trim_end();
        if !piece.is_empty() {
            out.push(piece);
        }
        rest = rest[cut..].trim_start();
    }
}

/// One-line context stored with every chunk; missing parts are omitted.
pub fn context_line(
    subject: Option<&str>,
    from_name: Option<&str>,
    from_addr: Option<&str>,
    date: Option<i64>,
) -> String {
    /// Whitespace runs (newlines included) collapse to one space; at most 200 chars.
    fn present(v: Option<&str>) -> Option<String> {
        let one_line = v?.split_whitespace().collect::<Vec<_>>().join(" ");
        let capped: String = one_line.chars().take(200).collect();
        Some(capped.trim_end().to_string()).filter(|s| !s.is_empty())
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = present(subject) {
        parts.push(format!("Betreff: {s}"));
    }
    if let Some(s) = name_and_address(present(from_name).as_deref(), present(from_addr).as_deref())
    {
        parts.push(format!("Von: {s}"));
    }
    if let Some(d) = date.and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok()) {
        let month = u8::from(d.month());
        parts.push(format!(
            "Datum: {:04}-{:02}-{:02}",
            d.year(),
            month,
            d.day()
        ));
    }
    parts.join(" | ")
}

/// ` | Anhänge: a, b` for the mail's context line (empty without names): at most 10 names,
/// each collapsed to one line, the list at most 200 chars, so filenames are findable at once.
pub fn attachment_names_suffix(names: &[String]) -> String {
    let mut list = String::new();
    for name in names.iter().take(10) {
        let one_line = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if one_line.is_empty() {
            continue;
        }
        if !list.is_empty() {
            list.push_str(", ");
        }
        list.push_str(&one_line);
    }
    let capped: String = list.chars().take(200).collect();
    let capped = capped.trim_end().trim_end_matches(',').trim_end();
    if capped.is_empty() {
        String::new()
    } else {
        format!(" | Anhänge: {capped}")
    }
}

const SUBJECT_PREFIXES: [&str; 9] = ["re", "aw", "fw", "fwd", "wg", "sv", "tr", "antw", "antwort"];

/// Strips leading reply/forward prefixes, collapses whitespace, lowercases.
pub fn normalize_subject(subject: &str) -> String {
    let mut rest = subject.trim_start();
    loop {
        let word_len = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let word = rest[..word_len].to_ascii_lowercase();
        if !SUBJECT_PREFIXES.contains(&word.as_str()) {
            break;
        }
        let mut after = &rest[word_len..];
        if let Some(inner) = after.strip_prefix('[') {
            match inner.find(']') {
                Some(close) if inner[..close].chars().all(|c| c.is_ascii_digit()) => {
                    after = &inner[close + 1..];
                }
                _ => break,
            }
        }
        match after.strip_prefix(':') {
            Some(r) => rest = r.trim_start(),
            None => break,
        }
    }
    rest.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn chars(s: &str) -> usize {
        s.chars().count()
    }

    #[test]
    fn attachment_suffix_lists_names_bounded() {
        assert_eq!(attachment_names_suffix(&[]), "");
        assert_eq!(attachment_names_suffix(&["  ".into()]), "");
        assert_eq!(
            attachment_names_suffix(&[
                "rechnung.pdf".into(),
                "a
b.xlsx"
                    .into()
            ]),
            " | Anhänge: rechnung.pdf, a b.xlsx"
        );
        let many: Vec<String> = (0..15).map(|i| format!("f{i}.pdf")).collect();
        let s = attachment_names_suffix(&many);
        assert!(s.contains("f9.pdf") && !s.contains("f10.pdf"));
        let long = attachment_names_suffix(&["ä".repeat(500)]);
        assert_eq!(long.chars().count(), " | Anhänge: ".chars().count() + 200);
    }

    #[test]
    fn empty_text_yields_one_empty_chunk() {
        assert_eq!(chunk_text(""), vec![String::new()]);
    }

    #[test]
    fn short_paragraphs_are_merged() {
        let p = "a".repeat(300);
        let three = chunk_text(&format!("{p}\n\n{p}\n\n{p}"));
        assert_eq!(three.len(), 1);
        assert_eq!(chars(&three[0]), 904);
        let four = chunk_text(&format!("{p}\n\n{p}\n\n{p}\n\n{p}"));
        assert_eq!(four.len(), 2);
    }

    #[test]
    fn long_paragraph_is_split_at_sentence_end() {
        let sentence = "Dies ist ein Satz. ";
        let input = sentence.repeat(400);
        let chunks = chunk_text(&input);
        assert!(chunks.len() > 1);
        for (i, c) in chunks.iter().enumerate() {
            assert!(chars(c) <= CHUNK_MAX);
            if i + 1 < chunks.len() {
                assert!(c.ends_with('.'), "chunk {i} does not end with a period");
            }
        }
        let joined: String = chunks.concat().split_whitespace().collect();
        let expected: String = input.split_whitespace().collect();
        assert_eq!(joined, expected);
    }

    #[test]
    fn endless_line_is_hard_split() {
        let chunks = chunk_text(&"x".repeat(5000));
        let lens: Vec<usize> = chunks.iter().map(|c| chars(c)).collect();
        assert_eq!(lens, vec![1500, 1500, 1500, 500]);
    }

    #[test]
    fn multibyte_text_never_splits_inside_a_character() {
        for ch in ["ä", "😀"] {
            let chunks = chunk_text(&ch.repeat(5000));
            let lens: Vec<usize> = chunks.iter().map(|c| chars(c)).collect();
            assert_eq!(lens, vec![1500, 1500, 1500, 500]);
            assert!(chunks
                .iter()
                .all(|c| c.chars().all(|x| x.to_string() == ch)));
        }
    }

    #[test]
    fn huge_text_is_capped() {
        let input = "Ein Satz im Text. ".repeat((1 << 20) / 18 + 1);
        let start = Instant::now();
        let chunks = chunk_text(&input);
        assert_eq!(chunks.len(), MAX_CHUNKS);
        assert!(start.elapsed().as_secs_f32() < 2.0);
        let words = "wort ".repeat(250_000);
        assert_eq!(chunk_text(&words).len(), MAX_CHUNKS);
    }

    #[test]
    fn context_line_formats() {
        assert_eq!(
            context_line(
                Some("Rechnung 4711"),
                Some("Eva Muster"),
                Some("eva@x.de"),
                Some(1773309600)
            ),
            "Betreff: Rechnung 4711 | Von: Eva Muster <eva@x.de> | Datum: 2026-03-12"
        );
        assert_eq!(
            context_line(None, None, Some("eva@x.de"), None),
            "Von: eva@x.de"
        );
        assert_eq!(context_line(None, None, None, None), "");
        assert_eq!(context_line(None, None, None, Some(i64::MAX)), "");
    }

    #[test]
    fn context_line_is_one_bounded_line() {
        let subject = format!("Erste\nZeile\r\n\t{}", "x".repeat(5000));
        let line = context_line(
            Some(&subject),
            Some("Eva\nMuster"),
            Some(&format!("{}@x.de", "a".repeat(500))),
            Some(1773309600),
        );
        assert!(!line.contains('\n') && !line.contains('\r'));
        let parts: Vec<&str> = line.split(" | ").collect();
        let subj = parts[0].strip_prefix("Betreff: ").unwrap();
        assert_eq!(subj.chars().count(), 200);
        assert!(subj.starts_with("Erste Zeile x"));
        let from = parts[1].strip_prefix("Von: Eva Muster <").unwrap();
        assert_eq!(from.trim_end_matches('>').chars().count(), 200);
    }

    #[test]
    fn normalize_subject_cases() {
        assert_eq!(
            normalize_subject("AW: Re: WG: Termin  morgen"),
            "termin morgen"
        );
        assert_eq!(normalize_subject("Re[2]: Hallo"), "hallo");
        assert_eq!(normalize_subject("Reise nach Wien"), "reise nach wien");
        assert_eq!(normalize_subject("AW:"), "");
    }
}
