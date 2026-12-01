//! Read-only status queries for the UI.

use rusqlite::Connection;
use serde::Serialize;

use crate::db::accounts::{self, SyncState};
use crate::db::attachments;
use crate::db::queue::{MAX_ATTEMPTS, STAGE_TEXT};
use crate::i18n::message::UiMessage;
use crate::Result;

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct AccountStatus {
    pub account_id: i64,
    pub address: String,
    pub sync_state: SyncState,
    pub last_sync_at: Option<i64>,
    /// The stored error text of the account; plain texts from before codes read as legacy texts.
    pub last_error: Option<UiMessage>,
    /// Sum of `folders.total` of the account's synced folders (not junk, not trash).
    pub total_messages: u32,
    /// Number of `message_locations` in the account's folders.
    pub headers_synced: u32,
    /// Locations whose message has its text, or has no queue entry for the text stage.
    pub text_synced: u32,
    /// Locations whose message's text-stage entry ran out of attempts.
    pub text_failed: u32,
    /// Locations whose message has its cleaned text (index stage done).
    pub indexed: u32,
    /// Attachments of the account's mails whose text is or will be read (see
    /// `AttachmentCounts::total`).
    pub attachments_total: u32,
    pub attachments_done: u32,
    pub attachments_failed: u32,
    /// Attachments above the size limit of the background extraction.
    pub attachments_skipped_size: u32,
}

pub fn account_status(c: &Connection, account_id: i64) -> Result<AccountStatus> {
    let a = accounts::get(c, account_id)?;
    let total_messages = c.query_row(
        "SELECT COALESCE(SUM(total), 0) FROM folders
         WHERE account_id = ?1 AND (role IS NULL OR role NOT IN ('junk', 'trash'))
           AND skip_sync = 0",
        [account_id],
        |r| r.get(0),
    )?;
    // One pass over the account's locations. The queue join uses the unique index on
    // (object_type, object_id, stage). Synced, failed and pending are disjoint, so
    // text_synced + text_failed + pending == headers_synced.
    let (headers_synced, text_synced, text_failed, indexed): (u32, u32, u32, u32) = c.query_row(
        "SELECT COUNT(*),
                COALESCE(SUM(m.body_text IS NOT NULL OR q.id IS NULL), 0),
                COALESCE(SUM(m.body_text IS NULL AND q.attempts >= ?3), 0),
                COALESCE(SUM(m.clean_text IS NOT NULL), 0)
         FROM message_locations l
         JOIN folders f ON f.id = l.folder_id
         JOIN messages m ON m.id = l.message_id
         LEFT JOIN index_queue q
           ON q.object_type = 'message' AND q.object_id = l.message_id AND q.stage = ?2
         WHERE f.account_id = ?1",
        rusqlite::params![account_id, STAGE_TEXT, MAX_ATTEMPTS],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let att = attachments::counts_for_account(c, account_id)?;
    Ok(AccountStatus {
        account_id,
        address: a.address,
        sync_state: a.sync_state,
        last_sync_at: a.last_sync_at,
        last_error: a.last_error.as_deref().map(UiMessage::from_stored),
        total_messages,
        headers_synced,
        text_synced,
        text_failed,
        indexed,
        attachments_total: att.total,
        attachments_done: att.done,
        attachments_failed: att.failed,
        attachments_skipped_size: att.skipped_size,
    })
}

pub fn all_status(c: &Connection) -> Result<Vec<AccountStatus>> {
    accounts::list(c)?
        .into_iter()
        .map(|a| account_status(c, a.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{folders, messages, queue};
    use crate::Db;

    #[tokio::test]
    async fn status_counts() {
        let db = Db::open_in_memory().unwrap();
        let (acc, f) = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                folders::set_state(c, f, 1, None, 5)?;
                // Junk and trash mails are never synced, so they do not count.
                for (path, role) in [
                    ("Trash", folders::FolderRole::Trash),
                    ("Junk", folders::FolderRole::Junk),
                ] {
                    let id = folders::upsert(c, acc, path, Some(role))?;
                    folders::set_state(c, id, 1, None, 40)?;
                }
                // Neither are the mails of a skipped view (Gmail's Important/Starred).
                let view = folders::upsert_full(c, acc, "[Gmail]/Wichtig", None, false, true)?;
                folders::set_state(c, view, 1, None, 30)?;
                Ok((acc, f))
            })
            .unwrap();
        db.write(|c| {
            let m1 = add_msg(c, "k1", 10, f, 1);
            let m2 = add_msg(c, "k2", 20, f, 2);
            let m3 = add_msg(c, "k3", 30, f, 3);
            messages::set_body_text(c, m1, "eins")?;
            messages::set_body_text(c, m2, "zwei")?;
            queue::enqueue(c, "message", m3, STAGE_TEXT)
        })
        .unwrap();
        let s = db.read(|c| account_status(c, acc)).unwrap();
        assert_eq!(s.account_id, acc);
        assert_eq!(s.address, "a@x.de");
        assert_eq!(s.sync_state, SyncState::Idle);
        assert_eq!(
            (
                s.total_messages,
                s.headers_synced,
                s.text_synced,
                s.text_failed
            ),
            (5, 3, 2, 0)
        );
    }

    #[test]
    fn attachment_counts_are_per_account() {
        use crate::db::attachments::{self, set_done, set_status, AttachmentStatus};
        use crate::mail::model::PartInfo;
        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let b = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let fa = folders::upsert(c, a, "INBOX", None)?;
                let fb = folders::upsert(c, b, "INBOX", None)?;
                let ma = add_msg(c, "k1", 10, fa, 1);
                let mb = add_msg(c, "k2", 20, fb, 1);
                let part = |p: &str, mime: &str| PartInfo {
                    part: p.into(),
                    mime_type: mime.into(),
                    charset: None,
                    encoding: None,
                    size: 100,
                    filename: Some(format!("f{p}")),
                    is_attachment: true,
                    disposition: None,
                };
                let all = |m: &str, _: Option<&str>| m != "image/png";
                attachments::sync_for_message(
                    c,
                    ma,
                    &[
                        part("2", "application/pdf"),
                        part("3", "application/pdf"),
                        part("4", "image/png"),
                    ],
                    Some(10),
                    25_000_000,
                    all,
                )?;
                attachments::sync_for_message(
                    c,
                    mb,
                    &[part("2", "application/pdf")],
                    Some(20),
                    25_000_000,
                    all,
                )?;
                // too large for the background stage: counted apart, not in the total
                attachments::sync_for_message(
                    c,
                    mb,
                    &[part("3", "application/pdf")],
                    Some(20),
                    10,
                    all,
                )?;
                let ids: Vec<i64> = attachments::for_message(c, ma)?
                    .iter()
                    .map(|x| x.id)
                    .collect();
                set_done(c, ids[0], "t", None, 1)?;
                set_status(c, ids[1], AttachmentStatus::Failed)?;
                Ok((a, b))
            })
            .unwrap();
        let sa = db.read(|c| account_status(c, a)).unwrap();
        assert_eq!(
            (
                sa.attachments_total,
                sa.attachments_done,
                sa.attachments_failed
            ),
            (2, 1, 1)
        );
        assert_eq!(sa.attachments_skipped_size, 0);
        let sb = db.read(|c| account_status(c, b)).unwrap();
        assert_eq!(
            (
                sb.attachments_total,
                sb.attachments_done,
                sb.attachments_failed,
                sb.attachments_skipped_size
            ),
            (1, 0, 0, 1)
        );
    }

    #[test]
    fn mail_without_text_parts_counts_as_synced_and_failed_entries_do_not() {
        let db = Db::open_in_memory().unwrap();
        let (acc, other) = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let other = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                let g = folders::upsert(c, other, "INBOX", None)?;
                let no_text = add_msg(c, "k1", 10, f, 1); // no entry, no body: done
                let failed = add_msg(c, "k2", 20, f, 2);
                let foreign = add_msg(c, "k3", 30, g, 1);
                let _ = no_text;
                for id in [failed, foreign] {
                    queue::enqueue(c, "message", id, STAGE_TEXT)?;
                    for _ in 0..MAX_ATTEMPTS {
                        queue::fail(c, "message", id, STAGE_TEXT, "x", 0)?;
                    }
                }
                Ok((acc, other))
            })
            .unwrap();
        let s = db.read(|c| account_status(c, acc)).unwrap();
        assert_eq!((s.headers_synced, s.text_synced, s.text_failed), (2, 1, 1));
        let all = db.read(all_status).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].account_id, other);
        assert_eq!(all[1].text_failed, 1);
    }

    #[test]
    fn counts_are_per_location_and_add_up_over_two_folders() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                let g = folders::upsert(c, acc, "Archive", None)?;
                // Text stored, in both folders.
                let done = add_msg(c, "done", 10, f, 1);
                messages::upsert_location(c, done, g, 1, &[], &[])?;
                messages::set_body_text(c, done, "x")?;
                // Out of attempts, in both folders.
                let failed = add_msg(c, "failed", 20, f, 2);
                messages::upsert_location(c, failed, g, 2, &[], &[])?;
                queue::enqueue(c, "message", failed, STAGE_TEXT)?;
                for _ in 0..MAX_ATTEMPTS {
                    queue::fail(c, "message", failed, STAGE_TEXT, "x", 0)?;
                }
                // Still pending (one failure so far), in one folder.
                let pending = add_msg(c, "pending", 30, g, 3);
                queue::enqueue(c, "message", pending, STAGE_TEXT)?;
                queue::fail(c, "message", pending, STAGE_TEXT, "x", 0)?;
                // No text parts: never queued, counts as synced.
                add_msg(c, "notext", 40, f, 4);
                Ok(acc)
            })
            .unwrap();
        let s = db.read(|c| account_status(c, acc)).unwrap();
        assert_eq!((s.headers_synced, s.text_synced, s.text_failed), (6, 3, 2));
        let pending = s.headers_synced - s.text_synced - s.text_failed;
        assert_eq!(pending, 1);
    }

    #[test]
    fn indexed_counts_locations_with_clean_text() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let other = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let f = folders::upsert(c, acc, "INBOX", None)?;
                let g = folders::upsert(c, acc, "Archive", None)?;
                let h = folders::upsert(c, other, "INBOX", None)?;
                // indexed, in two folders of the account and one foreign folder
                let done = add_msg(c, "done", 10, f, 1);
                messages::upsert_location(c, done, g, 1, &[], &[])?;
                messages::upsert_location(c, done, h, 1, &[], &[])?;
                messages::set_clean(c, done, "x", None)?;
                // empty clean text still counts as indexed
                let empty = add_msg(c, "empty", 20, f, 2);
                messages::set_clean(c, empty, "", None)?;
                // text there, not yet indexed
                let waiting = add_msg(c, "waiting", 30, f, 3);
                messages::set_body_text(c, waiting, "y")?;
                Ok(acc)
            })
            .unwrap();
        let s = db.read(|c| account_status(c, acc)).unwrap();
        assert_eq!((s.headers_synced, s.indexed), (4, 3));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["indexed"], 3);
    }

    #[test]
    fn empty_account_counts_zero() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        let s = db.read(|c| account_status(c, acc)).unwrap();
        assert_eq!(
            (
                s.total_messages,
                s.headers_synced,
                s.text_synced,
                s.text_failed
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn sync_state_serializes_snake_case() {
        let json = |s| serde_json::to_string(&s).unwrap();
        assert_eq!(json(SyncState::Idle), "\"idle\"");
        assert_eq!(json(SyncState::Syncing), "\"syncing\"");
        assert_eq!(json(SyncState::Error), "\"error\"");
        assert_eq!(json(SyncState::AuthFailed), "\"auth_failed\"");
    }
}
