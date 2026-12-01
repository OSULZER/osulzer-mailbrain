//! The allowed-recipient gate for sending. Judged on the envelope addresses exactly as the
//! SMTP layer delivers them: both the address and every stored entry go through the same
//! IDNA/UTS #46 domain conversion (`smtp::ascii_domain`) and ASCII-only lowercasing before
//! they are compared, so a Unicode spelling and its punycode match each other, while a
//! lookalike domain (other code points) never matches an ASCII entry. Unicode case folding is
//! never applied (it maps e.g. KELVIN SIGN to `k`), and an address with a non-ASCII local
//! part only matches domain entries, never a full-address entry.

use rusqlite::Connection;

use super::smtp::ascii_domain;
use crate::db::recipients;
use crate::Result;

/// The delivered spelling of an address, ASCII-lowercased; `None` if it is not a plain
/// `local@domain` (such an address is never allowed).
fn delivered(addr: &str) -> Option<String> {
    let n = ascii_domain(addr.trim()).to_ascii_lowercase();
    let (local, _) = recipients::split_plain(&n)?;
    (!local.is_empty()).then_some(n)
}

/// An entry (`local@domain` or `@domain`) in the same spelling.
fn entry_spelling(entry: &str) -> String {
    ascii_domain(entry.trim()).to_ascii_lowercase()
}

fn allowed(entries: &[String], own: Option<&str>, addr: &str) -> bool {
    let Some(n) = delivered(addr) else {
        return false;
    };
    let Some((local, domain)) = n.rsplit_once('@') else {
        return false;
    };
    let domain = format!("@{domain}");
    if !local.is_ascii() {
        // Only a domain entry can cover a non-ASCII local part.
        return entries.contains(&domain);
    }
    own == Some(n.as_str()) || entries.iter().any(|e| *e == n || *e == domain)
}

/// The recipients of `envelope` that may not receive mail from the account (in input order).
/// The account's own address is always allowed.
pub(crate) fn blocked(
    c: &Connection,
    account_id: i64,
    own_address: &str,
    envelope: &[String],
) -> Result<Vec<String>> {
    let entries: Vec<String> = recipients::list(c, account_id)?
        .iter()
        .map(|e| entry_spelling(&e.entry))
        .collect();
    let own = delivered(own_address);
    Ok(envelope
        .iter()
        .filter(|r| !allowed(&entries, own.as_deref(), r))
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(list: &[&str]) -> Vec<String> {
        list.iter().map(|e| entry_spelling(e)).collect()
    }

    #[test]
    fn full_and_domain_entries_match_case_insensitively() {
        let e = entries(&["buchhaltung@firma.at", "@partner.de"]);
        assert!(allowed(&e, None, "Buchhaltung@FIRMA.at"));
        assert!(allowed(&e, None, "x@Partner.DE"));
        assert!(!allowed(&e, None, "chef@firma.at"));
        assert!(!allowed(&e, None, "x@sub.partner.de"));
        assert!(!allowed(&e, None, "x@partner.de.evil.com"));
    }

    #[test]
    fn unicode_and_punycode_spellings_match_each_other() {
        let e = entries(&["@bücher.de", "@xn--mller-kva.at", "eva@ÖBB.at"]);
        assert!(allowed(&e, None, "max@BÜCHER.de"));
        assert!(allowed(&e, None, "max@xn--bcher-kva.de"));
        assert!(allowed(&e, None, "x@müller.at"));
        assert!(allowed(&e, None, "Eva@öbb.at"));
    }

    #[test]
    fn lookalike_domains_do_not_match_ascii_entries() {
        let e = entries(&["@paypal.com", "boss@firma.at"]);
        // Cyrillic а (U+0430), Greek ο (U+03BF)
        assert!(!allowed(&e, None, "a@p\u{430}ypal.com"));
        assert!(!allowed(&e, None, "boss@firm\u{430}.at"));
        assert!(!allowed(&e, None, "boss@firma.\u{3bf}at"));
    }

    #[test]
    fn a_non_ascii_local_part_never_matches_a_full_address_entry() {
        let e = entries(&["kelvin@firma.at", "jürgen@firma.at", "@partner.de"]);
        // KELVIN SIGN lowercases to "k" under Unicode rules, but must not match
        assert!(!allowed(&e, None, "\u{212A}elvin@firma.at"));
        assert!(!allowed(&e, None, "jürgen@firma.at"));
        assert!(allowed(&e, None, "Kelvin@firma.at"));
        // a domain entry still covers any local part
        assert!(allowed(&e, None, "jürgen@partner.de"));
        let own = delivered("me@x.de");
        assert!(!allowed(&[], own.as_deref(), "m\u{212A}@x.de"));
    }

    #[test]
    fn malformed_addresses_are_never_allowed_and_own_address_always() {
        let e = entries(&["@partner.de"]);
        for bad in [
            "",
            "partner.de",
            "@partner.de",
            "a b@partner.de",
            "a,b@partner.de",
        ] {
            assert!(!allowed(&e, None, bad), "{bad:?}");
        }
        let own = delivered("Me@X.de");
        assert!(allowed(&[], own.as_deref(), "me@x.de"));
        assert!(!allowed(&[], own.as_deref(), "me@x.de.evil.com"));
    }
}
