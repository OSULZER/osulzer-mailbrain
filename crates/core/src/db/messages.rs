//! Messages (deduplicated by `message_key`) and their per-folder locations.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};

use crate::mail::model::{Address, PartInfo};
use crate::Result;

#[derive(Debug, Clone)]
pub struct NewMessage {
    pub message_key: String,
    pub message_id_header: Option<String>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: Option<String>,
    pub date: Option<i64>,
    /// The mail's `In-Reply-To` in the stored form of `mail::refs::stored_ids`.
    pub in_reply_to: Option<String>,
    /// The mail's `References` in the stored form of `mail::refs::stored_ids`.
    pub references: Option<String>,
}

fn to_json<T: serde::Serialize + ?Sized>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| crate::Error::Invalid(format!("json: {e}")))
}

/// Returns `(id, newly_created)`. An existing row (same `message_key`) keeps its values; only
/// missing reply headers are filled in. A new row gets an id never used before (`db::next_id`).
pub fn upsert_message(c: &Connection, m: &NewMessage, now: i64) -> Result<(i64, bool)> {
    let existing: Option<i64> = c
        .prepare_cached("SELECT id FROM messages WHERE message_key = ?1")?
        .query_row([&m.message_key], |r| r.get(0))
        .optional()?;
    if let Some(id) = existing {
        if m.in_reply_to.is_some() || m.references.is_some() {
            c.prepare_cached(
                "UPDATE messages SET in_reply_to_header = COALESCE(in_reply_to_header, ?2),
                                     references_header = COALESCE(references_header, ?3)
                 WHERE id = ?1",
            )?
            .execute(params![id, m.in_reply_to, m.references])?;
        }
        return Ok((id, false));
    }
    let id = crate::db::next_id(c, "messages")?;
    c.prepare_cached(
        "INSERT INTO messages (id, message_key, message_id_header, from_addr, from_name,
                               to_json, cc_json, subject, date, created_at,
                               in_reply_to_header, references_header)
         VALUES (?10, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?11, ?12)",
    )?
    .execute(params![
        m.message_key,
        m.message_id_header,
        m.from.as_ref().map(|a| a.addr.as_str()),
        m.from.as_ref().and_then(|a| a.name.as_deref()),
        to_json(&m.to)?,
        to_json(&m.cc)?,
        m.subject,
        m.date,
        now,
        id,
        m.in_reply_to,
        m.references
    ])?;
    Ok((id, true))
}

pub fn upsert_location(
    c: &Connection,
    message_id: i64,
    folder_id: i64,
    uid: u32,
    flags: &[String],
    text_parts: &[PartInfo],
) -> Result<()> {
    c.prepare_cached(
        "INSERT INTO message_locations (message_id, folder_id, uid, flags, text_parts)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (folder_id, uid) DO UPDATE SET
           message_id = excluded.message_id, flags = excluded.flags,
           text_parts = excluded.text_parts",
    )?
    .execute(params![
        message_id,
        folder_id,
        uid,
        to_json(flags)?,
        to_json(text_parts)?
    ])?;
    Ok(())
}

/// Message id stored at the folder's UID, if any.
pub fn message_at(c: &Connection, folder_id: i64, uid: u32) -> Result<Option<i64>> {
    Ok(c.prepare_cached(
        "SELECT message_id FROM message_locations WHERE folder_id = ?1 AND uid = ?2",
    )?
    .query_row(params![folder_id, uid], |r| r.get(0))
    .optional()?)
}

/// Updates the flags of one location where they differ; returns the number of changed rows.
pub fn set_flags(c: &Connection, folder_id: i64, uid: u32, flags: &[String]) -> Result<usize> {
    Ok(c.prepare_cached(
        "UPDATE message_locations SET flags = ?1
         WHERE folder_id = ?2 AND uid = ?3 AND flags <> ?1",
    )?
    .execute(params![to_json(flags)?, folder_id, uid])?)
}

/// Deletes the folder's locations with a uid in `lo..=hi` that is not in `keep_uids`.
pub fn delete_locations_except(
    c: &Connection,
    folder_id: i64,
    lo: u32,
    hi: u32,
    keep_uids: &[u32],
) -> Result<usize> {
    let keep: HashSet<u32> = keep_uids.iter().copied().collect();
    let uids: Vec<u32> = c
        .prepare_cached(
            "SELECT uid FROM message_locations WHERE folder_id = ?1 AND uid BETWEEN ?2 AND ?3",
        )?
        .query_map(params![folder_id, lo, hi], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut stmt =
        c.prepare_cached("DELETE FROM message_locations WHERE folder_id = ?1 AND uid = ?2")?;
    let mut deleted = 0;
    for uid in uids.into_iter().filter(|u| !keep.contains(u)) {
        deleted += stmt.execute(params![folder_id, uid])?;
    }
    Ok(deleted)
}

/// Deletes messages without any location, together with their queue entries (all stages)
/// and the threads left without messages.
pub fn delete_orphans(c: &Connection) -> Result<usize> {
    c.execute(
        "DELETE FROM index_queue WHERE object_type = 'message' AND object_id IN
           (SELECT id FROM messages WHERE id NOT IN (SELECT message_id FROM message_locations))",
        [],
    )?;
    let n = c.execute(
        "DELETE FROM messages WHERE id NOT IN (SELECT message_id FROM message_locations)",
        [],
    )?;
    c.execute(
        "DELETE FROM threads WHERE id NOT IN
           (SELECT thread_id FROM messages WHERE thread_id IS NOT NULL)",
        [],
    )?;
    Ok(n)
}

pub fn set_body_text(c: &Connection, message_id: i64, text: &str) -> Result<()> {
    c.execute(
        "UPDATE messages SET body_text = ?1 WHERE id = ?2",
        params![text, message_id],
    )?;
    Ok(())
}

/// True if the message's text is stored (possibly empty).
pub fn has_body(c: &Connection, message_id: i64) -> Result<bool> {
    Ok(
        c.prepare_cached("SELECT body_text IS NOT NULL FROM messages WHERE id = ?1")?
            .query_row([message_id], |r| r.get(0))
            .optional()?
            .unwrap_or(false),
    )
}

#[derive(Debug, Clone)]
pub struct FetchTarget {
    pub message_id: i64,
    pub folder_id: i64,
    pub folder_path: String,
    pub uid: u32,
    pub text_parts: Vec<PartInfo>,
}

/// One location of the message within the account (lowest location id), if any.
pub fn fetch_target(
    c: &Connection,
    message_id: i64,
    account_id: i64,
) -> Result<Option<FetchTarget>> {
    let row: Option<(i64, String, u32, String)> = c
        .query_row(
            "SELECT l.folder_id, f.path, l.uid, l.text_parts
             FROM message_locations l JOIN folders f ON f.id = l.folder_id
             WHERE l.message_id = ?1 AND f.account_id = ?2
             ORDER BY l.id LIMIT 1",
            params![message_id, account_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    row.map(|(folder_id, folder_path, uid, parts)| {
        Ok(FetchTarget {
            message_id,
            folder_id,
            folder_path,
            uid,
            text_parts: serde_json::from_str(&parts)
                .map_err(|e| crate::Error::Invalid(format!("text_parts: {e}")))?,
        })
    })
    .transpose()
}

#[derive(Debug, Clone)]
pub struct IndexSource {
    pub id: i64,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_addr: Option<String>,
    pub date: Option<i64>,
    pub body_text: Option<String>,
}

pub fn index_source(c: &Connection, id: i64) -> Result<Option<IndexSource>> {
    Ok(c.query_row(
        "SELECT id, subject, from_name, from_addr, date, body_text FROM messages WHERE id = ?1",
        [id],
        |r| {
            Ok(IndexSource {
                id: r.get(0)?,
                subject: r.get(1)?,
                from_name: r.get(2)?,
                from_addr: r.get(3)?,
                date: r.get(4)?,
                body_text: r.get(5)?,
            })
        },
    )
    .optional()?)
}

/// Stores the cleaned text and its content hash (`None` for text without content).
pub fn set_clean(c: &Connection, id: i64, clean: &str, hash: Option<&str>) -> Result<()> {
    c.execute(
        "UPDATE messages SET clean_text = ?1, content_hash = ?2 WHERE id = ?3",
        params![clean, hash, id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{new_account, new_message};
    use crate::db::{accounts, folders};
    use crate::mail::model::{Address, PartInfo};
    use crate::Db;

    fn msg(key: &str) -> NewMessage {
        NewMessage {
            message_id_header: Some("<1@x>".into()),
            from: Some(Address {
                name: Some("Ann".into()),
                addr: "ann@x.de".into(),
            }),
            to: vec![Address {
                name: None,
                addr: "b@x.de".into(),
            }],
            subject: Some("Hi".into()),
            ..new_message(key, 100)
        }
    }

    fn part(p: &str) -> PartInfo {
        PartInfo {
            part: p.into(),
            mime_type: "text/plain".into(),
            charset: Some("utf-8".into()),
            encoding: None,
            size: 10,
            filename: None,
            is_attachment: false,
            disposition: None,
        }
    }

    #[test]
    fn reply_headers_are_stored_and_a_missing_one_is_filled_later() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let read = |c: &Connection| -> (Option<String>, Option<String>) {
                c.query_row(
                    "SELECT in_reply_to_header, references_header FROM messages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
            };
            let (id, _) = upsert_message(c, &msg("k"), 1)?;
            assert_eq!(read(c), (None, None));
            let with = NewMessage {
                in_reply_to: Some("<p@x>".into()),
                references: Some("<a@x> <p@x>".into()),
                ..msg("k")
            };
            assert_eq!(upsert_message(c, &with, 2)?, (id, false));
            assert_eq!(read(c), (Some("<p@x>".into()), Some("<a@x> <p@x>".into())));
            // a stored value is never overwritten
            let other = NewMessage {
                references: Some("<z@x>".into()),
                ..msg("k")
            };
            upsert_message(c, &other, 3)?;
            assert_eq!(read(c).1.as_deref(), Some("<a@x> <p@x>"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn seen_follows_every_flag_write() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let seen = |c: &Connection| -> bool {
                c.query_row("SELECT seen FROM message_locations", [], |r| r.get(0))
                    .unwrap()
            };
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "INBOX", None)?;
            let (m, _) = upsert_message(c, &msg("k"), 1)?;
            upsert_location(c, m, f, 1, &[], &[])?;
            assert!(!seen(c));
            upsert_location(c, m, f, 1, &["\\Seen".into()], &[])?; // conflict path
            assert!(seen(c));
            set_flags(c, f, 1, &["\\Flagged".into()])?;
            assert!(!seen(c));
            set_flags(c, f, 1, &["\\Flagged".into(), "\\Seen".into()])?;
            assert!(seen(c));
            for look_alike in ["\\SeenX", "$Seen", "\\seen", "x\\Seen", "Seen"] {
                set_flags(c, f, 1, &[look_alike.into()])?;
                assert!(!seen(c), "{look_alike}");
                crate::db::testutil::assert_seen_matches_flags(c);
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn same_key_yields_one_row() {
        let db = Db::open_in_memory().unwrap();
        let (a, new_a) = db.read(|c| upsert_message(c, &msg("k"), 1)).unwrap();
        let (b, new_b) = db.read(|c| upsert_message(c, &msg("k"), 2)).unwrap();
        assert_eq!(a, b);
        assert!(new_a);
        assert!(!new_b);
        let n: i64 = db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 1);
        let (from, name, to): (String, String, String) = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT from_addr, from_name, to_json FROM messages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap();
        assert_eq!((from.as_str(), name.as_str()), ("ann@x.de", "Ann"));
        let parsed: Vec<Address> = serde_json::from_str(&to).unwrap();
        assert_eq!(parsed[0].addr, "b@x.de");
    }

    #[test]
    fn delete_locations_except_keeps_listed() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "INBOX", None)?;
            let (m, _) = upsert_message(c, &msg("k"), 1)?;
            for uid in 1..=4 {
                upsert_location(c, m, f, uid, &[], &[])?;
            }
            let uids = |c: &Connection| -> Result<Vec<u32>> {
                Ok(c.prepare("SELECT uid FROM message_locations ORDER BY uid")?
                    .query_map([], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?)
            };
            // Only the window 1..=3 is touched: 4 stays although it is not listed.
            assert_eq!(delete_locations_except(c, f, 1, 3, &[2])?, 2);
            assert_eq!(uids(c)?, vec![2, 4]);
            assert_eq!(delete_locations_except(c, f, 1, u32::MAX, &[])?, 2);
            // the message is now without any location
            assert_eq!(delete_orphans(c)?, 1);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn delete_orphans_removes_index_and_embed_entries_and_empty_threads() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "INBOX", None)?;
            let keep = crate::db::testutil::add_msg(c, "keep", 1, f, 1);
            let (gone, _) = upsert_message(c, &msg("gone"), 1)?;
            c.execute(
                "INSERT INTO threads (id, subject_norm) VALUES (1, 'a'), (2, 'b')",
                [],
            )?;
            c.execute("UPDATE messages SET thread_id = 1 WHERE id = ?1", [keep])?;
            c.execute("UPDATE messages SET thread_id = 2 WHERE id = ?1", [gone])?;
            for (id, stage) in [
                (keep, "index"),
                (gone, "text"),
                (gone, "index"),
                (gone, "embed"),
            ] {
                crate::db::queue::enqueue(c, "message", id, stage)?;
            }
            assert_eq!(delete_orphans(c)?, 1);
            let q: i64 = c.query_row("SELECT COUNT(*) FROM index_queue", [], |r| r.get(0))?;
            let t: Vec<i64> = c
                .prepare("SELECT id FROM threads")?
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            assert_eq!((q, t), (1, vec![1]));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn message_ids_are_never_reused_after_an_orphan_delete() {
        use crate::db::activity::{self, Kind, NewActivity};
        let db = Db::open_in_memory().unwrap();
        let (f, old) = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                let id = crate::db::testutil::add_msg(c, "old", 10, f, 1);
                c.execute(
                    "UPDATE messages SET subject = 'Kündigung' WHERE id = ?1",
                    [id],
                )?;
                activity::append(
                    c,
                    &NewActivity {
                        ts: 1,
                        client_id: None,
                        client_name: "agent",
                        tool: "get_email",
                        kind: Kind::Read,
                        account_id: None,
                        message_id: Some(id),
                        params: &serde_json::json!({ "message_id": id }),
                        ok: true,
                        result: &crate::i18n::message::UiMessage::new(
                            crate::i18n::message::Code::MailRead,
                        ),
                        undo: None,
                    },
                )?;
                // the newest mail is deleted on the server: location gone, orphan removed
                c.execute("DELETE FROM message_locations WHERE message_id = ?1", [id])?;
                assert_eq!(delete_orphans(c)?, 1);
                Ok((f, id))
            })
            .unwrap();
        let new = db
            .write(|c| {
                let id = crate::db::testutil::add_msg(c, "new", 20, f, 2);
                c.execute(
                    "UPDATE messages SET subject = 'Newsletter' WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .unwrap();
        assert!(new > old, "new {new}, old {old}");
        let log = db.read(|c| activity::list(c, None, None, 10, 100)).unwrap();
        // the old row shows no mail rather than another one
        assert_eq!(log[0].message_subject, None);
        let mark: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key = 'messages_last_id'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(mark, new.to_string());
    }

    #[test]
    fn message_ids_are_never_reused_after_an_account_is_re_added() {
        let db = Db::open_in_memory().unwrap();
        let old = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                let id = crate::db::testutil::add_msg(c, "k", 10, f, 1);
                accounts::delete(c, acc)?;
                Ok(id)
            })
            .unwrap();
        let new = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 2)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                Ok(crate::db::testutil::add_msg(c, "k", 10, f, 1))
            })
            .unwrap();
        assert!(new > old, "new {new}, old {old}");
    }

    #[test]
    fn a_failed_insert_does_not_advance_the_mark() {
        let db = Db::open_in_memory().unwrap();
        let first = db
            .write(|c| Ok(upsert_message(c, &msg("a"), 1)?.0))
            .unwrap();
        let res: Result<()> = db.write(|c| {
            upsert_message(c, &msg("b"), 1)?;
            Err(crate::Error::Invalid("boom".into()))
        });
        assert!(res.is_err());
        let next = db
            .write(|c| Ok(upsert_message(c, &msg("c"), 1)?.0))
            .unwrap();
        assert_eq!(next, first + 1);
    }

    #[test]
    fn flags_and_body_text() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "INBOX", None)?;
            let (m, _) = upsert_message(c, &msg("k"), 1)?;
            upsert_location(c, m, f, 1, &["\\Seen".to_string()], &[part("1")])?;
            let both = ["\\Seen".to_string(), "\\Flagged".to_string()];
            assert_eq!(set_flags(c, f, 1, &both)?, 1);
            assert_eq!(
                set_flags(c, f, 1, &both)?,
                0,
                "unchanged flags are not rewritten"
            );
            let flags: String =
                c.query_row("SELECT flags FROM message_locations", [], |r| r.get(0))?;
            assert_eq!(flags, r#"["\\Seen","\\Flagged"]"#);
            set_body_text(c, m, "hello")?;
            let b: String = c.query_row("SELECT body_text FROM messages", [], |r| r.get(0))?;
            assert_eq!(b, "hello");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn fetch_target_prefers_any_location_of_account() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a1 = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let a2 = accounts::insert(c, &new_account("b@x.de"), 1)?;
            let f1 = folders::upsert(c, a1, "INBOX", None)?;
            let f2 = folders::upsert(c, a2, "Mail/Box", None)?;
            let (m, _) = upsert_message(c, &msg("k"), 1)?;
            upsert_location(c, m, f1, 5, &[], &[part("1.1")])?;
            upsert_location(c, m, f2, 9, &[], &[part("2")])?;
            let t = fetch_target(c, m, a2)?.unwrap();
            assert_eq!(
                (t.folder_id, t.folder_path.as_str(), t.uid, t.message_id),
                (f2, "Mail/Box", 9, m)
            );
            assert_eq!(t.text_parts, vec![part("2")]);
            let t1 = fetch_target(c, m, a1)?.unwrap();
            assert_eq!((t1.folder_id, t1.uid), (f1, 5));
            let a3 = accounts::insert(c, &new_account("c@x.de"), 1)?;
            assert!(fetch_target(c, m, a3)?.is_none());
            Ok(())
        })
        .unwrap();
    }
}
