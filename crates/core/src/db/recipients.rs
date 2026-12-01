//! Allowed recipients per account: full addresses (`name@domain`) or domain entries
//! (`@domain`), always stored lowercase.

use rusqlite::{params, Connection};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AllowedRecipient {
    pub id: i64,
    pub account_id: i64,
    pub entry: String,
    pub created_at: i64,
}

fn normalize(s: &str) -> String {
    s.trim().to_lowercase()
}

fn is_plain_char(c: char) -> bool {
    !(c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '<' | '>' | '"' | ',' | ';' | '(' | ')' | '[' | ']' | '\\'
        ))
}

/// Exactly one `@`, only plain characters, non-empty domain; the local part may be empty
/// (domain entry).
pub(crate) fn split_plain(s: &str) -> Option<(&str, &str)> {
    let (local, domain) = s.split_once('@')?;
    (s.chars().all(is_plain_char) && !domain.is_empty() && !domain.contains('@'))
        .then_some((local, domain))
}

fn is_valid_entry(e: &str) -> bool {
    split_plain(e).is_some()
}

pub fn list(c: &Connection, account_id: i64) -> Result<Vec<AllowedRecipient>> {
    let mut stmt = c.prepare(
        "SELECT id, account_id, entry, created_at FROM allowed_recipients
         WHERE account_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([account_id], |r| {
        Ok(AllowedRecipient {
            id: r.get(0)?,
            account_id: r.get(1)?,
            entry: r.get(2)?,
            created_at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Adds an entry (trimmed, lowercased); adding an existing one returns its id.
pub fn add(c: &Connection, account_id: i64, entry: &str, now: i64) -> Result<i64> {
    let entry = normalize(entry);
    if !is_valid_entry(&entry) {
        return Err(Error::Invalid(
            "recipient entry must be name@domain or @domain".into(),
        ));
    }
    c.execute(
        "INSERT OR IGNORE INTO allowed_recipients (account_id, entry, created_at)
         VALUES (?1, ?2, ?3)",
        params![account_id, entry, now],
    )?;
    Ok(c.query_row(
        "SELECT id FROM allowed_recipients WHERE account_id = ?1 AND entry = ?2",
        params![account_id, entry],
        |r| r.get(0),
    )?)
}

pub fn remove(c: &Connection, id: i64) -> Result<()> {
    let n = c.execute("DELETE FROM allowed_recipients WHERE id = ?1", [id])?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// True when the real address (not a display name) or its domain is on the account's list.
pub fn is_allowed(c: &Connection, account_id: i64, address: &str) -> Result<bool> {
    let address = normalize(address);
    let Some((local, domain)) = split_plain(&address) else {
        return Ok(false);
    };
    if local.is_empty() {
        return Ok(false);
    }
    let domain_entry = format!("@{domain}");
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM allowed_recipients
                        WHERE account_id = ?1 AND entry IN (?2, ?3))",
        params![account_id, address, domain_entry],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, Db};

    fn setup() -> (Db, i64, i64) {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write(|c| {
                Ok((
                    accounts::insert(c, &new_account("a@x.de"), 1)?,
                    accounts::insert(c, &new_account("b@x.de"), 1)?,
                ))
            })
            .unwrap();
        (db, a, b)
    }

    #[test]
    fn add_normalizes_and_lists() {
        let (db, a, b) = setup();
        db.write(|c| {
            let id = add(c, a, "  Buchhaltung@Firma.AT ", 5)?;
            add(c, a, "@Partner.de", 6)?;
            add(c, b, "other@x.at", 7)?;
            let l = list(c, a)?;
            assert_eq!(l.len(), 2);
            assert_eq!(
                (l[0].id, l[0].entry.as_str(), l[0].created_at),
                (id, "buchhaltung@firma.at", 5)
            );
            assert_eq!(l[1].entry, "@partner.de");
            // adding the same entry again (any case) does not duplicate it
            assert_eq!(add(c, a, "BUCHHALTUNG@firma.at", 9)?, id);
            assert_eq!(list(c, a)?.len(), 2);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn add_rejects_malformed_entries() {
        let (db, a, _) = setup();
        for bad in [
            "x",
            "a@",
            "@",
            "a b@c.d",
            "",
            "  ",
            "a@b@c.d",
            "@a@b.de",
            "a@b c.de",
            "a@b.de\nc@d.de",
        ] {
            let r = db.write(|c| add(c, a, bad, 1));
            assert!(matches!(r, Err(crate::Error::Invalid(_))), "{bad:?}: {r:?}");
        }
        assert!(db.read(|c| list(c, a)).unwrap().is_empty());
    }

    #[test]
    fn is_allowed_matches_address_and_domain_case_insensitively() {
        let (db, a, b) = setup();
        db.write(|c| {
            add(c, a, "buchhaltung@firma.at", 1)?;
            add(c, a, "@partner.de", 1)?;
            assert!(is_allowed(c, a, "buchhaltung@firma.at")?);
            assert!(is_allowed(c, a, " Buchhaltung@FIRMA.at ")?);
            assert!(!is_allowed(c, a, "chef@firma.at")?);
            assert!(is_allowed(c, a, "irgendwer@partner.de")?);
            assert!(is_allowed(c, a, "X@PARTNER.DE")?);
            assert!(!is_allowed(c, a, "x@sub.partner.de")?);
            assert!(!is_allowed(c, a, "x@partner.de.evil.com")?);
            assert!(!is_allowed(c, a, "partner.de")?);
            assert!(!is_allowed(c, a, "")?);
            // lists are per account
            assert!(!is_allowed(c, b, "buchhaltung@firma.at")?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn strict_checks_reject_injection_and_malformed_addresses() {
        let (db, a, _) = setup();
        let bad = [
            "x\r\nBcc: e@evil.com\r\n@partner.de",
            "a b@partner.de",
            "<a@partner.de>",
            "a@partner.de>",
            "a@b@partner.de",
            "\"a\"@partner.de",
            "a,b@partner.de",
            "a;b@partner.de",
            "(a)@partner.de",
            "[a]@partner.de",
            "a\\b@partner.de",
            "a@partner.de,e@evil.com",
        ];
        db.write(|c| {
            add(c, a, "@partner.de", 1)?;
            add(c, a, "ok@firma.at", 1)?;
            for addr in bad {
                assert!(!is_allowed(c, a, addr)?, "{addr:?}");
            }
            assert!(is_allowed(c, a, "anna.m+x@partner.de")?);
            assert!(is_allowed(c, a, "ok@firma.at")?);
            for entry in [
                "<a@b.de>",
                "a,b@c.de",
                "\"a\"@b.de",
                "a@b.de;c@d.de",
                "(a)@b.de",
            ] {
                assert!(
                    matches!(add(c, a, entry, 1), Err(crate::Error::Invalid(_))),
                    "{entry:?}"
                );
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn remove_and_cascade() {
        let (db, a, _) = setup();
        db.write(|c| {
            let id = add(c, a, "x@y.de", 1)?;
            remove(c, id)?;
            assert!(!is_allowed(c, a, "x@y.de")?);
            assert!(matches!(remove(c, id), Err(crate::Error::NotFound)));
            add(c, a, "x@y.de", 1)?;
            accounts::delete(c, a)?;
            let n: i64 =
                c.query_row("SELECT COUNT(*) FROM allowed_recipients", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }
}
