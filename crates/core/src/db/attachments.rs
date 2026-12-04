//! Attachment parts of messages: metadata, extraction status and extracted text.

use std::collections::HashSet;
use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::db::queue::{self, STAGE_EXTRACT};
use crate::mail::model::PartInfo;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentStatus {
    Pending,
    Done,
    Failed,
    SkippedType,
    SkippedSize,
}

impl AttachmentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AttachmentStatus::Pending => "pending",
            AttachmentStatus::Done => "done",
            AttachmentStatus::Failed => "failed",
            AttachmentStatus::SkippedType => "skipped_type",
            AttachmentStatus::SkippedSize => "skipped_size",
        }
    }
}

impl FromStr for AttachmentStatus {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "pending" => AttachmentStatus::Pending,
            "done" => AttachmentStatus::Done,
            "failed" => AttachmentStatus::Failed,
            "skipped_type" => AttachmentStatus::SkippedType,
            "skipped_size" => AttachmentStatus::SkippedSize,
            other => return Err(Error::Invalid(format!("unknown attachment status {other}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    pub id: i64,
    pub message_id: i64,
    pub part: String,
    pub filename: Option<String>,
    pub mime_type: String,
    pub encoding: Option<String>,
    pub charset: Option<String>,
    pub size: u32,
    pub status: AttachmentStatus,
    pub content_hash: Option<String>,
    pub text: Option<String>,
    /// An image shown inside the mail, not counted or listed as an attachment.
    pub inline: bool,
}

const COLS: &str = "id, message_id, part, filename, mime_type, encoding, charset, size, status,
                    content_hash, text, inline";

fn read(r: &Row<'_>) -> rusqlite::Result<Attachment> {
    let status: String = r.get(8)?;
    Ok(Attachment {
        id: r.get(0)?,
        message_id: r.get(1)?,
        part: r.get(2)?,
        filename: r.get(3)?,
        mime_type: r.get(4)?,
        encoding: r.get(5)?,
        charset: r.get(6)?,
        size: r.get(7)?,
        status: status.parse().map_err(|e: Error| {
            rusqlite::Error::FromSqlConversionFailure(
                8,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::other(e.to_string())),
            )
        })?,
        content_hash: r.get(9)?,
        text: r.get(10)?,
        inline: r.get(11)?,
    })
}

/// Metadata of an attachment as the tools report it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AttachmentInfo {
    pub id: i64,
    pub message_id: i64,
    pub filename: Option<String>,
    pub mime_type: String,
    /// Size on the server (transfer-encoded), from BODYSTRUCTURE.
    pub size: u32,
    pub status: AttachmentStatus,
    /// An image shown inside the mail (signature logo), not a real attachment.
    pub inline: bool,
}

impl AttachmentInfo {
    pub fn of(att: &Attachment) -> AttachmentInfo {
        AttachmentInfo {
            id: att.id,
            message_id: att.message_id,
            filename: att.filename.clone(),
            mime_type: att.mime_type.clone(),
            size: att.size,
            status: att.status,
            inline: att.inline,
        }
    }
}

/// Estimated decoded size: BODYSTRUCTURE reports the encoded size (base64 = 4/3 of the data).
pub fn estimated_size(size: u32, encoding: Option<&str>) -> u64 {
    let size = u64::from(size);
    match encoding {
        Some(e) if e.eq_ignore_ascii_case("base64") => size * 3 / 4,
        _ => size,
    }
}

fn initial_status(
    p: &PartInfo,
    max_bytes: u64,
    classify: fn(&str, Option<&str>) -> bool,
) -> AttachmentStatus {
    if !classify(&p.mime_type, p.filename.as_deref()) {
        AttachmentStatus::SkippedType
    } else if estimated_size(p.size, p.encoding.as_deref()) > max_bytes {
        AttachmentStatus::SkippedSize
    } else {
        AttachmentStatus::Pending
    }
}

/// Inserts missing rows for the message's attachment parts (`INSERT OR IGNORE` on
/// `(message_id, part)`). New rows get their status from `classify` (eligible type?) and the
/// size limit; pending ones are queued (`STAGE_EXTRACT`, priority = message date).
/// Returns the number of new rows.
pub fn sync_for_message(
    c: &Connection,
    message_id: i64,
    parts: &[PartInfo],
    date: Option<i64>,
    max_bytes: u64,
    classify: fn(&str, Option<&str>) -> bool,
) -> Result<usize> {
    let mut insert = c.prepare_cached(
        "INSERT OR IGNORE INTO attachments
           (message_id, part, filename, mime_type, encoding, charset, size, status, inline)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut added = 0;
    for p in parts.iter().filter(|p| p.is_attachment) {
        let status = initial_status(p, max_bytes, classify);
        let n = insert.execute(params![
            message_id,
            p.part,
            p.filename,
            p.mime_type,
            p.encoding,
            p.charset,
            p.size,
            status.as_str(),
            p.is_inline_image()
        ])?;
        if n == 0 {
            continue;
        }
        added += 1;
        if status == AttachmentStatus::Pending {
            queue::enqueue_prio(
                c,
                "attachment",
                c.last_insert_rowid(),
                STAGE_EXTRACT,
                date.unwrap_or(0),
            )?;
        }
    }
    Ok(added)
}

/// The ids of all attachments (the cache sweep keeps the files of these).
pub fn all_ids(c: &Connection) -> Result<HashSet<i64>> {
    let mut stmt = c.prepare("SELECT id FROM attachments")?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

pub fn for_message(c: &Connection, message_id: i64) -> Result<Vec<Attachment>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLS} FROM attachments WHERE message_id = ?1 ORDER BY part"
    ))?;
    let rows = stmt
        .query_map([message_id], read)?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// The attachments a forward carries: every row except inline images, in MIME part order
/// (`1.2` before `1.10`).
pub fn forwardable(c: &Connection, message_id: i64) -> Result<Vec<Attachment>> {
    let mut rows: Vec<Attachment> = for_message(c, message_id)?
        .into_iter()
        .filter(|a| !a.inline)
        .collect();
    rows.sort_by_key(|a| part_key(&a.part));
    Ok(rows)
}

/// How many inline images (shown inside the mail, e.g. signature logos) the message has; a
/// forward never sends them.
pub fn inline_count(c: &Connection, message_id: i64) -> Result<u32> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM attachments WHERE message_id = ?1 AND inline = 1",
        [message_id],
        |r| r.get(0),
    )?)
}

/// Sort key of a MIME part number.
fn part_key(part: &str) -> Vec<u32> {
    part.split('.')
        .map(|n| n.parse().unwrap_or(u32::MAX))
        .collect()
}

pub fn get(c: &Connection, id: i64) -> Result<Option<Attachment>> {
    Ok(c.query_row(
        &format!("SELECT {COLS} FROM attachments WHERE id = ?1"),
        [id],
        read,
    )
    .optional()?)
}

/// Stores the extracted text and marks the attachment `done`. No-op for a deleted row.
pub fn set_done(c: &Connection, id: i64, text: &str, hash: Option<&str>, now: i64) -> Result<()> {
    c.execute(
        "UPDATE attachments SET status = 'done', text = ?2, content_hash = ?3, extracted_at = ?4
         WHERE id = ?1",
        params![id, text, hash, now],
    )?;
    Ok(())
}

pub fn set_status(c: &Connection, id: i64, status: AttachmentStatus) -> Result<()> {
    c.execute(
        "UPDATE attachments SET status = ?2 WHERE id = ?1",
        params![id, status.as_str()],
    )?;
    Ok(())
}

/// The text of any `done` attachment with this content hash (for dedupe).
pub fn done_text_by_hash(c: &Connection, hash: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT text FROM attachments WHERE content_hash = ?1 AND status = 'done'
         ORDER BY id LIMIT 1",
        [hash],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten())
}

/// `skipped_size` attachments whose estimated size now fits `max_bytes` become `pending` and
/// are queued (priority = message date), with attempts, backoff and error of an existing queue
/// row reset. Returns how many.
pub fn requeue_fitting(c: &Connection, max_bytes: u64) -> Result<usize> {
    let candidates: Vec<(i64, u32, Option<String>, i64)> = c
        .prepare(
            "SELECT a.id, a.size, a.encoding, COALESCE(m.date, 0)
             FROM attachments a JOIN messages m ON m.id = a.message_id
             WHERE a.status = 'skipped_size'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut n = 0;
    for (id, size, encoding, date) in candidates {
        if estimated_size(size, encoding.as_deref()) > max_bytes {
            continue;
        }
        set_status(c, id, AttachmentStatus::Pending)?;
        // UPSERT: an exhausted row left over for the same attachment starts afresh.
        c.execute(
            "INSERT INTO index_queue (object_type, object_id, stage, priority)
             VALUES ('attachment', ?1, ?2, ?3)
             ON CONFLICT (object_type, object_id, stage) DO UPDATE SET
               attempts = 0, next_attempt_at = 0, last_error = NULL, priority = excluded.priority",
            params![id, STAGE_EXTRACT, date],
        )?;
        n += 1;
    }
    Ok(n)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct AttachmentCounts {
    /// Attachments whose text is or will be read: `done`, `failed` and `pending` ones with an
    /// extract entry. Not counted: `skipped_type`, `skipped_size` (counted apart), inline
    /// images and pending rows nothing will read.
    pub total: u32,
    pub done: u32,
    pub failed: u32,
    pub skipped_size: u32,
}

const COUNTS_TOTAL_SQL: &str = "SELECT COALESCE(SUM(a.status IN ('done', 'failed')
                             OR (a.status = 'pending' AND q.id IS NOT NULL)), 0),
                COALESCE(SUM(a.status = 'done'), 0),
                COALESCE(SUM(a.status = 'failed'), 0),
                COALESCE(SUM(a.status = 'skipped_size'), 0)
         FROM attachments a
         LEFT JOIN index_queue q
           ON q.object_type = 'attachment' AND q.object_id = a.id AND q.stage = 'extract'
         WHERE a.inline = 0
           AND EXISTS (SELECT 1 FROM message_locations l WHERE l.message_id = a.message_id)";

const COUNTS_ACCOUNT_SQL: &str = "SELECT COALESCE(SUM(a.status IN ('done', 'failed')
                             OR (a.status = 'pending' AND q.id IS NOT NULL)), 0),
                COALESCE(SUM(a.status = 'done'), 0),
                COALESCE(SUM(a.status = 'failed'), 0),
                COALESCE(SUM(a.status = 'skipped_size'), 0)
         FROM attachments a
         LEFT JOIN index_queue q
           ON q.object_type = 'attachment' AND q.object_id = a.id AND q.stage = 'extract'
         WHERE a.inline = 0
           AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                       WHERE l.message_id = a.message_id AND f.account_id = ?1)";

fn counts_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<AttachmentCounts> {
    Ok(AttachmentCounts {
        total: r.get(0)?,
        done: r.get(1)?,
        failed: r.get(2)?,
        skipped_size: r.get(3)?,
    })
}

/// Counts over all attachments of mails located in any account.
pub fn counts_total(c: &Connection) -> Result<AttachmentCounts> {
    Ok(c.query_row(COUNTS_TOTAL_SQL, [], counts_of)?)
}

const COUNTS_IN_SQL: &str = "SELECT COALESCE(SUM(a.status IN ('done', 'failed')
                             OR (a.status = 'pending' AND q.id IS NOT NULL)), 0),
                COALESCE(SUM(a.status = 'done'), 0),
                COALESCE(SUM(a.status = 'failed'), 0),
                COALESCE(SUM(a.status = 'skipped_size'), 0)
         FROM attachments a
         LEFT JOIN index_queue q
           ON q.object_type = 'attachment' AND q.object_id = a.id AND q.stage = 'extract'
         WHERE a.inline = 0
           AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                       WHERE l.message_id = a.message_id
                         AND f.account_id IN (SELECT value FROM json_each(?1)))";

/// Counts over the attachments of mails located in any account of the JSON array `accounts`
/// (a mail in two of them counts once).
pub fn counts_in(c: &Connection, accounts: &str) -> Result<AttachmentCounts> {
    Ok(c.query_row(COUNTS_IN_SQL, [accounts], counts_of)?)
}

/// Counts over the attachments of mails located in the account.
pub fn counts_for_account(c: &Connection, account_id: i64) -> Result<AttachmentCounts> {
    Ok(c.query_row(COUNTS_ACCOUNT_SQL, [account_id], counts_of)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, chunks, folders};
    use crate::Db;

    const LIMIT: u64 = 25_000_000;

    fn pdf_only(mime: &str, _name: Option<&str>) -> bool {
        mime == "application/pdf"
    }

    fn part(p: &str, mime: &str, size: u32, enc: Option<&str>, att: bool) -> PartInfo {
        PartInfo {
            part: p.into(),
            mime_type: mime.into(),
            charset: None,
            encoding: enc.map(String::from),
            size,
            filename: att.then(|| format!("f{p}.bin")),
            is_attachment: att,
            disposition: None,
        }
    }

    /// Two accounts, one mail each (dates 100 in account 1, 300 in account 2).
    struct Fx {
        db: Db,
        a1: i64,
        a2: i64,
        m1: i64,
        m2: i64,
    }

    fn setup() -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (a1, a2, m1, m2) = db
            .write(|c| {
                let a1 = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let a2 = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let f1 = folders::upsert(c, a1, "INBOX", None)?;
                let f2 = folders::upsert(c, a2, "INBOX", None)?;
                Ok((
                    a1,
                    a2,
                    add_msg(c, "k1", 100, f1, 1),
                    add_msg(c, "k2", 300, f2, 1),
                ))
            })
            .unwrap();
        Fx { db, a1, a2, m1, m2 }
    }

    fn sync(c: &Connection, m: i64, parts: &[PartInfo], date: i64) -> usize {
        sync_for_message(c, m, parts, Some(date), LIMIT, pdf_only).unwrap()
    }

    fn queue_rows(c: &Connection) -> Vec<(String, i64, i64)> {
        c.prepare(
            "SELECT object_type, object_id, priority FROM index_queue WHERE stage = 'extract'
             ORDER BY object_id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn status_round_trips() {
        for s in [
            AttachmentStatus::Pending,
            AttachmentStatus::Done,
            AttachmentStatus::Failed,
            AttachmentStatus::SkippedType,
            AttachmentStatus::SkippedSize,
        ] {
            assert_eq!(s.as_str().parse::<AttachmentStatus>().unwrap(), s);
        }
        assert!("x".parse::<AttachmentStatus>().is_err());
    }

    #[test]
    fn estimated_size_is_three_quarters_for_base64() {
        assert_eq!(estimated_size(400, Some("base64")), 300);
        assert_eq!(estimated_size(400, Some("BASE64")), 300);
        assert_eq!(estimated_size(400, Some("7bit")), 400);
        assert_eq!(estimated_size(400, None), 400);
    }

    #[test]
    fn forwardable_skips_inline_images_in_numeric_part_order() {
        let fx = setup();
        let parts = vec![
            part("1.10", "application/pdf", 10, None, true),
            part("1.2", "text/plain", 10, None, true),
            part("1.3", "image/png", 10, None, true), // inline (no disposition)
            part("2", "application/zip", 10, None, true),
        ];
        fx.db.write(|c| Ok(sync(c, fx.m1, &parts, 100))).unwrap();
        let rows = fx.db.read(|c| forwardable(c, fx.m1)).unwrap();
        let order: Vec<&str> = rows.iter().map(|a| a.part.as_str()).collect();
        assert_eq!(order, ["1.2", "1.10", "2"]);
    }

    #[test]
    fn sync_classifies_by_type_and_size_and_is_idempotent() {
        let fx = setup();
        let parts = vec![
            part("1", "text/plain", 10, None, false), // body, ignored
            part("2", "application/pdf", 34_000_000, Some("base64"), true), // 25.5 MB
            part("3", "application/pdf", 30_000_000, Some("base64"), true), // 22.5 MB
            part("4", "image/png", 100, Some("base64"), true),
            part("5", "application/pdf", 26_000_000, Some("7bit"), true),
        ];
        let n = fx.db.write(|c| Ok(sync(c, fx.m1, &parts, 100))).unwrap();
        assert_eq!(n, 4);
        let rows = fx.db.read(|c| for_message(c, fx.m1)).unwrap();
        let st: Vec<(&str, AttachmentStatus)> =
            rows.iter().map(|a| (a.part.as_str(), a.status)).collect();
        assert_eq!(
            st,
            vec![
                ("2", AttachmentStatus::SkippedSize),
                ("3", AttachmentStatus::Pending),
                ("4", AttachmentStatus::SkippedType),
                ("5", AttachmentStatus::SkippedSize),
            ]
        );
        assert_eq!(rows[1].filename.as_deref(), Some("f3.bin"));
        assert_eq!(rows[1].encoding.as_deref(), Some("base64"));
        // only the pending row is queued, with the message date as priority
        let q = fx.db.read(|c| Ok(queue_rows(c))).unwrap();
        assert_eq!(q, vec![("attachment".to_string(), rows[1].id, 100)]);
        // a second call adds nothing and queues nothing more
        assert_eq!(fx.db.write(|c| Ok(sync(c, fx.m1, &parts, 100))).unwrap(), 0);
        assert_eq!(fx.db.read(|c| Ok(queue_rows(c))).unwrap().len(), 1);
        assert_eq!(fx.db.read(|c| for_message(c, fx.m1)).unwrap().len(), 4);
    }

    #[test]
    fn set_done_get_and_dedupe_by_hash() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[part("2", "application/pdf", 100, None, true)],
                    100,
                );
                sync(
                    c,
                    fx.m2,
                    &[part("2", "application/pdf", 100, None, true)],
                    300,
                );
                Ok(())
            })
            .unwrap();
        let a = fx.db.read(|c| for_message(c, fx.m1)).unwrap()[0].id;
        let b = fx.db.read(|c| for_message(c, fx.m2)).unwrap()[0].id;
        assert_eq!(fx.db.read(|c| done_text_by_hash(c, "h1")).unwrap(), None);
        fx.db
            .write(|c| set_done(c, a, "Inhalt", Some("h1"), 77))
            .unwrap();
        let got = fx.db.read(|c| get(c, a)).unwrap().unwrap();
        assert_eq!(
            (got.status, got.text.as_deref(), got.content_hash.as_deref()),
            (AttachmentStatus::Done, Some("Inhalt"), Some("h1"))
        );
        assert_eq!(
            fx.db
                .read(|c| done_text_by_hash(c, "h1"))
                .unwrap()
                .as_deref(),
            Some("Inhalt")
        );
        // not done -> not a dedupe source
        fx.db
            .write(|c| {
                set_status(c, b, AttachmentStatus::Failed)?;
                c.execute(
                    "UPDATE attachments SET content_hash = 'h2' WHERE id = ?1",
                    [b],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(fx.db.read(|c| done_text_by_hash(c, "h2")).unwrap(), None);
        assert!(fx.db.read(|c| get(c, 999)).unwrap().is_none());
    }

    #[test]
    fn deleting_a_message_cascades_attachments_chunks_and_queue() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[part("2", "application/pdf", 100, None, true)],
                    100,
                );
                let id = for_message(c, fx.m1)?[0].id;
                chunks::replace_for_attachment(c, id, fx.m1, "ctx", &["eins".into()])?;
                queue::enqueue(c, "attachment", id, queue::STAGE_EMBED)?;
                Ok(())
            })
            .unwrap();
        fx.db
            .write(|c| {
                c.execute("DELETE FROM messages WHERE id = ?1", [fx.m1])?;
                let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
                assert_eq!(n("SELECT COUNT(*) FROM attachments"), 0);
                assert_eq!(n("SELECT COUNT(*) FROM chunks"), 0);
                assert_eq!(n("SELECT COUNT(*) FROM vector_tombstones"), 1);
                assert_eq!(
                    n("SELECT COUNT(*) FROM index_queue WHERE object_type = 'attachment'"),
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn body_and_attachment_chunks_coexist() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[part("2", "application/pdf", 100, None, true)],
                    100,
                );
                let id = for_message(c, fx.m1)?[0].id;
                chunks::replace_for_message(c, fx.m1, "body", &["b0".into(), "b1".into()])?;
                chunks::replace_for_attachment(c, id, fx.m1, "att", &["a0".into()])?;
                let body = chunks::for_message(c, fx.m1)?;
                let att = chunks::for_attachment(c, id)?;
                assert_eq!(body.len(), 2);
                assert!(body.iter().all(|k| k.attachment_id.is_none()));
                assert_eq!(
                    (att.len(), att[0].seq, att[0].attachment_id),
                    (1, 0, Some(id))
                );
                assert_eq!(att[0].message_id, fx.m1);
                // replacing the body leaves the attachment chunks alone
                chunks::replace_for_message(c, fx.m1, "body", &["x".into()])?;
                assert_eq!(chunks::for_attachment(c, id)?, att);
                assert_eq!(chunks::for_message(c, fx.m1)?.len(), 1);
                // replacing the attachment chunks leaves the body alone and tombstones the old
                chunks::replace_for_attachment(c, id, fx.m1, "att", &[])?;
                assert!(chunks::for_attachment(c, id)?.is_empty());
                assert_eq!(chunks::for_message(c, fx.m1)?.len(), 1);
                assert!(chunks::take_tombstones(c, 10)?.contains(&att[0].id));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn chunks_by_message_use_an_index() {
        let fx = setup();
        let plan: Vec<String> = fx
            .db
            .read(|c| {
                Ok(
                    c.prepare("EXPLAIN QUERY PLAN SELECT id FROM chunks WHERE message_id = ?1")?
                        .query_map([1], |r| r.get::<_, String>(3))?
                        .collect::<std::result::Result<_, _>>()?,
                )
            })
            .unwrap();
        assert!(plan.iter().all(|p| !p.contains("SCAN chunks")), "{plan:?}");
        assert!(plan.iter().any(|p| p.contains("INDEX")), "{plan:?}");
    }

    #[test]
    fn duplicate_chunk_seq_within_one_scope_is_rejected() {
        let fx = setup();
        fx.db
            .write(|c| {
                let ins = |seq: i64| {
                    c.execute(
                        "INSERT INTO chunks (message_id, seq, context, text)
                         VALUES (?1, ?2, 'c', 't')",
                        params![fx.m1, seq],
                    )
                };
                ins(0)?;
                assert!(ins(0).is_err());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn next_due_objects_returns_types_and_next_attachments_scopes_the_account() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[part("2", "application/pdf", 100, None, true)],
                    100,
                );
                sync(
                    c,
                    fx.m2,
                    &[part("2", "application/pdf", 100, None, true)],
                    300,
                );
                queue::enqueue_prio(c, "message", fx.m1, queue::STAGE_EXTRACT, 50)?;
                Ok(())
            })
            .unwrap();
        let a1 = fx.db.read(|c| for_message(c, fx.m1)).unwrap()[0].id;
        let a2 = fx.db.read(|c| for_message(c, fx.m2)).unwrap()[0].id;
        let due = fx
            .db
            .read(|c| queue::next_due_objects(c, STAGE_EXTRACT, 0, 10))
            .unwrap();
        assert_eq!(
            due,
            vec![
                ("attachment".to_string(), a2),
                ("attachment".to_string(), a1),
                ("message".to_string(), fx.m1)
            ]
        );
        let one = fx
            .db
            .read(|c| queue::next_due_objects(c, STAGE_EXTRACT, 0, 1))
            .unwrap();
        assert_eq!(one.len(), 1);
        let next = |acc: i64, now: i64| {
            fx.db
                .read(|c| queue::next_attachments(c, acc, now, 10))
                .unwrap()
        };
        assert_eq!(next(fx.a1, 0), vec![a1]);
        assert_eq!(next(fx.a2, 0), vec![a2]);
        // backoff is respected
        fx.db
            .write(|c| queue::fail(c, "attachment", a1, STAGE_EXTRACT, "e", 1000))
            .unwrap();
        assert!(next(fx.a1, 1000).is_empty());
    }

    #[test]
    fn next_attachments_puts_the_newest_mail_first() {
        let fx = setup();
        let (older, newer) = fx
            .db
            .write(|c| {
                let f = folders::upsert(c, fx.a1, "Archive", None)?;
                let m3 = add_msg(c, "k3", 900, f, 1);
                let p = [part("2", "application/pdf", 100, None, true)];
                sync(c, fx.m1, &p, 100);
                sync(c, m3, &p, 900);
                Ok((for_message(c, fx.m1)?[0].id, for_message(c, m3)?[0].id))
            })
            .unwrap();
        assert_eq!(
            fx.db
                .read(|c| queue::next_attachments(c, fx.a1, 0, 10))
                .unwrap(),
            vec![newer, older]
        );
    }

    #[test]
    fn requeue_fitting_after_raising_the_limit() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[
                        part("2", "application/pdf", 40_000_000, Some("base64"), true), // 30 MB
                        part("3", "application/pdf", 80_000_000, Some("base64"), true), // 60 MB
                    ],
                    100,
                );
                Ok(())
            })
            .unwrap();
        assert!(fx.db.read(|c| Ok(queue_rows(c))).unwrap().is_empty());
        assert_eq!(fx.db.write(|c| requeue_fitting(c, LIMIT)).unwrap(), 0);
        assert_eq!(fx.db.write(|c| requeue_fitting(c, 50_000_000)).unwrap(), 1);
        let rows = fx.db.read(|c| for_message(c, fx.m1)).unwrap();
        assert_eq!(rows[0].status, AttachmentStatus::Pending);
        assert_eq!(rows[1].status, AttachmentStatus::SkippedSize);
        assert_eq!(
            fx.db.read(|c| Ok(queue_rows(c))).unwrap(),
            vec![("attachment".to_string(), rows[0].id, 100)]
        );
        assert_eq!(fx.db.write(|c| requeue_fitting(c, 50_000_000)).unwrap(), 0);
    }

    #[test]
    fn requeue_resets_an_exhausted_queue_row() {
        let fx = setup();
        let id = fx
            .db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[part(
                        "2",
                        "application/pdf",
                        40_000_000,
                        Some("base64"),
                        true,
                    )],
                    100,
                );
                let id = for_message(c, fx.m1)?[0].id;
                // Left over from an earlier life of the attachment: exhausted queue row.
                c.execute(
                    "INSERT INTO index_queue
                       (object_type, object_id, stage, priority, attempts, next_attempt_at,
                        last_error)
                     VALUES ('attachment', ?1, 'extract', 100, 5, 9999999999,
                             'Anhang nicht lesbar')",
                    [id],
                )?;
                Ok(id)
            })
            .unwrap();
        assert_eq!(fx.db.write(|c| requeue_fitting(c, 50_000_000)).unwrap(), 1);
        let row: (i64, i64, Option<String>) = fx
            .db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT attempts, next_attempt_at, last_error FROM index_queue
                     WHERE object_type = 'attachment' AND object_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap();
        assert_eq!(row, (0, 0, None));
        assert_eq!(
            fx.db
                .read(|c| queue::next_due(c, STAGE_EXTRACT, 0, 10))
                .unwrap(),
            vec![id]
        );
    }

    #[test]
    fn inline_images_are_stored_flagged_and_not_counted() {
        let fx = setup();
        let mut logo = part("2", "image/png", 100, None, true);
        logo.disposition = Some("inline".into());
        let mut pdf = part("3", "application/pdf", 100, None, true);
        pdf.disposition = Some("inline".into());
        fx.db
            .write(|c| {
                sync(c, fx.m1, &[logo, pdf], 100);
                // even an eligible inline image (made pending by a custom classifier) is no
                // attachment for the counts
                let mut img = part("4", "image/gif", 100, None, true);
                img.disposition = None;
                sync_for_message(c, fx.m1, &[img], Some(100), LIMIT, |_, _| true)?;
                Ok(())
            })
            .unwrap();
        let rows = fx.db.read(|c| for_message(c, fx.m1)).unwrap();
        let inline: Vec<(&str, bool)> = rows.iter().map(|a| (a.part.as_str(), a.inline)).collect();
        assert_eq!(inline, vec![("2", true), ("3", false), ("4", true)]);
        assert!(AttachmentInfo::of(&rows[0]).inline);
        assert_eq!(
            fx.db.read(|c| counts_for_account(c, fx.a1)).unwrap(),
            AttachmentCounts {
                total: 1,
                ..Default::default()
            }
        );
        assert_eq!(fx.db.read(counts_total).unwrap().total, 1);
    }

    #[test]
    fn counts_cover_the_account_and_only_attachments_that_can_be_read() {
        let fx = setup();
        fx.db
            .write(|c| {
                sync(
                    c,
                    fx.m1,
                    &[
                        part("2", "application/pdf", 100, None, true),
                        part("3", "application/pdf", 100, None, true),
                        part("4", "application/pdf", 100, None, true),
                        part("5", "application/pdf", 90_000_000, None, true),
                        part("6", "image/png", 100, None, true),
                        part("7", "application/pdf", 100, None, true),
                    ],
                    100,
                );
                // pending without an extract entry: nothing will ever read it
                let stranded = for_message(c, fx.m1)?[5].id;
                queue::complete(c, "attachment", stranded, STAGE_EXTRACT)?;
                sync(
                    c,
                    fx.m2,
                    &[part("2", "application/pdf", 100, None, true)],
                    300,
                );
                let ids: Vec<i64> = for_message(c, fx.m1)?.iter().map(|a| a.id).collect();
                set_done(c, ids[0], "t", None, 1)?;
                set_status(c, ids[1], AttachmentStatus::Failed)?;
                Ok(())
            })
            .unwrap();
        let counts = |acc: i64| fx.db.read(|c| counts_for_account(c, acc)).unwrap();
        // total: done, failed and queued pending ones; too large ones are counted apart
        assert_eq!(
            counts(fx.a1),
            AttachmentCounts {
                total: 3,
                done: 1,
                failed: 1,
                skipped_size: 1
            }
        );
        assert_eq!(
            counts(fx.a2),
            AttachmentCounts {
                total: 1,
                done: 0,
                failed: 0,
                skipped_size: 0
            }
        );
        assert_eq!(counts(999), AttachmentCounts::default());
        assert_eq!(
            fx.db.read(counts_total).unwrap(),
            AttachmentCounts {
                total: 4,
                done: 1,
                failed: 1,
                skipped_size: 1
            }
        );
    }

    #[test]
    fn count_queries_use_the_status_indexes_and_do_not_scan() {
        let fx = setup();
        let (total, account) = fx
            .db
            .read(|c| {
                Ok((
                    crate::db::testutil::plan(c, COUNTS_TOTAL_SQL, []),
                    crate::db::testutil::plan(c, COUNTS_ACCOUNT_SQL, [fx.a1]),
                ))
            })
            .unwrap();
        // The older single-column index covers the total query equally well.
        let text = account.join(
            "
",
        );
        assert!(text.contains("message_locations_message_folder"), "{text}");
        for plan in [&total, &account] {
            let text = plan.join(
                "
",
            );
            assert!(text.contains("attachments_state"), "{text}");
            assert!(
                !plan.iter().any(|l| l.starts_with("SCAN")),
                "full scan in:
{text}"
            );
        }
    }
}
