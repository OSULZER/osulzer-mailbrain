//! Collects the user's own sent mails per register (samples plus statistics) for the
//! writing-style guides, and looks up the form of address used with a recipient.
//!
//! Mail text is untrusted; everything here is linear (`regex`, no look-around).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::classify::{classify_register, is_auto_reply, is_english, Register};
use crate::db::folders::{self, FolderRole};
use crate::db::signatures;
use crate::mail::clean::is_forward_subject;

/// Fewer usable mails than this: no guide.
pub const MIN_SAMPLES: usize = 5;
/// Sample window: 24 months.
pub const WINDOW_SECS: i64 = 730 * 86_400;
/// A longer mail is cut and gets an ellipsis.
pub const PER_MAIL_CHARS: usize = 3_000;
/// At most this many samples per recipient address.
pub const MAX_PER_RECIPIENT: usize = 3;

/// Mails with fewer words of own text are skipped.
const MIN_WORDS: usize = 15;
/// Mails to more recipients (To+Cc) are circulars and skipped.
const MAX_RECIPIENTS: usize = 20;
/// A recipient lookup only looks at mails with at most this many To addresses.
const MAX_TO_FOR_LOOKUP: usize = 3;
const TOP_SHAPES: usize = 10;
const TOP_PHRASES: usize = 30;
const MIN_PHRASE_MAILS: usize = 3;

#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    pub date: i64,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StyleStats {
    pub mails_used: u32,
    /// English mails skipped among the sent mails read (reading stops once the samples
    /// are complete, so older ones are not counted).
    pub english_skipped: u32,
    /// Sent mails whose text is not indexed yet (the index is still running).
    pub not_indexed: u32,
    pub period_from: Option<i64>,
    pub period_to: Option<i64>,
    /// Greeting shapes with the share of mails in %, names replaced by `<Name>`.
    pub greetings: Vec<(String, u32)>,
    /// Closing shapes with the share of mails in %.
    pub closings: Vec<(String, u32)>,
    /// Frequent word groups with the number of mails they occur in.
    pub phrases: Vec<(String, u32)>,
    pub avg_sentence_words: f32,
    pub avg_mail_words: u32,
    pub share_lists_pct: u32,
    pub share_exclamation_pct: u32,
    pub share_emoji_pct: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct StyleSamples {
    pub register: Register,
    pub stats: StyleStats,
    pub samples: Vec<Sample>,
}

#[derive(Debug, thiserror::Error)]
pub enum SamplesError {
    #[error("the account has no Sent folder")]
    NoSentFolder,
    #[error("too few usable sent mails ({found}; {not_indexed} not indexed yet)")]
    TooFew { found: u32, not_indexed: u32 },
    #[error(transparent)]
    Db(#[from] crate::Error),
}

impl From<rusqlite::Error> for SamplesError {
    fn from(e: rusqlite::Error) -> Self {
        SamplesError::Db(e.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecipientRegister {
    Personal,
    Formal,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecipientInfo {
    pub register: RecipientRegister,
    /// Sent mails to the address that were considered (at most 3 To addresses, no
    /// forwards or auto replies).
    pub mails: u32,
    /// Date of the newest of those mails.
    pub last_date: Option<i64>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex is valid")
}

static RE_LIST: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?m)^[ \t]*(?:[-*•–]|\d{1,2}[.)])[ \t]+\S"));
static RE_SEGMENT: LazyLock<Regex> = LazyLock::new(|| re(r#"[.!?;:,\n()"„“]+"#));
static RE_SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(r"[.!?\n]+"));
static RE_CLOSING: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)Gruß|Grüße|Grüßen|\b(?:LG|VG|MfG)\b|Danke|Regards|Cheers|Servus|Baba")
});

const GREETING_WORDS: [&str; 20] = [
    "sehr", "geehrte", "geehrter", "hallo", "hi", "hey", "servus", "liebe", "lieber", "guten",
    "tag", "morgen", "grüß", "gott", "moin", "herr", "frau", "dr.", "zusammen", "alle",
];

const PHRASE_STOP: [&str; 40] = [
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "und",
    "oder", "aber", "ich", "du", "er", "sie", "es", "wir", "ihr", "mit", "von", "zu", "zum", "zur",
    "für", "auf", "in", "im", "an", "am", "ist", "sind", "war", "dass", "nicht", "auch", "bei",
    "so",
];

/// A sent mail as stored.
struct SentRow {
    id: i64,
    date: i64,
    subject: String,
    text: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
}

/// A usable mail: own text without signature.
struct Candidate {
    date: i64,
    /// First To address (lowercase), the key of the per-recipient cap.
    recipient: Option<String>,
    text: String,
}

fn addresses(json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.get("addr").and_then(|a| a.as_str()))
        .map(str::to_lowercase)
        .collect()
}

/// A mail's `clean_text` by id.
const TEXT_BY_ID: &str = "SELECT clean_text FROM messages WHERE id = ?1";

/// The id of the account's Sent folder.
fn sent_folder(c: &Connection, account_id: i64) -> Result<i64, SamplesError> {
    let (folder, _) =
        folders::role_folder(c, account_id, FolderRole::Sent)?.ok_or(SamplesError::NoSentFolder)?;
    Ok(folder.id)
}

/// Streams the sent mails of `folder` newest first to `each` until it returns `false`.
/// `to_filter` (lowercase, may be empty) is a pre-filter on the To column; callers still
/// compare exactly. With `with_text` each row read gets its `clean_text`, otherwise `text`
/// is `None`. Returns the number of rows read.
fn sent_rows(
    c: &Connection,
    folder: i64,
    to_filter: &str,
    with_text: bool,
    mut each: impl FnMut(SentRow) -> Result<bool, SamplesError>,
) -> Result<usize, SamplesError> {
    // The ORDER BY sorts all matching rows before the first one comes back, so the sort
    // carries no `clean_text`; it is fetched by id for the rows actually read.
    let mut stmt = c.prepare(
        "SELECT m.id, m.date, m.subject, m.to_json, m.cc_json
         FROM messages m
         WHERE m.id IN (SELECT message_id FROM message_locations WHERE folder_id = ?1)
           AND (?2 = '' OR instr(lower(m.to_json), ?2) > 0)
         ORDER BY m.date DESC, m.id DESC",
    )?;
    let mut text_stmt = if with_text {
        Some(c.prepare(TEXT_BY_ID)?)
    } else {
        None
    };
    let mut rows = stmt.query(rusqlite::params![folder, to_filter])?;
    let mut read = 0usize;
    while let Some(r) = rows.next()? {
        read += 1;
        let id: i64 = r.get(0)?;
        let text = match text_stmt.as_mut() {
            Some(stmt) => stmt.query_row([id], |t| t.get(0))?,
            None => None,
        };
        let row = SentRow {
            id,
            date: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
            subject: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            text,
            to: addresses(&r.get::<_, String>(3)?),
            cc: addresses(&r.get::<_, String>(4)?),
        };
        if !each(row)? {
            break;
        }
    }
    Ok(read)
}

/// Sent mails of `folder` whose text is not indexed yet.
fn count_not_indexed(c: &Connection, folder: i64) -> Result<u32, SamplesError> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM messages m
         WHERE m.id IN (SELECT message_id FROM message_locations WHERE folder_id = ?1)
           AND m.clean_text IS NULL",
        [folder],
        |r| r.get(0),
    )?)
}

/// The account's signatures as whitespace-token lists, longest first.
fn signature_tokens(c: &Connection, account_id: i64) -> Result<Vec<Vec<String>>, SamplesError> {
    let mut sigs: Vec<Vec<String>> = signatures::list(c, account_id)?
        .iter()
        .map(|s| {
            s.text
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|t| !t.is_empty())
        .collect();
    sigs.sort_by_key(|t| std::cmp::Reverse(t.len()));
    Ok(sigs)
}

/// Removes a known signature from the end of the text (compared with whitespace runs
/// collapsed); the rest keeps its line breaks.
fn strip_signature(text: &str, sigs: &[Vec<String>]) -> String {
    let base = text.as_ptr() as usize;
    let toks: Vec<(usize, &str)> = text
        .split_whitespace()
        .map(|t| (t.as_ptr() as usize - base, t))
        .collect();
    for sig in sigs {
        if toks.len() < sig.len() {
            continue;
        }
        let start = toks.len() - sig.len();
        if toks[start..].iter().zip(sig).all(|((_, t), s)| t == s) {
            let cut = toks.get(start).map_or(text.len(), |(off, _)| *off);
            return text[..cut].trim().to_string();
        }
    }
    text.trim().to_string()
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Cuts at `PER_MAIL_CHARS` on a char boundary and appends an ellipsis.
fn cap_text(text: &str) -> String {
    match text.char_indices().nth(PER_MAIL_CHARS) {
        Some((i, _)) => format!("{}…", text[..i].trim_end()),
        None => text.to_string(),
    }
}

/// Newest-first pick under the per-recipient cap and the budget, fed one candidate at a
/// time (candidates arrive newest first).
struct Picker {
    budget: usize,
    used: usize,
    per_recipient: HashMap<String, usize>,
    /// Picked candidates with their capped text, newest first.
    picked: Vec<(Candidate, String)>,
}

impl Picker {
    fn new(budget: usize) -> Self {
        Picker {
            budget,
            used: 0,
            per_recipient: HashMap::new(),
            picked: Vec::new(),
        }
    }

    /// Offers the next candidate; `false` once the budget is exhausted (no later
    /// candidate is picked then).
    fn offer(&mut self, cand: Candidate) -> bool {
        if let Some(r) = cand.recipient.as_deref() {
            if self.per_recipient.get(r).copied().unwrap_or(0) >= MAX_PER_RECIPIENT {
                return true;
            }
        }
        let text = cap_text(&cand.text);
        let len = text.chars().count();
        if self.used + len > self.budget {
            return false;
        }
        self.used += len;
        if let Some(r) = cand.recipient.as_deref() {
            *self.per_recipient.entry(r.to_string()).or_default() += 1;
        }
        self.picked.push((cand, text));
        true
    }

    /// Whether at least `MIN_SAMPLES` picks are not older than `cutoff`.
    fn window_full(&self, cutoff: i64) -> bool {
        // Picks are newest first: the `MIN_SAMPLES`-th one decides.
        self.picked
            .get(MIN_SAMPLES - 1)
            .is_some_and(|(c, _)| c.date >= cutoff)
    }
}

pub fn collect(
    c: &Connection,
    account_id: i64,
    register: Register,
    char_budget: usize,
    now: i64,
) -> Result<StyleSamples, SamplesError> {
    collect_counted(c, account_id, register, char_budget, now).map(|(s, _)| s)
}

/// `collect`, plus the number of sent mails read. Reading stops once the budget is
/// exhausted, or at the first mail older than the window when the window already holds
/// `MIN_SAMPLES` picks.
fn collect_counted(
    c: &Connection,
    account_id: i64,
    register: Register,
    char_budget: usize,
    now: i64,
) -> Result<(StyleSamples, usize), SamplesError> {
    let folder = sent_folder(c, account_id)?;
    let sigs = signature_tokens(c, account_id)?;
    let cutoff = now - WINDOW_SECS;
    let mut stats = StyleStats::default();
    let mut picker = Picker::new(char_budget);
    let read = sent_rows(c, folder, "", true, |row| {
        if row.date < cutoff && picker.window_full(cutoff) {
            return Ok(false);
        }
        let Some(raw) = row.text.as_deref() else {
            return Ok(true);
        };
        if is_forward_subject(&row.subject)
            || is_auto_reply(&row.subject, raw)
            || row.to.len() + row.cc.len() > MAX_RECIPIENTS
        {
            return Ok(true);
        }
        let own = strip_signature(raw, &sigs);
        if word_count(&own) < MIN_WORDS {
            return Ok(true);
        }
        if is_english(&own) {
            stats.english_skipped += 1;
            return Ok(true);
        }
        if classify_register(&own) != Some(register) {
            return Ok(true);
        }
        Ok(picker.offer(Candidate {
            date: row.date,
            recipient: row.to.first().cloned(),
            text: own,
        }))
    })?;
    stats.not_indexed = count_not_indexed(c, folder)?;

    let mut picked = picker.picked;
    let in_window = picked.iter().take_while(|(c, _)| c.date >= cutoff).count();
    if in_window >= MIN_SAMPLES {
        picked.truncate(in_window);
    }
    // Otherwise the window is too thin and the older picks refill it.
    if picked.len() < MIN_SAMPLES {
        return Err(SamplesError::TooFew {
            found: picked.len() as u32,
            not_indexed: stats.not_indexed,
        });
    }
    let texts: Vec<&str> = picked.iter().map(|(c, _)| c.text.as_str()).collect();
    fill_stats(&mut stats, &texts);
    stats.period_from = picked.iter().map(|(c, _)| c.date).min();
    stats.period_to = picked.iter().map(|(c, _)| c.date).max();
    let samples = picked
        .into_iter()
        .map(|(c, text)| Sample { date: c.date, text })
        .collect();
    Ok((
        StyleSamples {
            register,
            stats,
            samples,
        },
        read,
    ))
}

fn pct(count: usize, total: usize) -> u32 {
    ((count * 100 + total / 2) / total.max(1)) as u32
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF)
}

/// Statistics over the own texts of the chosen mails (`texts` is never empty).
fn fill_stats(stats: &mut StyleStats, texts: &[&str]) {
    let n = texts.len();
    stats.mails_used = n as u32;
    let words: usize = texts.iter().map(|t| word_count(t)).sum();
    stats.avg_mail_words = (words / n) as u32;
    let sentences: usize = texts
        .iter()
        .map(|t| {
            RE_SENTENCE
                .split(t)
                .filter(|s| !s.trim().is_empty())
                .count()
        })
        .sum();
    stats.avg_sentence_words = if sentences == 0 {
        0.0
    } else {
        (words as f32 / sentences as f32 * 10.0).round() / 10.0
    };
    stats.share_lists_pct = pct(texts.iter().filter(|t| RE_LIST.is_match(t)).count(), n);
    stats.share_exclamation_pct = pct(texts.iter().filter(|t| t.contains('!')).count(), n);
    stats.share_emoji_pct = pct(texts.iter().filter(|t| t.chars().any(is_emoji)).count(), n);
    stats.greetings = top_shapes(texts.iter().filter_map(|t| greeting_shape(t)), n);
    stats.closings = top_shapes(texts.iter().filter_map(|t| closing_shape(t)), n);
    stats.phrases = top_phrases(texts);
}

/// The most frequent shapes with their share of `n` mails in %.
fn top_shapes(shapes: impl Iterator<Item = String>, n: usize) -> Vec<(String, u32)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in shapes {
        *counts.entry(s).or_default() += 1;
    }
    let mut v: Vec<_> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(TOP_SHAPES);
    v.into_iter().map(|(s, k)| (s, pct(k, n))).collect()
}

/// First non-empty line (at most 60 chars): leading greeting words are kept, the rest
/// becomes `<Name>`.
fn greeting_shape(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.chars().count() > 60 {
        return None;
    }
    let mut out: Vec<&str> = Vec::new();
    for w in line.split_whitespace() {
        let clean = w.trim_end_matches([',', '!', ':', ';']);
        if GREETING_WORDS.contains(&clean.to_lowercase().as_str()) {
            out.push(clean);
        } else {
            if out.is_empty() {
                return None;
            }
            out.push("<Name>");
            break;
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// The last of the final 3 non-empty lines that holds a closing word (at most 40 chars),
/// cut at the first comma so that no name stays in.
fn closing_shape(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = &lines[lines.len().saturating_sub(3)..];
    let line = tail
        .iter()
        .rev()
        .find(|l| l.chars().count() <= 40 && RE_CLOSING.is_match(l))?;
    let head = line.split(',').next().unwrap_or(line);
    let head = head.trim().trim_end_matches(['!', '.']).trim();
    (!head.is_empty()).then(|| head.to_string())
}

/// Words (lowercase) written capitalised somewhere other than at a sentence start: likely
/// names or companies. German nouns land here too; phrases then lean on verbs and
/// function words.
fn capitalised_words(texts: &[&str]) -> HashSet<String> {
    let mut out = HashSet::new();
    for text in texts {
        for sentence in RE_SENTENCE.split(text) {
            for tok in sentence.split_whitespace().skip(1) {
                let tok = tok.trim_matches(|ch: char| !ch.is_alphanumeric());
                if tok.chars().next().is_some_and(char::is_uppercase) {
                    out.insert(tok.to_lowercase());
                }
            }
        }
    }
    out
}

/// The text without its first and last non-empty line (greeting and closing).
fn body_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    match lines.len() {
        0..=2 => String::new(),
        n => lines[1..n - 1].join("\n"),
    }
}

/// Lowercase 2-4-grams present in at least `MIN_PHRASE_MAILS` different mails, taken
/// from the body only and without likely names (see `capitalised_words`).
fn top_phrases(texts: &[&str]) -> Vec<(String, u32)> {
    let names = capitalised_words(texts);
    let mut counts: HashMap<String, u32> = HashMap::new();
    for text in texts {
        let mut seen: HashSet<String> = HashSet::new();
        for segment in RE_SEGMENT.split(&body_lines(text).to_lowercase()) {
            // Tokens with digits or `@` and likely names split the segment.
            let mut run: Vec<&str> = Vec::new();
            let mut runs: Vec<Vec<&str>> = Vec::new();
            for tok in segment.split_whitespace() {
                let tok = tok.trim_matches(|ch: char| !ch.is_alphanumeric());
                if tok.is_empty()
                    || tok.chars().any(|ch| ch.is_ascii_digit() || ch == '@')
                    || names.contains(tok)
                {
                    runs.push(std::mem::take(&mut run));
                } else {
                    run.push(tok);
                }
            }
            runs.push(run);
            for run in runs {
                for len in 2..=4usize {
                    for gram in run.windows(len) {
                        if gram.iter().all(|w| PHRASE_STOP.contains(w)) {
                            continue;
                        }
                        seen.insert(gram.join(" "));
                    }
                }
            }
        }
        for g in seen {
            *counts.entry(g).or_default() += 1;
        }
    }
    let mut v: Vec<_> = counts
        .into_iter()
        .filter(|(_, k)| *k as usize >= MIN_PHRASE_MAILS)
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(TOP_PHRASES);
    v
}

/// The form of address the user used with `address`: the newest mail to it (at most 3 To
/// addresses, no forward or auto reply) that classifies decides.
pub fn recipient_register(
    c: &Connection,
    account_id: i64,
    address: &str,
) -> Result<RecipientInfo, SamplesError> {
    let wanted = address.trim().to_lowercase();
    let folder = sent_folder(c, account_id)?;
    let sigs = signature_tokens(c, account_id)?;
    let mut info = RecipientInfo {
        register: RecipientRegister::Unknown,
        mails: 0,
        last_date: None,
    };
    // `mails` counts every match, so all rows are read; the text (needed for the auto
    // reply check and the register) only for rows that pass the address check.
    let mut text_stmt = c.prepare(TEXT_BY_ID)?;
    sent_rows(c, folder, &wanted, false, |row| {
        if row.to.len() > MAX_TO_FOR_LOOKUP
            || !row.to.contains(&wanted)
            || is_forward_subject(&row.subject)
        {
            return Ok(true);
        }
        let text: Option<String> = text_stmt.query_row([row.id], |r| r.get(0))?;
        if is_auto_reply(&row.subject, text.as_deref().unwrap_or("")) {
            return Ok(true);
        }
        info.mails += 1;
        info.last_date.get_or_insert(row.date);
        if info.register != RecipientRegister::Unknown {
            return Ok(true);
        }
        if let Some(text) = text.as_deref() {
            info.register = match classify_register(&strip_signature(text, &sigs)) {
                Some(Register::Formal) => RecipientRegister::Formal,
                Some(Register::Personal) => RecipientRegister::Personal,
                None => RecipientRegister::Unknown,
            };
        }
        Ok(true)
    })?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_sent, new_account};
    use crate::db::{accounts, Db};

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    const FORMAL: &str = "ich melde mich wegen des Termins und bitte Sie um eine kurze Rückmeldung zu den offenen Punkten.";
    const PERSONAL: &str = "ich melde mich wegen des Termins und bitte dich um eine kurze Rückmeldung zu den offenen Punkten.";

    struct Fx {
        db: Db,
        account: i64,
        sent: i64,
        next_uid: std::cell::Cell<u32>,
    }

    fn fx() -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (account, sent) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("me@x.at"), 1)?;
                let f = folders::upsert(c, a, "Sent", Some(FolderRole::Sent))?;
                Ok((a, f))
            })
            .unwrap();
        Fx {
            db,
            account,
            sent,
            next_uid: std::cell::Cell::new(1),
        }
    }

    impl Fx {
        /// Adds a sent mail `age` days old.
        fn sent_mail(&self, key: &str, age: i64, to: &[&str], subject: &str, text: Option<&str>) {
            let uid = self.next_uid.replace(self.next_uid.get() + 1);
            self.db
                .write(|c| {
                    add_sent(
                        c,
                        key,
                        NOW - age * DAY,
                        self.sent,
                        uid,
                        to,
                        &[],
                        subject,
                        text,
                    );
                    Ok(())
                })
                .unwrap();
        }

        fn collect(&self, r: Register, budget: usize) -> Result<StyleSamples, SamplesError> {
            self.db
                .read(|c| Ok(collect(c, self.account, r, budget, NOW)))
                .unwrap()
        }
    }

    fn formal(i: usize) -> String {
        format!("Sehr geehrte Frau Muster,\n\n{FORMAL} Nummer-{i}\n\nFreundliche Grüße")
    }

    fn personal(greeting: &str) -> String {
        format!("{greeting},\n\n{PERSONAL}\n\nLiebe Grüße")
    }

    #[test]
    fn collect_uses_only_sent_and_register() {
        let f = fx();
        for i in 0..6 {
            let to = format!("f{i}@x.at");
            f.sent_mail(
                &format!("f{i}"),
                i,
                &[&to],
                "Termin",
                Some(&formal(i as usize)),
            );
            let to = format!("p{i}@x.at");
            f.sent_mail(
                &format!("p{i}"),
                i,
                &[&to],
                "Termin",
                Some(&personal("Hallo Eva")),
            );
        }
        f.db.write(|c| {
            let inbox = folders::upsert(c, f.account, "INBOX", None)?;
            add_sent(
                c,
                "in",
                NOW - DAY,
                inbox,
                1,
                &["me@x.at"],
                &[],
                "x",
                Some(&formal(99)),
            );
            Ok(())
        })
        .unwrap();
        let s = f.collect(Register::Formal, 30_000).unwrap();
        assert_eq!(s.samples.len(), 6);
        assert!(s.samples.iter().all(|x| x.text.contains("bitte Sie")));
        assert!(s.samples.iter().all(|x| !x.text.contains("Nummer-99")));
        assert_eq!(s.stats.mails_used, 6);
        assert_eq!(s.register, Register::Formal);
        assert!(s.samples[0].date >= s.samples[5].date);
    }

    #[test]
    fn collect_skips_forward_auto_short_rundmail_english() {
        let f = fx();
        for i in 0..6 {
            let to = format!("f{i}@x.at");
            f.sent_mail(
                &format!("f{i}"),
                i,
                &[&to],
                "Termin",
                Some(&formal(i as usize)),
            );
        }
        f.sent_mail("fwd", 1, &["a@x.at"], "Fwd: Termin", Some(&formal(101)));
        f.sent_mail("auto", 1, &["b@x.at"], "Abwesenheit", Some(&formal(102)));
        f.sent_mail(
            "short",
            1,
            &["c@x.at"],
            "Termin",
            Some("Sehr geehrte Frau Muster, bitte Sie kurz Nummer-103"),
        );
        let many: Vec<String> = (0..21).map(|i| format!("r{i}@x.at")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        f.sent_mail("circular", 1, &many, "Termin", Some(&formal(104)));
        f.sent_mail(
            "english",
            1,
            &["d@x.at"],
            "Meeting",
            Some("Please send the report to the team and thanks for the help with this that you need today Nummer-105"),
        );
        let s = f.collect(Register::Formal, 30_000).unwrap();
        assert_eq!(s.samples.len(), 6);
        for n in 101..=105 {
            assert!(
                s.samples
                    .iter()
                    .all(|x| !x.text.contains(&format!("Nummer-{n}"))),
                "{n}"
            );
        }
        assert_eq!(s.stats.english_skipped, 1);
    }

    #[test]
    fn collect_max_three_per_recipient() {
        let f = fx();
        for i in 0..5 {
            let text = format!("{} Ref-eva", formal(i as usize));
            f.sent_mail(&format!("e{i}"), i, &["eva@x.at"], "T", Some(&text));
        }
        for i in 0..4 {
            let to = format!("o{i}@x.at");
            f.sent_mail(
                &format!("o{i}"),
                i + 10,
                &[&to],
                "T",
                Some(&formal(50 + i as usize)),
            );
        }
        let s = f.collect(Register::Formal, 30_000).unwrap();
        assert_eq!(
            s.samples
                .iter()
                .filter(|x| x.text.contains("Ref-eva"))
                .count(),
            3
        );
        assert_eq!(s.samples.len(), 7);
    }

    #[test]
    fn collect_respects_budget_and_cap() {
        let f = fx();
        let long = format!(
            "Sehr geehrte Frau Muster,\n\n{}",
            "Ich bitte Sie um Rückmeldung. ".repeat(170)
        );
        assert!(long.chars().count() > 5_000);
        f.sent_mail("long", 0, &["l@x.at"], "T", Some(&long));
        let mid = format!(
            "Sehr geehrte Frau Muster,\n\n{}",
            "Ich bitte Sie um Rückmeldung. ".repeat(48)
        );
        for i in 0..7 {
            let to = format!("m{i}@x.at");
            f.sent_mail(&format!("m{i}"), i + 1, &[&to], "T", Some(&mid));
        }
        let s = f.collect(Register::Formal, 10_000).unwrap();
        let first = &s.samples[0].text;
        assert!(first.chars().count() <= PER_MAIL_CHARS + 1);
        assert!(first.ends_with('…'));
        let sum: usize = s.samples.iter().map(|x| x.text.chars().count()).sum();
        assert!(sum <= 10_000, "{sum}");
        assert_eq!(s.samples.len(), 5);
    }

    #[test]
    fn collect_strips_known_signature() {
        let f = fx();
        f.db.write(|c| {
            signatures::create(
                c,
                f.account,
                "std",
                "Max Mustermann\nMusterfirma GmbH\nTel 123",
                None,
                1,
            )?;
            Ok(())
        })
        .unwrap();
        for i in 0..6 {
            let to = format!("f{i}@x.at");
            let text = format!(
                "{}\n\nMax  Mustermann\n\nMusterfirma GmbH\nTel 123",
                formal(i as usize)
            );
            f.sent_mail(&format!("f{i}"), i, &[&to], "T", Some(&text));
        }
        let s = f.collect(Register::Formal, 30_000).unwrap();
        assert_eq!(s.samples.len(), 6);
        for x in &s.samples {
            assert!(!x.text.contains("Musterfirma"), "{}", x.text);
            assert!(x.text.ends_with("Freundliche Grüße"), "{}", x.text);
        }
    }

    #[test]
    fn collect_greeting_hides_names() {
        let f = fx();
        for i in 0..6 {
            let g = if i % 2 == 0 {
                "Hallo Eva"
            } else {
                "Hallo Toni"
            };
            let to = format!("p{i}@x.at");
            f.sent_mail(&format!("p{i}"), i, &[&to], "T", Some(&personal(g)));
        }
        let s = f.collect(Register::Personal, 30_000).unwrap();
        assert!(
            s.stats
                .greetings
                .contains(&("Hallo <Name>".to_string(), 100)),
            "{:?}",
            s.stats.greetings
        );
        let all = serde_json::to_string(&s.stats).unwrap().to_lowercase();
        assert!(!all.contains("eva") && !all.contains("toni"), "{all}");
        assert!(
            s.stats.closings.contains(&("Liebe Grüße".to_string(), 100)),
            "{:?}",
            s.stats.closings
        );
        assert_eq!(s.stats.share_lists_pct, 0);
    }

    #[test]
    fn collect_phrases_hold_no_names() {
        let f = fx();
        for i in 0..6 {
            let g = if i % 2 == 0 {
                "Sehr geehrte Frau Huber"
            } else {
                "Hallo Eva"
            };
            let text = format!(
                "{g},\n\nich melde mich wie mit Eva besprochen wegen der Musterfirma Huber und \
                 bitte dich um eine kurze Rückmeldung bis morgen.\nEva hat schon zugesagt.\n\n\
                 Liebe Grüße\nToni Mustermann"
            );
            let to = format!("p{i}@x.at");
            f.sent_mail(&format!("p{i}"), i, &[&to], "T", Some(&text));
        }
        let s = f.collect(Register::Personal, 30_000).unwrap();
        let all = serde_json::to_string(&s.stats).unwrap().to_lowercase();
        for name in ["eva", "huber", "musterfirma", "toni", "mustermann"] {
            assert!(!all.contains(name), "{name}: {all}");
        }
        assert!(
            s.stats.phrases.iter().any(|(p, _)| p == "melde mich"),
            "{:?}",
            s.stats.phrases
        );
    }

    #[test]
    fn collect_too_few_reports_not_indexed() {
        let f = fx();
        for i in 0..3 {
            let to = format!("f{i}@x.at");
            f.sent_mail(&format!("f{i}"), i, &[&to], "T", Some(&formal(i as usize)));
        }
        for i in 0..4 {
            let to = format!("n{i}@x.at");
            f.sent_mail(&format!("n{i}"), i, &[&to], "T", None);
        }
        match f.collect(Register::Formal, 30_000) {
            Err(SamplesError::TooFew {
                found: 3,
                not_indexed: 4,
            }) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn collect_without_sent_folder() {
        let db = Db::open_in_memory().unwrap();
        let a = db
            .write(|c| accounts::insert(c, &new_account("me@x.at"), 1))
            .unwrap();
        let r = db
            .read(|c| Ok(collect(c, a, Register::Formal, 30_000, NOW)))
            .unwrap();
        assert!(matches!(r, Err(SamplesError::NoSentFolder)));
        let r = db.read(|c| Ok(recipient_register(c, a, "x@x.at"))).unwrap();
        assert!(matches!(r, Err(SamplesError::NoSentFolder)));
    }

    #[test]
    fn collect_refills_from_older_mails_when_window_is_thin() {
        let f = fx();
        for i in 0..2 {
            let to = format!("n{i}@x.at");
            f.sent_mail(&format!("n{i}"), i, &[&to], "T", Some(&formal(i as usize)));
        }
        for i in 0..4 {
            let to = format!("o{i}@x.at");
            f.sent_mail(
                &format!("o{i}"),
                800 + i,
                &[&to],
                "T",
                Some(&formal(10 + i as usize)),
            );
        }
        assert_eq!(
            f.collect(Register::Formal, 30_000).unwrap().samples.len(),
            6
        );
        // Enough in the window: older mails stay out.
        for i in 0..4 {
            let to = format!("w{i}@x.at");
            f.sent_mail(
                &format!("w{i}"),
                5 + i,
                &[&to],
                "T",
                Some(&formal(20 + i as usize)),
            );
        }
        assert_eq!(
            f.collect(Register::Formal, 30_000).unwrap().samples.len(),
            6
        );
    }

    #[test]
    fn collect_stops_reading_once_the_budget_is_full() {
        let f = fx();
        for i in 0..300 {
            let to = format!("r{i}@x.at");
            let text = format!(
                "{}\n\n{}",
                formal(i),
                "Ich bitte Sie um Rückmeldung. ".repeat(12)
            );
            assert!((450..=550).contains(&text.chars().count()));
            f.sent_mail(&format!("r{i}"), i as i64, &[&to], "T", Some(&text));
        }
        let (s, read) =
            f.db.read(|c| Ok(collect_counted(c, f.account, Register::Formal, 5_000, NOW)))
                .unwrap()
                .unwrap();
        assert!(s.samples.len() >= MIN_SAMPLES);
        assert!(read < 30, "{read} rows read");
    }

    #[test]
    fn collect_returns_the_same_samples_as_a_full_scan() {
        let f = fx();
        for (i, age) in [0, 2, 4, 6].into_iter().enumerate() {
            let to = format!("f{i}@x.at");
            f.sent_mail(&format!("f{i}"), age, &[&to], "T", Some(&formal(i)));
        }
        for (i, age) in [1, 3, 5, 7, 9].into_iter().enumerate() {
            let text = format!("{} Ref-eva", formal(20 + i));
            f.sent_mail(&format!("e{i}"), age, &["eva@x.at"], "T", Some(&text));
        }
        for i in 0..4 {
            let to = format!("p{i}@x.at");
            f.sent_mail(
                &format!("p{i}"),
                i,
                &[&to],
                "T",
                Some(&personal("Hallo Eva")),
            );
        }
        f.sent_mail("fwd", 2, &["a@x.at"], "Fwd: Termin", Some(&formal(101)));
        f.sent_mail("auto", 3, &["b@x.at"], "Abwesenheit", Some(&formal(102)));
        f.sent_mail(
            "english",
            4,
            &["d@x.at"],
            "Meeting",
            Some("Please send the report to the team and thanks for the help with this that you need today Nummer-105"),
        );
        for (i, age) in [1, 8, 900].into_iter().enumerate() {
            let to = format!("n{i}@x.at");
            f.sent_mail(&format!("n{i}"), age, &[&to], "T", None);
        }
        for (i, age) in [800, 801].into_iter().enumerate() {
            let to = format!("o{i}@x.at");
            f.sent_mail(&format!("o{i}"), age, &[&to], "T", Some(&formal(40 + i)));
        }
        let s = f.collect(Register::Formal, 30_000).unwrap();
        // Recorded from the full-scan implementation (commit eff77f5).
        let dates: Vec<i64> = s.samples.iter().map(|x| (NOW - x.date) / DAY).collect();
        assert_eq!(dates, [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(s.stats.mails_used, 7);
        assert_eq!(s.stats.not_indexed, 3);
        assert_eq!(s.stats.english_skipped, 1);
        assert_eq!(s.stats.period_from, Some(NOW - 6 * DAY));
        assert_eq!(s.stats.period_to, Some(NOW));
    }

    #[test]
    fn thin_window_falls_back_to_older_mails() {
        let f = fx();
        for i in 0..2 {
            let to = format!("n{i}@x.at");
            f.sent_mail(&format!("n{i}"), i, &[&to], "T", Some(&formal(i as usize)));
        }
        for i in 0..6 {
            let to = format!("o{i}@x.at");
            f.sent_mail(
                &format!("o{i}"),
                800 + 10 * i,
                &[&to],
                "T",
                Some(&formal(10 + i as usize)),
            );
        }
        let s = f.collect(Register::Formal, 30_000).unwrap();
        assert_eq!(s.samples.len(), 8);
        assert_eq!(s.stats.mails_used, 8);
        assert_eq!(s.stats.period_from, Some(NOW - 850 * DAY));
        assert_eq!(s.stats.period_to, Some(NOW));
    }

    #[test]
    fn recipient_register_follows_latest() {
        let f = fx();
        f.sent_mail("old", 30, &["eva@x.at"], "T", Some(&formal(1)));
        f.sent_mail("new", 2, &["Eva@X.at"], "T", Some(&personal("Hallo Eva")));
        f.db.write(|c| {
            add_sent(
                c,
                "cc",
                NOW - DAY,
                f.sent,
                9_999,
                &["boss@x.at"],
                &["cc@x.at"],
                "T",
                Some(&formal(2)),
            );
            Ok(())
        })
        .unwrap();
        let info =
            f.db.read(|c| Ok(recipient_register(c, f.account, "eva@x.at")))
                .unwrap()
                .unwrap();
        assert_eq!(info.register, RecipientRegister::Personal);
        assert_eq!(info.mails, 2);
        assert_eq!(info.last_date, Some(NOW - 2 * DAY));
        let info =
            f.db.read(|c| Ok(recipient_register(c, f.account, "cc@x.at")))
                .unwrap()
                .unwrap();
        assert_eq!(info.register, RecipientRegister::Unknown);
        assert_eq!(info.mails, 0);
        assert_eq!(info.last_date, None);
    }

    fn lookup(f: &Fx, address: &str) -> RecipientInfo {
        f.db.read(|c| Ok(recipient_register(c, f.account, address)))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn recipient_register_skips_forwards() {
        let f = fx();
        f.sent_mail("old", 30, &["eva@x.at"], "T", Some(&personal("Hallo Eva")));
        f.sent_mail("fwd", 2, &["eva@x.at"], "WG: T", Some(&formal(1)));
        let info = lookup(&f, "eva@x.at");
        assert_eq!(info.register, RecipientRegister::Personal);
        assert_eq!(info.mails, 1);
        assert_eq!(info.last_date, Some(NOW - 30 * DAY));
    }

    #[test]
    fn recipient_register_skips_auto_replies() {
        let f = fx();
        f.sent_mail("old", 30, &["eva@x.at"], "T", Some(&personal("Hallo Eva")));
        f.sent_mail("auto", 2, &["eva@x.at"], "Abwesenheit", Some(&formal(1)));
        let info = lookup(&f, "eva@x.at");
        assert_eq!(info.register, RecipientRegister::Personal);
        assert_eq!(info.mails, 1);
    }

    #[test]
    fn recipient_register_older_decides_when_newest_is_unclear() {
        let f = fx();
        f.sent_mail("old", 30, &["eva@x.at"], "T", Some(&formal(1)));
        f.sent_mail(
            "new",
            2,
            &["eva@x.at"],
            "T",
            Some("Danke für die Info, passt so."),
        );
        let info = lookup(&f, "eva@x.at");
        assert_eq!(info.register, RecipientRegister::Formal);
        assert_eq!(info.mails, 2);
        assert_eq!(info.last_date, Some(NOW - 2 * DAY));
    }

    #[test]
    fn recipient_register_ignores_mails_to_more_than_three() {
        let f = fx();
        f.sent_mail("old", 30, &["eva@x.at"], "T", Some(&personal("Hallo Eva")));
        f.sent_mail(
            "group",
            2,
            &["eva@x.at", "a@x.at", "b@x.at", "c@x.at"],
            "T",
            Some(&formal(1)),
        );
        let info = lookup(&f, "eva@x.at");
        assert_eq!(info.register, RecipientRegister::Personal);
        assert_eq!(info.mails, 1);
    }
}
