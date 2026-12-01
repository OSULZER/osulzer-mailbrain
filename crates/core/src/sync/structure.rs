//! Backfill of attachment metadata for mails synced before schema 6.
//!
//! Walks a folder's local UIDs upwards from `folders.structure_from` in `HEADER_BATCH`
//! windows. Only `BODYSTRUCTURE` is fetched again (`fetch_headers`), never any text.

use tokio_util::sync::CancellationToken;

use super::engine::{with_db, HEADER_BATCH};
use super::source::{MailSource, SyncError};
use crate::attachments::extract::is_eligible;
use crate::db::attachments::sync_for_message;
use crate::db::{folders, messages, settings};
use crate::index::service::refresh_body_context;
use crate::Db;

/// Stores the attachment rows of the folder's already synced mails. Mails that gain rows get
/// the filenames in their body chunks' context, updated in place (no re-index, no
/// re-embedding). The position is
/// persisted per window, so an interrupted walk resumes; `structure_from` is NULL when done.
/// The folder must be selected on `source`.
pub(super) async fn backfill_structure<S: MailSource>(
    source: &mut S,
    db: &Db,
    folder_id: i64,
    cancel: &CancellationToken,
    on_progress: &(dyn Fn() + Send + Sync),
) -> Result<(), SyncError> {
    let Some(mut from) = with_db(db, move |db| {
        db.read(|c| folders::structure_from(c, folder_id))
    })
    .await?
    else {
        return Ok(());
    };
    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        // Skip stretches without local mails; no local mail left means done.
        let Some(lo) = with_db(db, move |db| {
            db.read(|c| folders::next_uid_from(c, folder_id, from))
        })
        .await?
        else {
            break;
        };
        let hi = lo.saturating_add(HEADER_BATCH - 1);
        let headers = source.fetch_headers(lo, hi).await?;
        with_db(db, move |db| {
            db.write(|tx| {
                let max_bytes = settings::attachment_max_bytes(tx)?;
                for h in &headers {
                    let Some(id) = messages::message_at(tx, folder_id, h.uid)? else {
                        continue;
                    };
                    let added = sync_for_message(tx, id, &h.parts, h.date, max_bytes, is_eligible)?;
                    if added > 0 {
                        refresh_body_context(tx, id)?;
                    }
                }
                folders::set_structure_from(tx, folder_id, hi.checked_add(1))
            })
        })
        .await?;
        on_progress();
        match hi.checked_add(1) {
            Some(next) => from = next,
            None => break,
        }
    }
    with_db(db, move |db| {
        db.write(|tx| folders::set_structure_from(tx, folder_id, None))
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::db::accounts;
    use crate::db::folders::FolderRole;
    use crate::db::testutil::new_account;
    use crate::mail::model::PartInfo;
    use crate::sync::engine::SyncEngine;
    use crate::sync::testing::{text_part, FakeFolder, FakeSource};

    fn setup(src: &FakeSource) -> (Db, SyncEngine<FakeSource>) {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        (db.clone(), SyncEngine::new(db, src.clone(), acc))
    }

    fn inbox(uids: impl IntoIterator<Item = u32>) -> FakeFolder {
        FakeFolder {
            role: Some(FolderRole::Inbox),
            ..FakeFolder::new(uids)
        }
    }

    fn attach(src: &FakeSource, folder: &str, uid: u32, mime: &str, name: &str) {
        let mut st = src.state();
        let m = st
            .folders
            .get_mut(folder)
            .unwrap()
            .mails
            .get_mut(&uid)
            .unwrap();
        m.parts.push(PartInfo {
            part: "2".into(),
            mime_type: mime.into(),
            encoding: Some("base64".into()),
            filename: Some(name.into()),
            is_attachment: true,
            disposition: None,
            ..text_part("2")
        });
    }

    async fn cycle(e: &mut SyncEngine<FakeSource>) {
        e.run_cycle(&CancellationToken::new(), &|| {})
            .await
            .unwrap();
    }

    fn count(db: &Db, sql: &str) -> i64 {
        db.read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .unwrap()
    }

    const ROWS: &str = "SELECT COUNT(*) FROM attachments";
    const EXTRACT_Q: &str = "SELECT COUNT(*) FROM index_queue WHERE stage = 'extract'";
    const INDEX_Q: &str = "SELECT COUNT(*) FROM index_queue WHERE stage = 'index'";

    #[tokio::test]
    async fn pdf_is_stored_pending_and_queued_for_extract() {
        let src = FakeSource::with(vec![("INBOX", inbox([1]))]);
        attach(&src, "INBOX", 1, "application/pdf", "rechnung.pdf");
        let (db, mut e) = setup(&src);
        cycle(&mut e).await;
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM attachments WHERE status = 'pending'"
            ),
            1
        );
        assert_eq!(count(&db, EXTRACT_Q), 1);
    }

    #[tokio::test]
    async fn png_is_stored_skipped_type_without_queue_entry() {
        let src = FakeSource::with(vec![("INBOX", inbox([1]))]);
        attach(&src, "INBOX", 1, "image/png", "logo.png");
        let (db, mut e) = setup(&src);
        cycle(&mut e).await;
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM attachments WHERE status = 'skipped_type'"
            ),
            1
        );
        assert_eq!(count(&db, EXTRACT_Q), 0);
    }

    #[tokio::test]
    async fn same_mail_in_two_folders_gives_one_set_of_rows() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Archiv", FakeFolder::new([7])),
        ]);
        for (f, uid) in [("INBOX", 1), ("Archiv", 7)] {
            let mut st = src.state();
            let m = st.folders.get_mut(f).unwrap().mails.get_mut(&uid).unwrap();
            m.message_id = "<same@x>".into();
            m.date = 100;
        }
        attach(&src, "INBOX", 1, "application/pdf", "a.pdf");
        attach(&src, "Archiv", 7, "application/pdf", "a.pdf");
        let (db, mut e) = setup(&src);
        cycle(&mut e).await;
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 2);
        assert_eq!(count(&db, ROWS), 1);
    }

    /// Mails 1..=n synced with attachments on the odd UIDs, then reset to the pre-schema-6
    /// state: no rows, nothing queued, folder marked for the backfill.
    async fn legacy(n: u32) -> (FakeSource, Db, SyncEngine<FakeSource>, i64) {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=n))]);
        for uid in (1..=n).step_by(2) {
            attach(
                &src,
                "INBOX",
                uid,
                "application/pdf",
                &format!("f{uid}.pdf"),
            );
        }
        let (db, mut e) = setup(&src);
        cycle(&mut e).await;
        let folder: i64 = count(&db, "SELECT id FROM folders WHERE path = 'INBOX'");
        db.write(|c| {
            c.execute_batch("DELETE FROM attachments; DELETE FROM index_queue;")?;
            folders::set_structure_from(c, folder, Some(1))
        })
        .unwrap();
        (src, db, e, folder)
    }

    #[tokio::test]
    async fn backfill_stores_rows_without_reindexing_and_refetches_no_text() {
        let (src, db, mut e, folder) = legacy(4).await;
        let parts_before = src.calls("fetch_parts").len();
        cycle(&mut e).await;
        assert_eq!(count(&db, ROWS), 2);
        assert_eq!(count(&db, INDEX_Q), 0); // contexts are updated in place
        assert_eq!(count(&db, EXTRACT_Q), 2);
        assert_eq!(src.calls("fetch_parts").len(), parts_before);
        assert_eq!(
            db.read(|c| folders::structure_from(c, folder)).unwrap(),
            None
        );
        // done: a further cycle walks nothing and queues nothing
        let headers = src.calls("fetch_headers").len();
        cycle(&mut e).await;
        assert_eq!(src.calls("fetch_headers").len(), headers);
    }

    #[tokio::test]
    async fn backfill_updates_the_body_context_in_place_without_reindexing() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        attach(&src, "INBOX", 1, "application/pdf", "steuerbescheid.pdf");
        let (db, mut e) = setup(&src);
        cycle(&mut e).await;
        let folder: i64 = count(&db, "SELECT id FROM folders WHERE path = 'INBOX'");
        // Indexed before schema 6: body chunks without filenames, nothing queued.
        db.write(|c| {
            c.execute_batch("DELETE FROM attachments")?;
            Ok(())
        })
        .unwrap();
        crate::index::service::run_index_stage(&db, i64::MAX).unwrap();
        db.write(|c| {
            c.execute_batch("DELETE FROM index_queue; DELETE FROM vector_tombstones;")?;
            folders::set_structure_from(c, folder, Some(1))
        })
        .unwrap();
        let ids = |db: &Db| -> Vec<(i64, String)> {
            db.read(|c| {
                Ok(c.prepare("SELECT id, context FROM chunks ORDER BY id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?)
            })
            .unwrap()
        };
        let before = ids(&db);
        assert_eq!(before.len(), 2);
        assert!(before.iter().all(|(_, ctx)| !ctx.contains("Anhänge")));
        let fts = "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH 'steuerbescheid'";
        assert_eq!(count(&db, fts), 0);

        cycle(&mut e).await;
        let after = ids(&db);
        // same chunk ids, the mail with the attachment lists it, the other is unchanged
        assert_eq!(
            after.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            before.iter().map(|(id, _)| *id).collect::<Vec<_>>()
        );
        let listed: Vec<&String> = after
            .iter()
            .map(|(_, ctx)| ctx)
            .filter(|ctx| ctx.ends_with(" | Anhänge: steuerbescheid.pdf"))
            .collect();
        assert_eq!(listed.len(), 1, "{after:?}");
        assert!(listed[0].starts_with("Betreff: Betreff 1"), "{after:?}");
        assert_eq!(before.iter().filter(|b| after.contains(b)).count(), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM vector_tombstones"), 0);
        assert_eq!(count(&db, fts), 1);
        assert_eq!(count(&db, INDEX_Q), 0);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue WHERE stage = 'embed'"
            ),
            0
        );
    }

    #[tokio::test]
    async fn interrupted_backfill_resumes_at_the_stored_uid() {
        let (src, db, mut e, folder) = legacy(450).await;
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let n = AtomicUsize::new(0);
        let progress = move || {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                token.cancel();
            }
        };
        e.run_cycle(&cancel, &progress).await.unwrap();
        assert_eq!(
            db.read(|c| folders::structure_from(c, folder)).unwrap(),
            Some(201)
        );
        assert_eq!(count(&db, ROWS), 100); // odd UIDs 1..=199
        let before = src.calls("fetch_headers").len();
        cycle(&mut e).await;
        let calls = src.calls("fetch_headers");
        assert_eq!(calls[before], "fetch_headers:201..=400");
        assert_eq!(count(&db, ROWS), 225);
        assert_eq!(
            db.read(|c| folders::structure_from(c, folder)).unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn new_folder_does_no_backfill_walk() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await;
        assert_eq!(src.calls("fetch_headers").len(), 1);
    }
}
