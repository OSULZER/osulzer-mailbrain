//! Processed status of a mail: local bookkeeping for agents.

use rusqlite::{params, Connection, OptionalExtension};

use crate::{Error, Result};

/// Longest note, in characters.
pub const NOTE_MAX_CHARS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Processed {
    pub note: Option<String>,
    pub client_name: String,
    pub processed_at: i64,
}

/// Marks a message as processed; marking again updates note, client and time.
pub fn mark(
    c: &Connection,
    message_id: i64,
    note: Option<&str>,
    client_name: &str,
    now: i64,
) -> Result<()> {
    if note.is_some_and(|n| n.chars().count() > NOTE_MAX_CHARS) {
        return Err(Error::Invalid(format!(
            "note is longer than {NOTE_MAX_CHARS} characters"
        )));
    }
    let exists: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1)",
        [message_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(Error::NotFound);
    }
    c.execute(
        "INSERT INTO processed (message_id, note, client_name, processed_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (message_id) DO UPDATE SET
           note = excluded.note, client_name = excluded.client_name,
           processed_at = excluded.processed_at",
        params![message_id, note, client_name, now],
    )?;
    Ok(())
}

/// Removes the mark; `true` when there was one.
pub fn unmark(c: &Connection, message_id: i64) -> Result<bool> {
    Ok(c.execute("DELETE FROM processed WHERE message_id = ?1", [message_id])? > 0)
}

/// Marks every mail with a location in the account that has no mark yet (no note); existing
/// marks stay as they are. Local only. Returns how many mails were marked.
pub fn mark_all_in_account(
    c: &Connection,
    account_id: i64,
    client_name: &str,
    now: i64,
) -> Result<u32> {
    let n = c.execute(
        "INSERT INTO processed (message_id, note, client_name, processed_at)
         SELECT DISTINCT l.message_id, NULL, ?2, ?3
         FROM message_locations l JOIN folders f ON f.id = l.folder_id
         WHERE f.account_id = ?1
           AND NOT EXISTS (SELECT 1 FROM processed p WHERE p.message_id = l.message_id)",
        params![account_id, client_name, now],
    )?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

pub fn get(c: &Connection, message_id: i64) -> Result<Option<Processed>> {
    Ok(c.query_row(
        "SELECT note, client_name, processed_at FROM processed WHERE message_id = ?1",
        [message_id],
        |r| {
            Ok(Processed {
                note: r.get(0)?,
                client_name: r.get(1)?,
                processed_at: r.get(2)?,
            })
        },
    )
    .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, folders, Db};
    use crate::Error;

    fn setup(c: &rusqlite::Connection) -> i64 {
        let a = accounts::insert(c, &new_account("a@x.de"), 1).unwrap();
        let f = folders::upsert(c, a, "INBOX", None).unwrap();
        add_msg(c, "k", 1, f, 1)
    }

    #[test]
    fn mark_upserts_and_unmark_reports_existence() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let m = setup(c);
            assert!(get(c, m)?.is_none());
            mark(c, m, Some("erledigt"), "agent-a", 100)?;
            let p = get(c, m)?.unwrap();
            assert_eq!(
                (p.note.as_deref(), p.client_name.as_str(), p.processed_at),
                (Some("erledigt"), "agent-a", 100)
            );
            mark(c, m, None, "agent-b", 200)?;
            let p = get(c, m)?.unwrap();
            assert_eq!(
                (p.note, p.client_name.as_str(), p.processed_at),
                (None, "agent-b", 200)
            );
            assert!(unmark(c, m)?);
            assert!(!unmark(c, m)?);
            assert!(get(c, m)?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn missing_message_is_not_found() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            assert!(matches!(mark(c, 99, None, "a", 1), Err(Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn message_delete_cascades() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let m = setup(c);
            mark(c, m, None, "a", 1)?;
            c.execute("DELETE FROM messages WHERE id = ?1", [m])?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM processed", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn mark_all_in_account_marks_only_unmarked_mails_of_that_account() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let inbox = folders::upsert(c, a, "INBOX", None)?;
            let archive = folders::upsert(c, a, "Archiv", None)?;
            let b = accounts::insert(c, &new_account("b@x.de"), 1)?;
            let other = folders::upsert(c, b, "INBOX", None)?;
            let m1 = add_msg(c, "m1", 1, inbox, 1);
            let m2 = add_msg(c, "m2", 2, archive, 1);
            let marked = add_msg(c, "m3", 3, inbox, 2);
            let foreign = add_msg(c, "m4", 4, other, 1);
            // the same mail in two folders of the account counts once
            crate::db::messages::upsert_location(c, m1, archive, 2, &[], &[])?;
            mark(c, marked, Some("vom Agent"), "agent", 50)?;

            assert_eq!(mark_all_in_account(c, a, "Benutzer", 100)?, 2);
            for m in [m1, m2] {
                let p = get(c, m)?.unwrap();
                assert_eq!(
                    (p.note, p.client_name.as_str(), p.processed_at),
                    (None, "Benutzer", 100)
                );
            }
            // an existing mark is kept as it was
            let p = get(c, marked)?.unwrap();
            assert_eq!(
                (p.note.as_deref(), p.client_name.as_str(), p.processed_at),
                (Some("vom Agent"), "agent", 50)
            );
            assert!(get(c, foreign)?.is_none());
            assert_eq!(mark_all_in_account(c, a, "Benutzer", 200)?, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn note_limit_is_2000_chars() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let m = setup(c);
            let ok = "ä".repeat(NOTE_MAX_CHARS);
            mark(c, m, Some(&ok), "a", 1)?;
            assert_eq!(get(c, m)?.unwrap().note.unwrap().chars().count(), 2000);
            let long = "ä".repeat(NOTE_MAX_CHARS + 1);
            assert!(matches!(
                mark(c, m, Some(&long), "a", 2),
                Err(Error::Invalid(_))
            ));
            assert_eq!(get(c, m)?.unwrap().processed_at, 1);
            Ok(())
        })
        .unwrap();
    }
}
