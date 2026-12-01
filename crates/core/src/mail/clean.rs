//! Deterministic cleaning of decoded mail body text and a content hash over it.
//!
//! Pure and synchronous: no database, no async, no network. The input is
//! untrusted third-party content, so every step is linear in the input size
//! (slices instead of per-line `String`s, `regex` only, no look-around).

use std::sync::LazyLock;

use regex::Regex;

use crate::util::sha256_hex;

/// Number of trailing lines in which a signature delimiter is honoured.
const SIGNATURE_WINDOW: usize = 25;
/// Max line length for joining two wrapped attribution lines.
const WRAPPED_ATTRIBUTION_MAX: usize = 400;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex is valid")
}

/// Reply marker lines: the quoted original follows.
static RE_REPLY_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^\s*(?:-+\s*original message\s*-+|-+\s*ursprüngliche nachricht\s*-+)\s*$")
});
/// Forward marker lines: the forwarded text follows.
static RE_FORWARD_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^\s*(?:-+\s*weitergeleitete nachricht\s*-+|-+\s*forwarded message\s*-+)\s*$")
});
/// "Am … schrieb …:" / "On … wrote:" that ends at the end of the (joined) line.
static RE_ATTRIBUTION: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^\s*(?:am\s.+\sschrieb\b[^\n]*:|on\s.+\swrote:)\s*$"));
static RE_ATTRIBUTION_START: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\s*(?:am|on)\s"));
/// What makes an attribution a real one: an address, a time or a date.
static RE_ATTRIBUTION_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| re(r"[@<]|\d{1,2}:\d{2}|\d{1,2}\.\d{1,2}\.|\b\d{4}\b"));
static RE_OUTLOOK_START: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\s*(?:von|from):"));
static RE_OUTLOOK_FOLLOW: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^\s*(?:gesendet|sent|datum|date):"));
/// A line of a quoted or forwarded mail header block.
static RE_HEADER_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(?:von|from|gesendet|sent|datum|date|an|to|cc|bcc|kopie|betreff|subject|reply-to|antwort an):",
    )
});
/// `WG:`, `FW:`, `Fwd:`, `TR:`, optionally with a count (`WG[2]:`), at the start.
static RE_FORWARD_SUBJECT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^\s*(?:wg|fw|fwd|tr)(?:\[\d+\])?:"));
static RE_DISCLAIMER_START: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(?:diese e-mail|diese nachricht|der inhalt dieser e-mail|this e-mail|this email|this message|the information contained in this)",
    )
});
static RE_DISCLAIMER_KEYWORD: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)vertraulich|confidential|intended recipient|bestimmungsgemäß|irrtümlich")
});
/// Whole lines that are tracking remnants or newsletter boilerplate.
static RE_JUNK_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(?:\[image:[^\]]*\]|\[cid:[^\]]*\]|\[\]|view (?:this email )?in (?:your )?browser|im browser (?:anzeigen|ansehen|öffnen)|unsubscribe|abmelden|newsletter abbestellen)\s*$",
    )
});
static RE_URL: LazyLock<Regex> = LazyLock::new(|| re(r#"https?://[^\s<>"')\]]+"#));
static RE_NEWLINES: LazyLock<Regex> = LazyLock::new(|| re(r"\n{3,}"));

/// True when the subject marks the mail as a forward (`WG:`, `FW:`, `Fwd:`, `TR:`).
pub fn is_forward_subject(subject: &str) -> bool {
    RE_FORWARD_SUBJECT.is_match(subject)
}

/// Cleans decoded body text: strips quoted reply chains, quotes, signature,
/// disclaimers and tracking remnants, but keeps what the author wrote or forwarded.
/// `is_forward` (see `is_forward_subject`): header blocks of the forwarded mail are
/// dropped instead of cutting the text after them. Never panics.
pub fn clean_text(body: &str, is_forward: bool) -> String {
    // 1. Normalize.
    let normalized: String = body
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| !matches!(c, '\u{200B}'..='\u{200D}' | '\u{FEFF}' | '\u{00AD}'))
        .collect();
    // A signature delimiter "-- " keeps its trailing space; all other lines lose theirs.
    let lines: Vec<&str> = normalized
        .split('\n')
        .map(|l| {
            if l == "-- " {
                l
            } else {
                l.trim_end_matches([' ', '\t'])
            }
        })
        .collect();

    // 2. Reply headers, forward markers and attributions.
    let mut kept = strip_headers(&lines, is_forward);

    // 3. Drop quoted lines.
    kept.retain(|l| !l.trim_start().starts_with('>'));

    // 4. Signature, only within the last lines of what remains.
    let window_start = kept.len().saturating_sub(SIGNATURE_WINDOW);
    if let Some(pos) = kept[window_start..]
        .iter()
        .position(|l| *l == "-- " || *l == "--")
    {
        kept.truncate(window_start + pos);
    }

    // 5. Trailing disclaimer paragraphs.
    drop_disclaimers(&mut kept);

    // 6. Tracking remnants.
    let joined = kept
        .iter()
        .filter(|l| l.is_empty() || !RE_JUNK_LINE.is_match(l))
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let stripped = if joined.contains("http") {
        RE_URL
            .replace_all(&joined, |caps: &regex::Captures| strip_tracking(&caps[0]))
            .into_owned()
    } else {
        joined
    };

    // 7. Collapse blank runs and trim.
    RE_NEWLINES
        .replace_all(&stripped, "\n\n")
        .trim()
        .to_string()
}

/// The lines without reply and forward headers:
/// - forward markers are dropped, the forwarded text stays (with the header block right
///   after the marker dropped);
/// - reply markers (`-----Original Message-----`) and Outlook header blocks cut the rest,
///   except in a forward, where only the marker and the header lines are dropped;
/// - attribution lines ("Am … schrieb …:") are dropped, the text after them stays.
fn strip_headers<'a>(lines: &[&'a str], is_forward: bool) -> Vec<&'a str> {
    let mut kept = Vec::with_capacity(lines.len());
    // The last non-empty line was a forward marker (or a reply marker in a forward).
    let mut after_marker = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.is_empty() {
            kept.push(line);
            i += 1;
            continue;
        }
        if RE_FORWARD_MARKER.is_match(line) {
            after_marker = true;
            i += 1;
            continue;
        }
        if RE_REPLY_MARKER.is_match(line) {
            if !is_forward {
                break;
            }
            after_marker = true;
            i += 1;
            continue;
        }
        if let Some(n) = attribution_lines(lines, i) {
            after_marker = false;
            i += n;
            continue;
        }
        let header_block =
            (after_marker && RE_HEADER_FIELD.is_match(line)) || is_outlook_block(lines, i);
        if header_block {
            if !is_forward && !after_marker {
                break;
            }
            while i < lines.len() && RE_HEADER_FIELD.is_match(lines[i]) {
                i += 1;
            }
            after_marker = false;
            continue;
        }
        after_marker = false;
        kept.push(line);
        i += 1;
    }
    kept
}

/// The number of lines (1, or 2 when wrapped) of an attribution starting at line `i`.
/// It must name an address, a time or a date to count.
fn attribution_lines(lines: &[&str], i: usize) -> Option<usize> {
    let line = lines[i];
    if RE_ATTRIBUTION.is_match(line) {
        return RE_ATTRIBUTION_TOKEN.is_match(line).then_some(1);
    }
    if !RE_ATTRIBUTION_START.is_match(line) || line.len() > WRAPPED_ATTRIBUTION_MAX {
        return None;
    }
    let next = lines.get(i + 1)?;
    if next.len() > WRAPPED_ATTRIBUTION_MAX {
        return None;
    }
    let joined = format!("{line} {next}");
    (RE_ATTRIBUTION.is_match(&joined) && RE_ATTRIBUTION_TOKEN.is_match(&joined)).then_some(2)
}

/// `Von:`/`From:` followed by `Gesendet:`/`Sent:`/`Datum:`/`Date:` within 4 lines.
fn is_outlook_block(lines: &[&str], i: usize) -> bool {
    RE_OUTLOOK_START.is_match(lines[i])
        && lines
            .iter()
            .skip(i + 1)
            .take(4)
            .any(|l| RE_OUTLOOK_FOLLOW.is_match(l))
}

fn drop_disclaimers(kept: &mut Vec<&str>) {
    loop {
        while kept.last().is_some_and(|l| l.trim().is_empty()) {
            kept.pop();
        }
        if kept.is_empty() {
            return;
        }
        let start = kept
            .iter()
            .rposition(|l| l.trim().is_empty())
            .map_or(0, |p| p + 1);
        let paragraph = kept[start..].join("\n");
        if RE_DISCLAIMER_START.is_match(&paragraph) && RE_DISCLAIMER_KEYWORD.is_match(&paragraph) {
            kept.truncate(start);
        } else {
            return;
        }
    }
}

fn is_tracking_param(param: &str) -> bool {
    let name = param.split('=').next().unwrap_or("").to_ascii_lowercase();
    name.starts_with("utm_") || matches!(name.as_str(), "fbclid" | "gclid" | "mc_cid" | "mc_eid")
}

fn strip_tracking(url: &str) -> String {
    let Some((base, rest)) = url.split_once('?') else {
        return url.to_string();
    };
    let (query, fragment) = match rest.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (rest, None),
    };
    let params: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty() && !is_tracking_param(p))
        .collect();
    let mut out = base.to_string();
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// SHA-256 hex over the lowercased text with all whitespace runs collapsed to
/// one space; `None` when nothing remains.
pub fn content_hash(clean: &str) -> Option<String> {
    let lowered = clean.to_lowercase();
    let collapsed = lowered.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(sha256_hex(collapsed.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_hash_digest_is_unchanged() {
        assert_eq!(
            content_hash(
                "Hallo  Welt
"
            )
            .as_deref(),
            Some("028fb9cd289c106642177d7bd4b6c5e107265b90f17f6b52a1cb0d7584264455")
        );
    }
    use std::time::{Duration, Instant};

    /// A mail that is not a forward.
    fn clean(body: &str) -> String {
        clean_text(body, false)
    }

    #[test]
    fn plain_text_is_kept() {
        let t = "Hallo Eva,\n\nder Termin passt.\n\nLG Tom";
        assert_eq!(clean(t), t);
    }

    #[test]
    fn quoted_lines_and_attribution_are_removed() {
        let q = "> Geht Dienstag?\n> LG";
        for att in [
            "Am 12.03.2026 um 10:00 schrieb Eva Muster <eva@x.de>:",
            "On Tue, Mar 12, 2026 at 10:00 AM Eva <eva@x.de> wrote:",
            "Am 12.03.2026 um 10:00 schrieb Eva Muster\n<eva@x.de>:",
            "On Tue, Mar 12, 2026 at 10:00 AM Eva\n<eva@x.de> wrote:",
        ] {
            assert_eq!(clean(&format!("Passt.\n\n{att}\n{q}")), "Passt.", "{att}");
        }
    }

    #[test]
    fn sentence_starting_with_am_or_on_is_kept() {
        let t = "Am Montag schreibe ich dir.\nOn the other hand, fine.\nDanke";
        assert_eq!(clean(t), t);
    }

    #[test]
    fn outlook_block_cuts_the_rest() {
        let t = "Danke!\n\nVon: Eva Muster\nGesendet: Dienstag, 12. März 2026 10:00\nAn: Tom\nBetreff: AW: Termin\n\nAlter Text";
        assert_eq!(clean(t), "Danke!");
    }

    #[test]
    fn in_a_forward_the_outlook_block_is_dropped_and_the_text_stays() {
        let t = "FYI\n\nVon: Lieferant <l@x.de>\nGesendet: Montag, 9. März 2026 08:00\nAn: Tom\nBetreff: Angebot 4711\n\nUnser Angebot 4711 über 12 Paletten Fliesen.";
        assert_eq!(
            clean_text(t, true),
            "FYI\n\nUnser Angebot 4711 über 12 Paletten Fliesen."
        );
    }

    #[test]
    fn a_line_starting_with_von_without_header_block_is_kept() {
        let t = "Von: mir aus gerne.\n\nBis dann";
        assert_eq!(clean(t), t);
    }

    #[test]
    fn original_message_marker_cuts() {
        for m in [
            "-----Original Message-----",
            "-----Ursprüngliche Nachricht-----",
        ] {
            assert_eq!(clean(&format!("Ok.\n\n{m}\nFrom: x\nalt")), "Ok.");
            // in a forward only the marker and the header lines go
            assert_eq!(
                clean_text(&format!("Ok.\n\n{m}\nFrom: x\nalt"), true),
                "Ok.\n\nalt"
            );
        }
    }

    #[test]
    fn forwarded_marker_line_is_dropped_and_the_text_stays() {
        for m in [
            "-------- Weitergeleitete Nachricht --------",
            "---------- Forwarded message ---------",
        ] {
            assert_eq!(
                clean(&format!("Siehe unten.\n\n{m}\nBetreff: x")),
                "Siehe unten."
            );
            assert_eq!(
                clean(&format!("Siehe unten.\n\n{m}\nBetreff: x\n\nDer Text.")),
                "Siehe unten.\n\nDer Text."
            );
        }
    }

    #[test]
    fn forwarded_text_and_bottom_posted_replies_stay() {
        let fwd = "zur Info\n\n---------- Forwarded message ---------\nVon: Lieferant <l@x.de>\n\
                   Datum: 12.03.2026\nBetreff: Angebot 4711\n\nUnser Angebot 4711 über 12 Paletten Fliesen.";
        assert_eq!(
            clean(fwd),
            "zur Info\n\nUnser Angebot 4711 über 12 Paletten Fliesen."
        );
        let bottom = "Am 12.03.2026 um 10:00 schrieb Eva Muster <eva@x.de>:\n> Geht Dienstag?\n\n\
                      Ja, Dienstag um 14 Uhr passt mir gut.";
        assert_eq!(clean(bottom), "Ja, Dienstag um 14 Uhr passt mir gut.");
    }

    #[test]
    fn inline_replies_keep_the_answers() {
        let t = "Hallo,\n\nOn Tue, Mar 12, 2026 at 10:00 AM Eva\n<eva@x.de> wrote:\n> Frage 1?\nAntwort 1\n> Frage 2?\nAntwort 2";
        assert_eq!(clean(t), "Hallo,\n\nAntwort 1\nAntwort 2");
    }

    #[test]
    fn attribution_needs_an_address_or_a_date() {
        let t = "Am Dienstag schrieb mir Eva, wir brauchen noch:\n- Fliesen\n- Kleber";
        assert_eq!(clean(t), t);
        let t = "On second thought she wrote:\nalles gut";
        assert_eq!(clean(t), t);
        // a date or a time is enough
        assert_eq!(clean("Ok.\nAm 12.03. schrieb Eva:\n> alt"), "Ok.");
        assert_eq!(clean("Ok.\nOn Monday 2026 Eva wrote:\n> alt"), "Ok.");
    }

    #[test]
    fn forward_subjects() {
        for s in [
            "WG: Angebot",
            "  fw: Angebot",
            "Fwd: Angebot",
            "TR: Angebot",
            "WG[2]: Angebot",
            "fwd[12]:Angebot",
        ] {
            assert!(is_forward_subject(s), "{s}");
        }
        for s in [
            "AW: WG: Angebot",
            "Re: Fwd: x",
            "Angebot",
            "FWD Angebot",
            "Fwdx: Angebot",
            "WG[x]: Angebot",
            "",
        ] {
            assert!(!is_forward_subject(s), "{s}");
        }
    }

    #[test]
    fn signature_delimiter_cuts() {
        assert_eq!(clean("Text\n\n-- \nTom Test\nTel 123"), "Text");
        assert_eq!(clean("Text\n\n--\nTom Test"), "Text");
    }

    #[test]
    fn signature_delimiter_far_from_the_end_is_kept() {
        let mut t = String::from("Text\n\n-- \n");
        for i in 0..40 {
            t.push_str(&format!("zeile {i}\n"));
        }
        let t = t.trim_end().to_string();
        assert_eq!(clean(&t), t);
    }

    #[test]
    fn disclaimer_paragraphs_are_dropped() {
        let de = "Bis morgen.\n\nDiese E-Mail ist vertraulich und nur für den Empfänger bestimmt.";
        assert_eq!(clean(de), "Bis morgen.");
        let en = "See you.\n\nThis email and any attachments are confidential and intended recipient only.\n\nThe information contained in this message is confidential.";
        assert_eq!(clean(en), "See you.");
    }

    #[test]
    fn paragraph_starting_like_a_disclaimer_without_keyword_is_kept() {
        let t = "Hallo.\n\nDiese E-Mail war ein Test, danke.";
        assert_eq!(clean(t), t);
    }

    #[test]
    fn tracking_remnants() {
        let t = "[image: Logo]\nAngebot: https://x.de/a?utm_source=nl&id=7&fbclid=abc\nIm Browser ansehen";
        assert_eq!(clean(t), "Angebot: https://x.de/a?id=7");
        assert_eq!(clean("https://x.de/a?utm_source=nl"), "https://x.de/a");
    }

    #[test]
    fn only_quote_and_signature_yields_empty() {
        assert_eq!(clean("> alt\n-- \nTom"), "");
    }

    #[test]
    fn zero_width_and_crlf_are_normalized() {
        assert_eq!(
            clean("Ha\u{200B}llo\u{FEFF}  \r\nWe\u{AD}lt\r\n\r\n\r\n\r\nEnde"),
            "Hallo\nWelt\n\nEnde"
        );
    }

    #[test]
    fn never_panics_on_odd_input() {
        let start = Instant::now();
        let inputs = [
            String::new(),
            ">".repeat(1 << 20),
            "Am ".repeat(200_000),
            "äöü€😀".repeat(100_000),
            "x".repeat(500_000),
        ];
        for i in &inputs {
            assert!(clean(i).len() <= i.len());
        }
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn content_hash_ignores_case_and_whitespace() {
        assert_eq!(content_hash("Hallo  Welt\n"), content_hash("hallo welt"));
        assert!(content_hash("Hallo Welt").is_some());
        assert_ne!(content_hash("hallo welt"), content_hash("hallo welten"));
        assert_eq!(content_hash(""), None);
        assert_eq!(content_hash("  \n"), None);
    }
}
