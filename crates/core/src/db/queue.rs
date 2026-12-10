//! Retry queue for indexing stages.

use rusqlite::{params, Connection};

use crate::Result;

pub const STAGE_TEXT: &str = "text";
pub const STAGE_INDEX: &str = "index";
pub const STAGE_EMBED: &str = "embed";
pub const STAGE_EXTRACT: &str = "extract";
pub const STAGE_SPAM: &str = "spam";
pub const MAX_ATTEMPTS: u32 = 5;

/// Idempotent: an existing entry for the same object and stage is kept.
pub fn enqueue(c: &Connection, object_type: &str, object_id: i64, stage: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![object_type, object_id, stage])?;
    Ok(())
}

/// Like `enqueue`, with a priority (higher runs first); an existing row is kept.
pub fn enqueue_prio(
    c: &Connection,
    object_type: &str,
    object_id: i64,
    stage: &str,
    priority: i64,
) -> Result<()> {
    c.prepare_cached(
        "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
         VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![object_type, object_id, stage, priority])?;
    Ok(())
}

/// Object ids due for the stage across all accounts: attempts < MAX_ATTEMPTS and
/// next_attempt_at <= now, highest priority first, newest entry first within a priority.
pub fn next_due(c: &Connection, stage: &str, now: i64, limit: u32) -> Result<Vec<i64>> {
    let mut stmt = c.prepare(
        "SELECT object_id FROM index_queue
         WHERE stage = ?1 AND attempts < ?2 AND next_attempt_at <= ?3
         ORDER BY priority DESC, id DESC LIMIT ?4",
    )?;
    let ids = stmt
        .query_map(params![stage, MAX_ATTEMPTS, now, limit], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

/// Like `next_due`, with the `object_type` of each entry (`message` or `attachment`).
pub fn next_due_objects(
    c: &Connection,
    stage: &str,
    now: i64,
    limit: u32,
) -> Result<Vec<(String, i64)>> {
    let mut stmt = c.prepare(
        "SELECT object_type, object_id FROM index_queue
         WHERE stage = ?1 AND attempts < ?2 AND next_attempt_at <= ?3
         ORDER BY priority DESC, id DESC LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![stage, MAX_ATTEMPTS, now, limit], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Attachment ids due for `STAGE_EXTRACT`, newest message date first (the priority is the
/// message date, so the walk follows `index_queue_due` instead of sorting every due row);
/// only attachments of mails that have a location in the account.
pub fn next_attachments(c: &Connection, account_id: i64, now: i64, limit: u32) -> Result<Vec<i64>> {
    let mut stmt = c.prepare(NEXT_ATTACHMENTS)?;
    let ids = stmt
        .query_map(
            params![STAGE_EXTRACT, MAX_ATTEMPTS, now, account_id, limit],
            |r| r.get(0),
        )?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

const NEXT_ATTACHMENTS: &str = "SELECT a.id FROM index_queue q
           JOIN attachments a ON a.id = q.object_id
         WHERE q.object_type = 'attachment' AND q.stage = ?1
           AND q.attempts < ?2 AND q.next_attempt_at <= ?3
           AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                       WHERE l.message_id = a.message_id AND f.account_id = ?4)
         ORDER BY q.priority DESC, q.id DESC LIMIT ?5";

/// `(pending, failed)` entries of a stage; failed means attempts exhausted.
pub fn count(c: &Connection, stage: &str) -> Result<(u32, u32)> {
    Ok(c.query_row(
        "SELECT COALESCE(SUM(attempts < ?2), 0), COALESCE(SUM(attempts >= ?2), 0)
         FROM index_queue WHERE stage = ?1",
        params![stage, MAX_ATTEMPTS],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// `count` over the entries whose mail (or the attachment's mail) has a location in one of
/// the accounts of the JSON array `accounts`.
pub fn count_in(c: &Connection, stage: &str, accounts: &str) -> Result<(u32, u32)> {
    Ok(c.query_row(
        "SELECT COALESCE(SUM(q.attempts < ?2), 0), COALESCE(SUM(q.attempts >= ?2), 0)
         FROM index_queue q
         WHERE q.stage = ?1
           AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                       WHERE l.message_id = CASE q.object_type
                               WHEN 'message' THEN q.object_id
                               WHEN 'attachment' THEN (SELECT a.message_id FROM attachments a
                                                       WHERE a.id = q.object_id)
                             END
                         AND f.account_id IN (SELECT value FROM json_each(?3)))",
        params![stage, MAX_ATTEMPTS, accounts],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// Message ids of the account that are due: attempts < MAX_ATTEMPTS and
/// next_attempt_at <= now, newest `messages.date` first.
pub fn next_batch(
    c: &Connection,
    account_id: i64,
    stage: &str,
    now: i64,
    limit: u32,
) -> Result<Vec<i64>> {
    let mut stmt = c.prepare(
        "SELECT m.id FROM index_queue q JOIN messages m ON m.id = q.object_id
         WHERE q.object_type = 'message' AND q.stage = ?1
           AND q.attempts < ?2 AND q.next_attempt_at <= ?3
           AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                       WHERE l.message_id = m.id AND f.account_id = ?4)
         ORDER BY m.date DESC, m.id DESC LIMIT ?5",
    )?;
    let ids = stmt
        .query_map(params![stage, MAX_ATTEMPTS, now, account_id, limit], |r| {
            r.get(0)
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

pub fn complete(c: &Connection, object_type: &str, object_id: i64, stage: &str) -> Result<()> {
    c.execute(
        "DELETE FROM index_queue WHERE object_type = ?1 AND object_id = ?2 AND stage = ?3",
        params![object_type, object_id, stage],
    )?;
    Ok(())
}

/// Records a failure of the text stage. On the last attempt the message enters the index
/// stage without text (a header-only chunk), so it can still be found by subject and sender.
pub fn fail_text(c: &Connection, message_id: i64, err: &str, now: i64) -> Result<()> {
    fail(c, "message", message_id, STAGE_TEXT, err, now)?;
    c.execute(
        "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
         SELECT 'message', m.id, ?1, COALESCE(m.date, 0)
         FROM messages m JOIN index_queue q
           ON q.object_type = 'message' AND q.object_id = m.id AND q.stage = ?2
         WHERE m.id = ?3 AND q.attempts >= ?4",
        params![STAGE_INDEX, STAGE_TEXT, message_id, MAX_ATTEMPTS],
    )?;
    Ok(())
}

/// Failed attempts of the entry; `None` without an entry.
pub fn attempts(
    c: &Connection,
    object_type: &str,
    object_id: i64,
    stage: &str,
) -> Result<Option<u32>> {
    use rusqlite::OptionalExtension;
    Ok(c.query_row(
        "SELECT attempts FROM index_queue
         WHERE object_type = ?1 AND object_id = ?2 AND stage = ?3",
        params![object_type, object_id, stage],
        |r| r.get(0),
    )
    .optional()?)
}

/// Gives entries of `stage` that ran out of attempts a fresh start; returns how many.
pub fn reset_exhausted(c: &Connection, stage: &str) -> Result<usize> {
    Ok(c.execute(
        "UPDATE index_queue SET attempts = 0, next_attempt_at = 0, last_error = NULL
         WHERE stage = ?1 AND attempts >= ?2",
        params![stage, MAX_ATTEMPTS],
    )?)
}

/// Records a failure: attempts + 1, next try after `60 * 2^attempts` seconds
/// (attempts counted before the increment, so the first failure waits 60 s).
pub fn fail(
    c: &Connection,
    object_type: &str,
    object_id: i64,
    stage: &str,
    err: &str,
    now: i64,
) -> Result<()> {
    c.execute(
        "UPDATE index_queue SET
           last_error = ?1,
           next_attempt_at = ?2 + 60 * (1 << MIN(attempts, 20)),
           attempts = attempts + 1
         WHERE object_type = ?3 AND object_id = ?4 AND stage = ?5",
        params![err, now, object_type, object_id, stage],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, folders};
    use crate::Db;

    fn setup() -> (Db, i64, i64) {
        let db = Db::open_in_memory().unwrap();
        let (a, f) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, a, "INBOX", None)?;
                Ok((a, f))
            })
            .unwrap();
        (db, a, f)
    }

    fn queue_len(db: &Db) -> i64 {
        db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM index_queue", [], |r| r.get(0))?))
            .unwrap()
    }

    #[test]
    fn enqueue_twice_is_one_row() {
        let (db, _, _) = setup();
        db.write(|c| enqueue(c, "message", 1, STAGE_TEXT)).unwrap();
        db.write(|c| enqueue(c, "message", 1, STAGE_TEXT)).unwrap();
        assert_eq!(queue_len(&db), 1);
    }

    #[test]
    fn next_batch_orders_newest_first_and_respects_backoff() {
        let (db, a, f) = setup();
        let ids: Vec<i64> = db
            .write(|c| {
                let ids: Vec<i64> = [("a", 100), ("b", 300), ("c", 200)]
                    .iter()
                    .enumerate()
                    .map(|(i, (k, d))| add_msg(c, k, *d, f, i as u32 + 1))
                    .collect();
                for id in &ids {
                    enqueue(c, "message", *id, STAGE_TEXT)?;
                }
                Ok(ids)
            })
            .unwrap();
        let batch = |now, limit| {
            db.read(|c| next_batch(c, a, STAGE_TEXT, now, limit))
                .unwrap()
        };
        assert_eq!(batch(1000, 10), vec![ids[1], ids[2], ids[0]]);
        assert_eq!(batch(1000, 2).len(), 2);
        assert!(db
            .read(|c| next_batch(c, a, "other", 1000, 10))
            .unwrap()
            .is_empty());
        db.write(|c| fail(c, "message", ids[1], STAGE_TEXT, "e", 1000))
            .unwrap();
        assert_eq!(batch(1059, 10), vec![ids[2], ids[0]]);
        assert_eq!(batch(1060, 10), vec![ids[1], ids[2], ids[0]]);
        // second failure: backoff 120 s
        db.write(|c| fail(c, "message", ids[1], STAGE_TEXT, "e", 2000))
            .unwrap();
        assert!(!batch(2119, 10).contains(&ids[1]));
        assert!(batch(2120, 10).contains(&ids[1]));
    }

    #[test]
    fn item_disappears_after_max_attempts() {
        let (db, a, f) = setup();
        let id = db
            .write(|c| {
                let id = add_msg(c, "a", 1, f, 1);
                enqueue(c, "message", id, STAGE_TEXT)?;
                Ok(id)
            })
            .unwrap();
        for _ in 0..MAX_ATTEMPTS {
            db.write(|c| fail(c, "message", id, STAGE_TEXT, "kaputt", 0))
                .unwrap();
        }
        assert!(db
            .read(|c| next_batch(c, a, STAGE_TEXT, i64::MAX, 10))
            .unwrap()
            .is_empty());
        let (n, err): (i64, Option<String>) = db
            .read(|c| {
                Ok(
                    c.query_row("SELECT attempts, last_error FROM index_queue", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?,
                )
            })
            .unwrap();
        assert_eq!((n, err.as_deref()), (5, Some("kaputt")));
        db.write(|c| complete(c, "message", id, STAGE_TEXT))
            .unwrap();
        assert_eq!(queue_len(&db), 0);
    }

    #[test]
    fn next_due_orders_by_priority_across_accounts_and_respects_backoff() {
        let (db, _, f) = setup();
        let ids: Vec<i64> = db
            .write(|c| {
                let a2 = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let f2 = folders::upsert(c, a2, "INBOX", None)?;
                let ids = vec![
                    add_msg(c, "a", 1, f, 1),
                    add_msg(c, "b", 1, f2, 1),
                    add_msg(c, "c", 1, f, 2),
                ];
                enqueue_prio(c, "message", ids[0], STAGE_INDEX, 5)?;
                enqueue_prio(c, "message", ids[1], STAGE_INDEX, 9)?;
                enqueue_prio(c, "message", ids[2], STAGE_INDEX, 5)?;
                Ok(ids)
            })
            .unwrap();
        let due = |now, limit| db.read(|c| next_due(c, STAGE_INDEX, now, limit)).unwrap();
        // priority first, then newest queue row first
        assert_eq!(due(0, 10), vec![ids[1], ids[2], ids[0]]);
        assert_eq!(due(0, 2), vec![ids[1], ids[2]]);
        assert!(db
            .read(|c| next_due(c, STAGE_EMBED, 0, 10))
            .unwrap()
            .is_empty());
        db.write(|c| fail(c, "message", ids[1], STAGE_INDEX, "e", 1000))
            .unwrap();
        assert_eq!(due(1059, 10), vec![ids[2], ids[0]]);
        assert_eq!(due(1060, 10), vec![ids[1], ids[2], ids[0]]);
        for _ in 0..MAX_ATTEMPTS {
            db.write(|c| fail(c, "message", ids[2], STAGE_INDEX, "e", 0))
                .unwrap();
        }
        assert_eq!(due(i64::MAX, 10), vec![ids[1], ids[0]]);
    }

    #[test]
    fn next_attachments_walks_the_due_index_without_sorting() {
        let (db, _, _) = setup();
        let plan: Vec<String> = db
            .read(|c| {
                Ok(
                    c.prepare(&format!("EXPLAIN QUERY PLAN {NEXT_ATTACHMENTS}"))?
                        .query_map(params![STAGE_EXTRACT, MAX_ATTEMPTS, 0, 1, 10], |r| {
                            r.get::<_, String>(3)
                        })?
                        .collect::<std::result::Result<_, _>>()?,
                )
            })
            .unwrap();
        assert!(
            plan.iter().any(|p| p.contains("index_queue_due")),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|p| p.contains("TEMP B-TREE")), "{plan:?}");
    }

    #[test]
    fn enqueue_prio_keeps_existing_row() {
        let (db, _, _) = setup();
        db.write(|c| {
            enqueue_prio(c, "message", 1, STAGE_INDEX, 3)?;
            enqueue_prio(c, "message", 1, STAGE_INDEX, 99)
        })
        .unwrap();
        let (n, prio): (i64, i64) = db
            .read(|c| {
                Ok(
                    c.query_row("SELECT COUNT(*), MAX(priority) FROM index_queue", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?,
                )
            })
            .unwrap();
        assert_eq!((n, prio), (1, 3));
    }

    #[test]
    fn count_splits_pending_and_failed() {
        let (db, _, _) = setup();
        assert_eq!(db.read(|c| count(c, STAGE_INDEX)).unwrap(), (0, 0));
        db.write(|c| {
            enqueue(c, "message", 1, STAGE_INDEX)?;
            enqueue(c, "message", 2, STAGE_INDEX)?;
            enqueue(c, "message", 3, STAGE_EMBED)?;
            Ok(())
        })
        .unwrap();
        for _ in 0..MAX_ATTEMPTS {
            db.write(|c| fail(c, "message", 2, STAGE_INDEX, "e", 0))
                .unwrap();
        }
        assert_eq!(db.read(|c| count(c, STAGE_INDEX)).unwrap(), (1, 1));
        assert_eq!(db.read(|c| count(c, STAGE_EMBED)).unwrap(), (1, 0));
    }
}
