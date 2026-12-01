//! Deterministic classifiers for sent mails: formal/personal address (Sie/Du),
//! English text and auto replies.
//!
//! Input is untrusted mail text, so everything is linear: `regex` only, no
//! look-around.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex is valid")
}

/// Form of address of a mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Register {
    /// Sie-form.
    Formal,
    /// Du-form.
    Personal,
}

impl Register {
    pub const ALL: [Register; 2] = [Register::Formal, Register::Personal];

    pub fn as_str(self) -> &'static str {
        match self {
            Register::Formal => "formal",
            Register::Personal => "personal",
        }
    }

    pub fn parse(s: &str) -> Option<Register> {
        match s.trim().to_lowercase().as_str() {
            "formal" => Some(Register::Formal),
            "personal" => Some(Register::Personal),
            _ => None,
        }
    }
}

static RE_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\p{L}+"));
static RE_SIE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:Sie|Ihnen|Ihr|Ihre|Ihrem|Ihren|Ihrer|Ihres)$"));
static RE_DU: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:du|dich|dir|dein|deine|deinem|deinen|deiner|deines|euch|euer|eure|eurem|euren|eurer|eures)$",
    )
});
static RE_FORMAL_GREETING: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(?:sehr geehrte\p{L}*|(?:grüß gott|guten (?:tag|morgen|abend)|hallo|hi|hey|servus|liebe\p{L}*|moin)[,!]?)\s+(?:herr|herrn|frau)\b",
    )
});
static RE_PERSONAL_GREETING: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^\s*(?:hallo|hi|hey|servus|liebe|lieber|moin)[,!]?\s+\p{L}+"));
static RE_AUTO_SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:abwesenheit|automatische antwort|out of office|autoreply|auto-reply|automatic reply)",
    )
});
static RE_AUTO_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:bin (?:bis|ab) .{0,40}(?:nicht im büro|abwesend|im urlaub)|out of (?:the )?office)")
});

const EN_STOP: [&str; 14] = [
    "the", "and", "you", "to", "of", "for", "is", "we", "please", "thanks", "regards", "with",
    "this", "that",
];
const DE_STOP: [&str; 14] = [
    "und", "der", "die", "das", "ich", "sie", "nicht", "mit", "für", "ist", "wir", "bitte",
    "danke", "grüße",
];

/// True if the text before `start` ends a sentence or a line (or is empty).
fn at_sentence_start(text: &str, start: usize) -> bool {
    let before = text[..start].trim_end_matches([' ', '\t']);
    match before.chars().next_back() {
        None => true,
        Some(c) => matches!(c, '\n' | '\r' | '.' | '!' | '?' | ':'),
    }
}

/// Classifies the form of address: pronouns first, the greeting as fallback.
/// `None` when undecidable or contradictory.
pub fn classify_register(text: &str) -> Option<Register> {
    let (mut sie, mut du) = (false, false);
    for m in RE_WORD.find_iter(text) {
        let w = m.as_str();
        if RE_SIE.is_match(w) && !at_sentence_start(text, m.start()) {
            sie = true;
        } else if RE_DU.is_match(w) {
            du = true;
        }
    }
    match (sie, du) {
        (true, false) => return Some(Register::Formal),
        (false, true) => return Some(Register::Personal),
        (true, true) => return None,
        (false, false) => {}
    }
    let first = text.lines().find(|l| !l.trim().is_empty())?;
    if RE_FORMAL_GREETING.is_match(first) {
        Some(Register::Formal)
    } else if RE_PERSONAL_GREETING.is_match(first) {
        Some(Register::Personal)
    } else {
        None
    }
}

/// Heuristic: at least 8 words and English stopwords at least twice as
/// frequent as German ones.
pub fn is_english(text: &str) -> bool {
    let (mut words, mut en, mut de) = (0usize, 0usize, 0usize);
    for m in RE_WORD.find_iter(text) {
        words += 1;
        let w = m.as_str().to_lowercase();
        if EN_STOP.contains(&w.as_str()) {
            en += 1;
        }
        if DE_STOP.contains(&w.as_str()) {
            de += 1;
        }
    }
    words >= 8 && en > 0 && en >= 2 * de
}

/// Detects out-of-office / automatic replies by subject or opening text.
pub fn is_auto_reply(subject: &str, text: &str) -> bool {
    if RE_AUTO_SUBJECT.is_match(subject.trim_start()) {
        return true;
    }
    let head: String = text.chars().take(300).collect();
    RE_AUTO_TEXT.is_match(&head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_register_table() {
        let cases = [
            (
                "Sehr geehrte Frau Maier,\n\nanbei das Angebot.",
                Some(Register::Formal),
            ),
            (
                "Hallo Herr Maier,\n\nkönnen Sie mir das bis Freitag schicken?",
                Some(Register::Formal),
            ),
            (
                "Grüß Gott Herr Huber,\nwie besprochen.",
                Some(Register::Formal),
            ),
            (
                "Servus Toni,\n\npasst, ich schick dir das morgen.",
                Some(Register::Personal),
            ),
            (
                "Hallo Eva,\n\nanbei die Unterlagen.",
                Some(Register::Personal),
            ),
            (
                "Liebe Frau Berger,\nanbei die Unterlagen.",
                Some(Register::Formal),
            ),
            (
                "Hallo zusammen,\nkönnt ihr euch das ansehen?",
                Some(Register::Personal),
            ),
            (
                "Sie hat gesagt, dass dir das passt.",
                Some(Register::Personal),
            ),
            ("Können Sie mir sagen, ob du kommst?", None),
            ("anbei.", None),
        ];
        for (text, want) in cases {
            assert_eq!(classify_register(text), want, "{text}");
        }
    }

    #[test]
    fn register_parse_roundtrip() {
        for r in Register::ALL {
            assert_eq!(Register::parse(r.as_str()), Some(r));
        }
        assert_eq!(Register::parse("x"), None);
    }

    #[test]
    fn is_english_detects_english() {
        assert!(is_english(
            "Hi Tom, thanks for the quick reply, we will send you the offer this week."
        ));
        assert!(!is_english(
            "Servus Toni,\n\npasst, ich schick dir das morgen."
        ));
    }

    #[test]
    fn is_auto_reply_patterns() {
        assert!(is_auto_reply("Automatische Antwort: Rechnung", "Hallo"));
        assert!(is_auto_reply("Re: x", "Ich bin bis 3. März nicht im Büro."));
        assert!(!is_auto_reply("Rechnung", "Anbei die Rechnung für März."));
    }
}
