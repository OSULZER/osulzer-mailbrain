//! Thread assignment: same normalized subject and at least one shared address. The
//! mailbox owners' own addresses (account addresses and the senders of their sent mail) are
//! in almost every mail, so they count only when a mail has no other address.

use std::collections::BTreeSet;

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

use crate::index::chunk::normalize_subject;
use crate::mail::model::Address;
use crate::Result;

fn lower_addresses(from: Option<String>, to_json: &str, cc_json: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |a: &str| {
        let a = a.trim().to_lowercase();
        if !a.is_empty() {
            out.insert(a);
        }
    };
    if let Some(f) = from {
        add(&f);
    }
    for json in [to_json, cc_json] {
        for a in serde_json::from_str::<Vec<Address>>(json).unwrap_or_default() {
            add(&a.addr);
        }
    }
    out
}

/// The folders the accounts' sent mail lies in: the server's sent folder, or the folder the
/// user picked instead (`folder_role_overrides`).
const SENT_FOLDERS: &str = "SELECT f.id FROM folders f
     LEFT JOIN folder_role_overrides o ON o.account_id = f.account_id AND o.role = 'sent'
     WHERE CASE WHEN o.folder_path IS NULL THEN f.role = 'sent' ELSE f.path = o.folder_path END";

/// The accounts' own addresses: each account's address and every sender of a mail in a sent
/// folder. An account can send under other addresses (aliases, or an old mailbox it holds),
/// and those are in almost every mail of the account just like its own address.
fn own_addresses(c: &Connection) -> Result<BTreeSet<String>> {
    let sql = format!(
        "SELECT lower(trim(address)) FROM accounts
         UNION SELECT lower(trim(m.from_addr)) FROM messages m
           JOIN message_locations l ON l.message_id = m.id
          WHERE l.folder_id IN ({SENT_FOLDERS}) AND m.from_addr IS NOT NULL"
    );
    let own = c
        .prepare(&sql)?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(own)
}

/// Whether `addr` (trimmed, lower case) is one of [`own_addresses`], checked for this one
/// address: the `messages_from_lower` index makes this a lookup instead of a scan of every
/// sent mail.
fn is_own(c: &Connection, addr: &str) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE lower(trim(address)) = ?1)
             OR EXISTS (SELECT 1 FROM messages m
                          JOIN message_locations l ON l.message_id = m.id
                         WHERE lower(trim(m.from_addr)) = ?1
                           AND l.folder_id IN ({SENT_FOLDERS}))"
    );
    Ok(c.prepare_cached(&sql)?.query_row([addr], |r| r.get(0))?)
}

/// The addresses that link a mail to a thread: `addrs` without the accounts' own
/// addresses, or all of `addrs` when nothing else remains.
fn overlap_addresses(
    addrs: &BTreeSet<String>,
    mut is_own: impl FnMut(&str) -> Result<bool>,
) -> Result<BTreeSet<String>> {
    let mut others = BTreeSet::new();
    for a in addrs {
        if !is_own(a)? {
            others.insert(a.clone());
        }
    }
    Ok(if others.is_empty() {
        addrs.clone()
    } else {
        others
    })
}

type Header = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

/// Assigns the message to a thread (creating one if needed), records its addresses as
/// participants, advances `last_date` and sets `messages.thread_id`. A message that already
/// has a thread keeps it. Returns the thread id.
pub fn assign(c: &Connection, message_id: i64) -> Result<i64> {
    assign_with(c, message_id, |a| is_own(c, a))
}

fn assign_with(
    c: &Connection,
    message_id: i64,
    is_own: impl FnMut(&str) -> Result<bool>,
) -> Result<i64> {
    let (subject, from, to_json, cc_json, date, current): Header = c.query_row(
        "SELECT subject, from_addr, to_json, cc_json, date, thread_id FROM messages WHERE id = ?1",
        [message_id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?;
    let addrs = lower_addresses(
        from,
        to_json.as_deref().unwrap_or("[]"),
        cc_json.as_deref().unwrap_or("[]"),
    );
    let subject_norm = normalize_subject(subject.as_deref().unwrap_or(""));
    let overlap = overlap_addresses(&addrs, is_own)?;

    let kept: Option<i64> = match current {
        Some(t) => c
            .query_row("SELECT id FROM threads WHERE id = ?1", [t], |r| r.get(0))
            .optional()?,
        None => None,
    };
    let found = match kept {
        Some(t) => Some(t),
        None if subject_norm.is_empty() || overlap.is_empty() => None,
        None => {
            let marks = vec!["?"; overlap.len()].join(",");
            let sql = format!(
                "SELECT t.id FROM threads t
                 WHERE t.subject_norm = ?1 AND EXISTS
                   (SELECT 1 FROM thread_participants p
                    WHERE p.thread_id = t.id AND p.addr IN ({marks}))
                 ORDER BY t.last_date DESC, t.id DESC LIMIT 1"
            );
            let args = std::iter::once(&subject_norm).chain(overlap.iter());
            c.query_row(&sql, params_from_iter(args), |r| r.get(0))
                .optional()?
        }
    };
    let thread_id = match found {
        Some(t) => t,
        None => {
            let id = crate::db::next_id(c, "threads")?;
            c.execute(
                "INSERT INTO threads (id, subject_norm, last_date) VALUES (?1, ?2, ?3)",
                params![id, subject_norm, date],
            )?;
            id
        }
    };
    if let Some(d) = date {
        c.execute(
            "UPDATE threads SET last_date = MAX(COALESCE(last_date, ?1), ?1) WHERE id = ?2",
            params![d, thread_id],
        )?;
    }
    let mut stmt =
        c.prepare("INSERT OR IGNORE INTO thread_participants (thread_id, addr) VALUES (?1, ?2)")?;
    for a in &addrs {
        stmt.execute(params![thread_id, a])?;
    }
    c.execute(
        "UPDATE messages SET thread_id = ?1 WHERE id = ?2",
        params![thread_id, message_id],
    )?;
    Ok(thread_id)
}

/// Assigns every mail that has a thread anew, oldest first, under the current rules and own
/// addresses. Mails without a thread are not indexed yet and get theirs when they are. The
/// new threads get new ids (ids are never reused).
pub fn rebuild(c: &Connection) -> Result<()> {
    let ids: Vec<i64> = c
        .prepare(
            "SELECT id FROM messages WHERE thread_id IS NOT NULL
             ORDER BY COALESCE(date, -9223372036854775808), id",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    c.execute_batch(
        "UPDATE messages SET thread_id = NULL WHERE thread_id IS NOT NULL;
         DELETE FROM thread_participants;
         DELETE FROM threads;",
    )?;
    // one look at the sent folders for all mails instead of one per address
    let own = own_addresses(c)?;
    for id in ids {
        assign_with(c, id, |a| Ok(own.contains(a)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::messages::{self, NewMessage};
    use crate::mail::model::Address;
    use crate::Db;
    use rusqlite::Connection;

    fn addr(a: &str) -> Address {
        Address {
            name: None,
            addr: a.into(),
        }
    }

    fn add(
        c: &Connection,
        key: &str,
        subject: &str,
        from: &str,
        to: &[&str],
        cc: &[&str],
        date: i64,
    ) -> i64 {
        let m = NewMessage {
            message_key: key.into(),
            message_id_header: None,
            from: Some(addr(from)),
            to: to.iter().map(|a| addr(a)).collect(),
            cc: cc.iter().map(|a| addr(a)).collect(),
            subject: Some(subject.into()),
            date: Some(date),
            in_reply_to: None,
            references: None,
        };
        messages::upsert_message(c, &m, 1).unwrap().0
    }

    fn last_date(c: &Connection, t: i64) -> Option<i64> {
        c.query_row("SELECT last_date FROM threads WHERE id = ?1", [t], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn thread_of(c: &Connection, m: i64) -> Option<i64> {
        c.query_row("SELECT thread_id FROM messages WHERE id = ?1", [m], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn reply_with_shared_participant_joins_the_thread() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "Termin", "eva@x.de", &["tom@x.de"], &[], 100);
            let ta = assign(c, a)?;
            let b = add(c, "b", "AW: Termin", "Tom@X.de", &["eva@x.de"], &[], 200);
            let tb = assign(c, b)?;
            assert_eq!(ta, tb);
            assert_eq!(last_date(c, ta), Some(200));
            assert_eq!(thread_of(c, a), Some(ta));
            assert_eq!(thread_of(c, b), Some(ta));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn same_subject_without_shared_participant_is_a_new_thread() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "Termin", "eva@x.de", &["tom@x.de"], &[], 100);
            let b = add(c, "b", "Termin", "ann@y.de", &["bob@y.de"], &[], 200);
            assert_ne!(assign(c, a)?, assign(c, b)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn empty_subject_never_joins() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "", "eva@x.de", &["tom@x.de"], &[], 100);
            let b = add(c, "b", "Re:", "eva@x.de", &["tom@x.de"], &[], 200);
            assert_ne!(assign(c, a)?, assign(c, b)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn reindexing_keeps_the_thread() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "Termin", "eva@x.de", &["tom@x.de"], &[], 100);
            let ta = assign(c, a)?;
            // An empty-subject mail never finds a thread by lookup, so only the
            // stored thread id can make a second assignment return the same thread.
            let e = add(c, "e", "", "eva@x.de", &["tom@x.de"], &[], 50);
            let te = assign(c, e)?;
            assert_eq!(assign(c, a)?, ta);
            assert_eq!(assign(c, e)?, te);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
            assert_eq!(n, 2);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn participants_accumulate() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "Termin", "eva@x.de", &["tom@x.de"], &[], 100);
            let t = assign(c, a)?;
            let b = add(
                c,
                "b",
                "Re: Termin",
                "tom@x.de",
                &["eva@x.de"],
                &["Ann@Z.de"],
                200,
            );
            assert_eq!(assign(c, b)?, t);
            let d = add(c, "d", "Termin", "ann@z.de", &["new@z.de"], &[], 300);
            assert_eq!(assign(c, d)?, t);
            let mut addrs: Vec<String> = c
                .prepare("SELECT addr FROM thread_participants WHERE thread_id = ?1")?
                .query_map([t], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            addrs.sort();
            assert_eq!(addrs, vec!["ann@z.de", "eva@x.de", "new@z.de", "tom@x.de"]);
            assert_eq!(last_date(c, t), Some(300));
            Ok(())
        })
        .unwrap();
    }

    fn with_account(c: &Connection, addr: &str) {
        crate::db::accounts::insert(c, &crate::db::testutil::new_account(addr), 1).unwrap();
    }

    fn participants(c: &Connection, t: i64) -> Vec<String> {
        let mut v: Vec<String> = c
            .prepare("SELECT addr FROM thread_participants WHERE thread_id = ?1")
            .unwrap()
            .query_map([t], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        v.sort();
        v
    }

    #[test]
    fn the_mailbox_owner_alone_does_not_join_unrelated_conversations() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            with_account(c, "Me@X.de");
            let a = add(
                c,
                "a",
                "Rechnung",
                "anna@kunde-a.example",
                &["me@x.de"],
                &[],
                1,
            );
            let b = add(
                c,
                "b",
                "Rechnung",
                "bernd@lieferant-b.example",
                &["me@x.de"],
                &[],
                2,
            );
            let ta = assign(c, a)?;
            assert_ne!(ta, assign(c, b)?);
            // the owner is still stored as a participant
            assert_eq!(participants(c, ta), vec!["anna@kunde-a.example", "me@x.de"]);
            // the owner's reply to Anna joins Anna's thread
            let r = add(
                c,
                "r",
                "AW: Rechnung",
                "me@x.de",
                &["anna@kunde-a.example"],
                &[],
                3,
            );
            assert_eq!(assign(c, r)?, ta);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn mails_only_between_own_addresses_still_join_by_them() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            with_account(c, "me@x.de");
            let a = add(c, "a", "Notiz", "me@x.de", &["me@x.de"], &[], 1);
            let b = add(c, "b", "Re: Notiz", "me@x.de", &[], &[], 2);
            assert_eq!(assign(c, a)?, assign(c, b)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn thread_ids_are_never_reused() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc =
                crate::db::accounts::insert(c, &crate::db::testutil::new_account("me@x.de"), 1)?;
            let f = crate::db::folders::upsert(c, acc, "INBOX", None)?;
            let a = add(c, "a", "Termin", "eva@x.de", &["tom@x.de"], &[], 100);
            messages::upsert_location(c, a, f, 1, &[], &[])?;
            let old = assign(c, a)?;
            // the mail goes away, and with it its thread
            c.execute("DELETE FROM message_locations WHERE message_id = ?1", [a])?;
            messages::delete_orphans(c)?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            let b = add(c, "b", "Urlaub", "ann@y.de", &["bob@y.de"], &[], 200);
            let new = assign(c, b)?;
            assert!(new > old, "new {new}, old {old}");
            let mark: String = c.query_row(
                "SELECT value FROM meta WHERE key = 'threads_last_id'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(mark, new.to_string());
            Ok(())
        })
        .unwrap();
    }

    /// Account `me@x.de` whose sent folder holds one mail from the alias `alias@x.de`
    /// (an account linked to an old mailbox sends under that mailbox's address).
    fn account_with_alias(c: &Connection) -> i64 {
        let acc = crate::db::accounts::insert(c, &crate::db::testutil::new_account("me@x.de"), 1)
            .unwrap();
        let sent = crate::db::folders::upsert(
            c,
            acc,
            "INBOX.Sent",
            Some(crate::db::folders::FolderRole::Sent),
        )
        .unwrap();
        let s = add(c, "sent", "Hallo", "Alias@X.de", &["x@y.de"], &[], 1);
        messages::upsert_location(c, s, sent, 1, &[], &[]).unwrap();
        acc
    }

    #[test]
    fn an_address_the_account_sends_from_counts_as_own() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            account_with_alias(c);
            let a = add(
                c,
                "a",
                "Abrechnung",
                "alias@x.de",
                &["kathi@fh.example"],
                &[],
                10,
            );
            let ta = assign(c, a)?;
            let b = add(
                c,
                "b",
                "Abrechnung",
                "brigitte@full.example",
                &["buchhaltung@kunde.example"],
                &["alias@x.de"],
                20,
            );
            assert_ne!(assign(c, b)?, ta);
            // Kathi's answer still joins the alias's thread
            let r = add(
                c,
                "r",
                "AW: Abrechnung",
                "kathi@fh.example",
                &["alias@x.de"],
                &[],
                30,
            );
            assert_eq!(assign(c, r)?, ta);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_sent_folder_set_by_override_counts() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc =
                crate::db::accounts::insert(c, &crate::db::testutil::new_account("me@x.de"), 1)?;
            // the server marks another folder as sent; the user picked "Gesendet-alt"
            crate::db::folders::upsert(
                c,
                acc,
                "INBOX.Sent",
                Some(crate::db::folders::FolderRole::Sent),
            )?;
            let old = crate::db::folders::upsert(c, acc, "INBOX.Gesendet-alt", None)?;
            crate::db::folders::set_role_override(
                c,
                acc,
                crate::db::folders::FolderRole::Sent,
                Some("INBOX.Gesendet-alt"),
            )?;
            let s = add(c, "sent", "Hallo", "alias@x.de", &["x@y.de"], &[], 1);
            messages::upsert_location(c, s, old, 1, &[], &[])?;
            let a = add(
                c,
                "a",
                "Rechnung",
                "anna@a.example",
                &["alias@x.de"],
                &[],
                10,
            );
            let b = add(
                c,
                "b",
                "Rechnung",
                "bernd@b.example",
                &["alias@x.de"],
                &[],
                20,
            );
            assert_ne!(assign(c, a)?, assign(c, b)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn rebuild_splits_threads_joined_only_by_an_alias() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            // assigned before the alias was known as own: one thread
            let a = add(
                c,
                "a",
                "Rechnung",
                "anna@a.example",
                &["alias@x.de"],
                &[],
                10,
            );
            let b = add(
                c,
                "b",
                "Rechnung",
                "bernd@b.example",
                &["alias@x.de"],
                &[],
                20,
            );
            let old = assign(c, a)?;
            assert_eq!(assign(c, b)?, old);
            // an unindexed mail has no thread and gets none from the rebuild
            let u = add(
                c,
                "u",
                "Rechnung",
                "anna@a.example",
                &["alias@x.de"],
                &[],
                30,
            );
            account_with_alias(c);
            rebuild(c)?;
            let (ta, tb) = (thread_of(c, a).unwrap(), thread_of(c, b).unwrap());
            assert_ne!(ta, tb);
            assert!(ta > old && tb > old, "ids are never reused");
            assert_eq!(thread_of(c, u), None);
            assert_eq!(participants(c, ta), vec!["alias@x.de", "anna@a.example"]);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
            assert_eq!(n, 2);
            Ok(())
        })
        .unwrap();
    }

    /// Opens a copy of a real database (`MAILBRAIN_DB_COPY`, migrated in place) and prints how
    /// long the migration took and how many threads exist before and after.
    #[test]
    #[ignore]
    fn migration_timing_on_a_copy() {
        let path = std::path::PathBuf::from(std::env::var("MAILBRAIN_DB_COPY").unwrap());
        let count = |p: &std::path::Path| -> i64 {
            Connection::open(p)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
                .unwrap()
        };
        let before = count(&path);
        let t = std::time::Instant::now();
        drop(Db::open(&path).unwrap());
        eprintln!(
            "[threads] before {before}, after {}, open took {:.1} s",
            count(&path),
            t.elapsed().as_secs_f64()
        );
    }

    #[test]
    fn the_thread_with_the_latest_date_wins() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "a", "Termin", "eva@x.de", &["x@x.de"], &[], 100);
            let ta = assign(c, a)?;
            let b = add(c, "b", "Termin", "tom@x.de", &["y@x.de"], &[], 500);
            let tb = assign(c, b)?;
            assert_ne!(ta, tb);
            let d = add(c, "d", "Termin", "eva@x.de", &["tom@x.de"], &[], 300);
            assert_eq!(assign(c, d)?, tb);
            Ok(())
        })
        .unwrap();
    }
}
