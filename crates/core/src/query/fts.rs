//! Turns free user text into a safe FTS5 `MATCH` expression.
//!
//! Every term is emitted as a quoted string, so no FTS5 operator, column filter or
//! syntax character from the input survives.

/// Upper bound of OR terms (variants included), so a huge query stays cheap.
const MAX_TERMS: usize = 64;
/// A trailing `*` makes a prefix term only after at least this many chars.
const MIN_PREFIX_CHARS: usize = 3;

/// `None` when no searchable token remains.
pub fn match_expr(query: &str) -> Option<String> {
    let chars: Vec<char> = query.chars().collect();
    let mut terms: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' {
            // a phrase runs to the next quote (or the end)
            let end = chars[i + 1..]
                .iter()
                .position(|&c| c == '"')
                .map_or(chars.len(), |p| i + 1 + p);
            let words = tokens(&chars[i + 1..end]);
            if !words.is_empty() {
                push(&mut terms, quote(&words.join(" "), false));
            }
            i = end + 1;
        } else if chars[i].is_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let prefix = chars.get(i) == Some(&'*') && i - start >= MIN_PREFIX_CHARS;
            for form in forms(&word) {
                push(&mut terms, quote(&form, prefix));
            }
        } else {
            i += 1;
        }
    }
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

fn push(terms: &mut Vec<String>, term: String) {
    if terms.len() < MAX_TERMS && !terms.contains(&term) {
        terms.push(term);
    }
}

/// Runs of letters and digits.
fn tokens(chars: &[char]) -> Vec<String> {
    chars
        .split(|c| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.iter().collect())
        .collect()
}

/// `word` holds letters and digits only, so it never contains a quote.
fn quote(word: &str, prefix: bool) -> String {
    if prefix {
        format!("\"{word}\"*")
    } else {
        format!("\"{word}\"")
    }
}

/// The word and its German spelling variants (`ae`→`a` etc., `ä`→`ae` etc., `ss`↔`ß`).
fn forms(word: &str) -> Vec<String> {
    let mut out = vec![word.to_string()];
    for variant in [
        replace_pairs(word, &[("ae", "a"), ("oe", "o"), ("ue", "u")]),
        transcribe_umlauts(word),
        transcribe_umlauts(word).replace('ß', "ss"),
        replace_pairs(word, &[("ss", "ß")]),
        word.replace('ß', "ss"),
    ] {
        if !out.contains(&variant) {
            out.push(variant);
        }
    }
    out
}

/// `ä`→`ae`, `ö`→`oe`, `ü`→`ue` (either case; FTS matching ignores case anyway).
fn transcribe_umlauts(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 4);
    for ch in word.chars() {
        match ch {
            'ä' | 'Ä' => out.push_str("ae"),
            'ö' | 'Ö' => out.push_str("oe"),
            'ü' | 'Ü' => out.push_str("ue"),
            other => out.push(other),
        }
    }
    out
}

/// Replaces each two-letter pattern, matched case-insensitively, by its lowercase
/// replacement (FTS matching ignores case anyway).
fn replace_pairs(word: &str, pats: &[(&str, &str)]) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(next) = chars.get(i + 1) {
            let pair: String = [chars[i], *next]
                .iter()
                .flat_map(|c| c.to_lowercase())
                .collect();
            if let Some((_, rep)) = pats.iter().find(|(p, _)| *p == pair) {
                out.push_str(rep);
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn expr(q: &str) -> String {
        match_expr(q).unwrap_or_else(|| panic!("no expression for {q:?}"))
    }

    #[test]
    fn plain_words_are_or_joined_and_quoted() {
        assert_eq!(expr("Rechnung März"), r#""Rechnung" OR "März" OR "Maerz""#);
    }

    #[test]
    fn phrase_is_kept() {
        assert_eq!(
            expr(r#""offene Rechnung" Wien"#),
            r#""offene Rechnung" OR "Wien""#
        );
    }

    #[test]
    fn operators_and_punctuation_are_neutralized() {
        let e = expr(r#"AND OR NOT NEAR( -x col:y ^z ""#);
        assert_eq!(
            e,
            r#""AND" OR "OR" OR "NOT" OR "NEAR" OR "x" OR "col" OR "y" OR "z""#
        );
        let db = Db::open_in_memory().unwrap();
        let n: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
                    [&e],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn only_punctuation_is_none() {
        assert_eq!(match_expr("-- ** ()"), None);
        assert_eq!(match_expr(""), None);
        assert_eq!(match_expr(r#""" "#), None);
    }

    #[test]
    fn german_variants() {
        assert!(expr("Strasse").contains(r#""Strasse" OR "Straße""#));
        assert!(expr("Buero").contains(r#""Buro""#));
        assert!(expr("Größe").contains(r#""Grösse""#));
        // umlauts also the other way
        assert!(expr("Müller").contains(r#""Mueller""#));
        assert!(expr("Größe").contains(r#""Groesse""#));
        assert!(expr("ÄRGER").contains(r#""aeRGER""#));
    }

    #[test]
    fn umlaut_query_finds_the_transcribed_spelling() {
        let db = Db::open_in_memory().unwrap();
        let n: i64 = db
            .write(|c| {
                c.execute(
                    "INSERT INTO messages (message_key, created_at) VALUES ('k', 1)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO chunks (message_id, seq, context, text)
                     VALUES (1, 0, 'Betreff: x', 'Gruss von Herrn Mueller')",
                    [],
                )?;
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
                    [expr("Müller")],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn prefix_star() {
        assert_eq!(expr("rechn*"), r#""rechn"*"#);
        assert_eq!(expr("re*"), r#""re""#);
    }
}
