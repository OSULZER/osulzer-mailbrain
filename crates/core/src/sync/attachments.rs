//! Attachment stage of the sync cycle: downloads queued attachments one at a time, extracts
//! their text and chunks it for the embed stage. Runs after the text stage, newest mail first.
//!
//! Attachments are untrusted: a panic, a timeout or a parse error is charged to that
//! attachment only (fixed queue error, never content); the stage and the cycle continue.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::engine::{with_db, CycleReport, FolderCursor, SyncEngine};
use super::source::{MailSource, SyncError};
use crate::attachments::extract::{kind_of, DocKind};
use crate::attachments::run::{self, store_text, Read};
use crate::db::attachments::{self, estimated_size, Attachment, AttachmentStatus};
use crate::db::messages::{self, FetchTarget};
use crate::db::queue::{self, STAGE_EXTRACT};
use crate::db::settings;
use crate::util::unix_now;

pub(crate) use crate::attachments::run::Extractor;

pub use crate::attachments::run::EXTRACT_TIMEOUT;

/// Time the stage may take per cycle; the per-cycle overhead (flag reconcile, orphan
/// cleanup) then stays small against the backlog it works off.
pub const ATTACH_TIME_BUDGET: Duration = Duration::from_secs(180);
/// Attachments handled (stored or charged) per cycle at most.
pub const ATTACH_COUNT_CAP: u32 = 1000;
/// Estimated decoded bytes downloaded per cycle.
pub const ATTACH_BYTE_BUDGET: u64 = 250 * 1024 * 1024;
/// Due attachments read from the queue at a time.
const ATTACH_PAGE: u32 = 50;

type Progress<'a> = &'a (dyn Fn() + Send + Sync);

/// Per-cycle state of the attachment stage.
#[derive(Default)]
struct AttachStage {
    folders: FolderCursor,
    /// Attachments left queued this cycle (folder skipped, mail vanished).
    skipped: HashSet<i64>,
    /// Attachments stored or charged this cycle.
    handled: u32,
    /// Estimated decoded bytes downloaded this cycle.
    bytes: u64,
}

impl AttachStage {
    /// Count cap or time budget used up. At least one attachment is handled per cycle.
    fn exhausted(&self, started: Instant, time_budget: Duration) -> bool {
        self.handled >= ATTACH_COUNT_CAP || (self.handled > 0 && started.elapsed() >= time_budget)
    }
}

enum Step {
    Next,
    /// The budget does not cover this attachment: it stays due for the next cycle.
    OutOfBudget,
}

impl<S: MailSource> SyncEngine<S> {
    /// The attachment stage: until `ATTACH_TIME_BUDGET` (injectable), `ATTACH_COUNT_CAP`
    /// attachments or `ATTACH_BYTE_BUDGET` estimated bytes are used up, then `more_pending`
    /// if due entries remain.
    pub(super) async fn extract_attachments(
        &mut self,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        let mut stage = AttachStage::default();
        let started = Instant::now();
        loop {
            let page = self.due_attachments(&stage, ATTACH_PAGE).await?;
            if page.is_empty() {
                return Ok(());
            }
            for id in page {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                // Too many extraction threads hang: extract nothing more until the app
                // restarts. Entries stay due and uncharged; no immediate next cycle.
                if run::extraction_paused(self.max_hung) {
                    return Ok(());
                }
                let step = if stage.exhausted(started, self.attach_time_budget) {
                    Step::OutOfBudget
                } else {
                    self.extract_one(id, &mut stage, report).await?
                };
                if let Step::OutOfBudget = step {
                    // Let the next cycle run first, so new mail is not stuck behind a backlog.
                    report.more_pending = !self.due_attachments(&stage, 1).await?.is_empty();
                    return Ok(());
                }
                on_progress();
            }
        }
    }

    /// Up to `limit` due attachments, newest mail first, without those skipped this cycle.
    async fn due_attachments(
        &self,
        stage: &AttachStage,
        limit: u32,
    ) -> Result<Vec<i64>, SyncError> {
        let account_id = self.account_id;
        // Skipped entries stay queued, so ask for that many more and ignore them.
        let limit = limit.saturating_add(stage.skipped.len() as u32);
        let ids = with_db(&self.db, move |db| {
            db.read(|c| queue::next_attachments(c, account_id, unix_now(), limit))
        })
        .await?;
        Ok(ids
            .into_iter()
            .filter(|id| !stage.skipped.contains(id))
            .collect())
    }

    async fn extract_one(
        &mut self,
        id: i64,
        stage: &mut AttachStage,
        report: &mut CycleReport,
    ) -> Result<Step, SyncError> {
        let account_id = self.account_id;
        let job = with_db(&self.db, move |db| {
            db.read(|c| {
                let Some(att) = attachments::get(c, id)? else {
                    return Ok(None);
                };
                let target = messages::fetch_target(c, att.message_id, account_id)?;
                Ok(Some((att, target, settings::attachment_max_bytes(c)?)))
            })
        })
        .await?;
        let Some((att, Some(target), max_bytes)) = job else {
            // Gone, or no location left in this account: nothing to fetch.
            self.finish(id, None).await?;
            return Ok(Step::Next);
        };
        if att.status != AttachmentStatus::Pending {
            // Handled meanwhile (e.g. read on demand).
            self.finish(id, None).await?;
            return Ok(Step::Next);
        }
        // Type and limit again: the limit may have been lowered since the attachment was queued.
        let Some(kind) = kind_of(&att.mime_type, att.filename.as_deref()) else {
            self.finish(id, Some(AttachmentStatus::SkippedType)).await?;
            return Ok(Step::Next);
        };
        let estimate = estimated_size(att.size, att.encoding.as_deref());
        if estimate > max_bytes {
            self.finish(id, Some(AttachmentStatus::SkippedSize)).await?;
            return Ok(Step::Next);
        }
        if stage.bytes.saturating_add(estimate) > ATTACH_BYTE_BUDGET {
            return Ok(Step::OutOfBudget);
        }
        let raw = match self.download(&att, &target, stage).await {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                stage.skipped.insert(id);
                return Ok(Step::Next);
            }
            Err(SyncError::Protocol(_)) => {
                stage.folders.reset();
                self.charge(id, stage, report).await?;
                return Ok(Step::Next);
            }
            Err(e) => return Err(e),
        };
        stage.bytes += estimate;
        match self.read_text(&att, kind, raw).await? {
            Read::Text(text, hash) => {
                self.store(&att, text, hash).await?;
                stage.handled += 1;
                report.attachments_extracted += 1;
            }
            Read::Unreadable => self.charge(id, stage, report).await?,
            Read::Charged => {
                stage.handled += 1;
                report.attachment_failures += 1;
            }
            Read::Hung => self.fail_final(id, stage, report).await?,
        }
        Ok(Step::Next)
    }

    /// The part's raw bytes; `None` when the folder is skipped this cycle or the mail vanished
    /// since the folder stage (the next reconcile removes or re-points its location).
    async fn download(
        &mut self,
        att: &Attachment,
        target: &FetchTarget,
        stage: &mut AttachStage,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        if !stage
            .folders
            .select(
                &mut self.source,
                &self.db,
                target.folder_id,
                &target.folder_path,
            )
            .await?
        {
            return Ok(None);
        }
        self.source
            .fetch_part_full(target.uid, &att.part, att.size)
            .await
    }

    /// Decodes the bytes, then reuses the text of a `done` attachment with the same hash or
    /// extracts it.
    async fn read_text(
        &self,
        att: &Attachment,
        kind: DocKind,
        raw: Vec<u8>,
    ) -> Result<Read, SyncError> {
        let Some(bytes) = run::decode(att.encoding.clone(), raw).await else {
            return Ok(Read::Unreadable);
        };
        Ok(run::read_text(
            &self.db,
            self.extractor,
            self.extract_timeout,
            att,
            kind,
            bytes,
        )
        .await?)
    }

    /// Stores text and chunks, completes `extract` and queues `embed`, in one transaction.
    async fn store(&self, att: &Attachment, text: String, hash: String) -> Result<(), SyncError> {
        let att = att.clone();
        with_db(&self.db, move |db| {
            db.write(|tx| store_text(tx, &att, &text, &hash, unix_now()))
        })
        .await
    }

    /// Completes the extract entry, optionally with a final status.
    async fn finish(&self, id: i64, status: Option<AttachmentStatus>) -> Result<(), SyncError> {
        with_db(&self.db, move |db| {
            db.write(|tx| {
                if let Some(s) = status {
                    attachments::set_status(tx, id, s)?;
                }
                queue::complete(tx, "attachment", id, STAGE_EXTRACT)
            })
        })
        .await
    }

    /// A hung extraction is final: the attachment is `failed` at once and leaves the queue
    /// (the same bytes would hang again).
    async fn fail_final(
        &self,
        id: i64,
        stage: &mut AttachStage,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        self.finish(id, Some(AttachmentStatus::Failed)).await?;
        stage.handled += 1;
        report.attachment_failures += 1;
        Ok(())
    }

    /// Charges one failed attempt; the last one marks the attachment `failed`.
    async fn charge(
        &self,
        id: i64,
        stage: &mut AttachStage,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        with_db(&self.db, move |db| {
            db.write(|tx| run::charge(tx, id, unix_now()))
        })
        .await?;
        stage.handled += 1;
        report.attachment_failures += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use rusqlite::OptionalExtension;

    use super::*;
    use crate::attachments::extract::{extract_text, ExtractError};
    use crate::db::attachments::{self, AttachmentStatus};
    use crate::db::folders::FolderRole;
    use crate::db::queue::{self, MAX_ATTEMPTS};
    use crate::db::testutil::new_account;
    use crate::db::{accounts, chunks, settings};
    use crate::index::embed::{FakeProvider, SharedEmbedder};
    use crate::index::service::run_embed_stage;
    use crate::index::vectors::{MemoryStore, VectorStore};
    use crate::mail::model::PartInfo;
    use crate::sync::engine::TEXT_BUDGET;
    use crate::sync::testing::{text_part, FakeFolder, FakeSource};
    use crate::Db;
    use std::time::Duration;

    fn setup(src: &FakeSource) -> (Db, i64, SyncEngine<FakeSource>) {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        (db.clone(), acc, SyncEngine::new(db, src.clone(), acc))
    }

    fn inbox(uids: impl IntoIterator<Item = u32>) -> FakeFolder {
        FakeFolder {
            role: Some(FolderRole::Inbox),
            ..FakeFolder::new(uids)
        }
    }

    /// Adds a text attachment (part `part`, file `name`) to mail `uid` of INBOX. Without a
    /// body the server answers the part fetch without data, like for a vanished mail.
    fn attach(src: &FakeSource, uid: u32, part: &str, name: &str, body: Option<&[u8]>, size: u32) {
        let mut st = src.state();
        let m = st
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&uid)
            .unwrap();
        m.parts.push(PartInfo {
            filename: Some(name.into()),
            is_attachment: true,
            disposition: None,
            size,
            ..text_part(part)
        });
        if let Some(b) = body {
            m.bodies.insert(part.into(), b.to_vec());
        }
    }

    fn attach_text(src: &FakeSource, uid: u32, part: &str, name: &str, body: &str) {
        attach(
            src,
            uid,
            part,
            name,
            Some(body.as_bytes()),
            body.len() as u32,
        );
    }

    async fn cycle(e: &mut SyncEngine<FakeSource>) -> CycleReport {
        e.run_cycle(&CancellationToken::new(), &|| {})
            .await
            .unwrap()
    }

    fn all(db: &Db) -> Vec<attachments::Attachment> {
        db.read(|c| {
            let ids: Vec<i64> = c
                .prepare("SELECT id FROM attachments ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            ids.into_iter()
                .map(|id| Ok(attachments::get(c, id)?.unwrap()))
                .collect()
        })
        .unwrap()
    }

    /// `(attempts, last_error)` of the attachment's extract entry, if any.
    fn entry(db: &Db, id: i64) -> Option<(u32, Option<String>)> {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT attempts, last_error FROM index_queue
                 WHERE object_type = 'attachment' AND object_id = ?1 AND stage = 'extract'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })
        .unwrap()
    }

    /// Makes every queue entry due again (skips the backoff).
    fn make_due(db: &Db) {
        db.write(|c| {
            c.execute("UPDATE index_queue SET next_attempt_at = 0", [])?;
            Ok(())
        })
        .unwrap();
    }

    #[tokio::test]
    async fn stored_text_and_chunks_are_embedded_with_the_parent_mails_metadata() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        // base64 of "Hallo Anhang"
        attach(&src, 1, "2", "notiz.txt", Some(b"SGFsbG8gQW5oYW5n\r\n"), 18);
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&1)
            .unwrap()
            .parts[1]
            .encoding = Some("base64".into());
        let (db, acc, mut e) = setup(&src);
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (1, 0));
        assert_eq!(src.calls("fetch_part_full"), vec!["fetch_part_full:1:2"]);
        let a = &all(&db)[0];
        assert_eq!(a.status, AttachmentStatus::Done);
        assert_eq!(a.text.as_deref(), Some("Hallo Anhang"));
        assert_eq!(a.content_hash.as_ref().map(String::len), Some(64));
        assert_eq!(entry(&db, a.id), None);
        let ch = db.read(|c| chunks::for_attachment(c, a.id)).unwrap();
        assert_eq!(ch.len(), 1);
        assert_eq!(ch[0].text, "Hallo Anhang");
        assert!(
            ch[0]
                .context
                .starts_with("Anhang: notiz.txt | Betreff: Betreff 1"),
            "{}",
            ch[0].context
        );
        let prio: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT priority FROM index_queue
                     WHERE object_type = 'attachment' AND object_id = ?1 AND stage = 'embed'",
                    [a.id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(prio, 100);

        db.write(|c| {
            c.execute("UPDATE messages SET from_addr = 'eva@x.de'", [])?;
            Ok(())
        })
        .unwrap();
        let emb = SharedEmbedder::new(Arc::new(FakeProvider::new("fake-a")));
        let store = MemoryStore::default();
        assert_eq!(run_embed_stage(&db, &emb, &store, 1000).await.unwrap(), 1);
        let rows = store.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].chunk_id, ch[0].id);
        assert_eq!(
            (rows[0].account_id, rows[0].date, rows[0].sender.as_str()),
            (acc, 100, "eva@x.de")
        );
        assert_eq!(store.count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn context_without_filename_and_whitespace_is_collapsed_and_capped() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        attach_text(&src, 1, "2", "x", "eins");
        attach_text(
            &src,
            2,
            "2",
            &format!("a\n\tb {}.txt", "n".repeat(400)),
            "zwei",
        );
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&1)
            .unwrap()
            .parts[1]
            .filename = None;
        let (db, _, mut e) = setup(&src);
        // a part without filename is only an attachment by disposition; keep it one
        let r = cycle(&mut e).await;
        assert_eq!(r.attachments_extracted, 2);
        let ctx: Vec<String> = all(&db)
            .iter()
            .map(|a| {
                db.read(|c| chunks::for_attachment(c, a.id)).unwrap()[0]
                    .context
                    .clone()
            })
            .collect();
        let mut sorted = ctx.clone();
        sorted.sort();
        assert!(
            sorted[0].starts_with("Anhang: (ohne Name) | Betreff: Betreff 1"),
            "{sorted:?}"
        );
        assert!(sorted[1].starts_with("Anhang: a b nnn"), "{}", sorted[1]);
        assert_eq!(sorted[1].chars().count(), 300);
    }

    #[tokio::test]
    async fn stage_waits_for_the_text_backlog() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=TEXT_BUDGET + 1))]);
        attach_text(&src, 1, "2", "a.txt", "Inhalt");
        let (db, _, mut e) = setup(&src);
        let r = cycle(&mut e).await;
        assert!(r.more_pending);
        assert_eq!(r.attachments_extracted, 0);
        assert!(src.calls("fetch_part_full").is_empty());
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.more_pending), (1, false));
        assert_eq!(all(&db)[0].status, AttachmentStatus::Done);
    }

    /// Takes 40 ms per file.
    fn slow(kind: DocKind, b: &[u8], cs: Option<&str>) -> Result<String, ExtractError> {
        std::thread::sleep(Duration::from_millis(40));
        extract_text(kind, b, cs)
    }

    #[tokio::test]
    async fn time_budget_stops_the_stage_and_reports_more_pending() {
        let n = 60; // more than one queue page
        let src = FakeSource::with(vec![("INBOX", inbox(1..=n))]);
        for uid in 1..=n {
            attach_text(&src, uid, "2", "a.txt", &format!("Inhalt {uid}"));
        }
        let (db, _, mut e) = setup(&src);
        e.extractor = slow;
        e.attach_time_budget = Duration::from_millis(200);
        let r = cycle(&mut e).await;
        assert!(r.more_pending);
        let first = r.attachments_extracted;
        assert!((1..n).contains(&first), "{first}");
        // newest mail first: the oldest is left
        assert!(!src
            .calls("fetch_part_full")
            .contains(&"fetch_part_full:1:2".to_string()));
        // the rest follows in later cycles
        e.extractor = extract_text;
        e.attach_time_budget = ATTACH_TIME_BUDGET;
        let r = cycle(&mut e).await;
        assert_eq!(
            (r.attachments_extracted, r.more_pending),
            (n - first, false)
        );
        assert!(all(&db).iter().all(|a| a.status == AttachmentStatus::Done));
    }

    #[tokio::test]
    async fn paused_extraction_leaves_entries_due_and_uncharged() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach_text(&src, 1, "2", "a.txt", "Inhalt");
        let (db, _, mut e) = setup(&src);
        // as if MAX_HUNG_THREADS extraction threads hung
        e.max_hung = 0;
        let r = cycle(&mut e).await;
        assert_eq!(
            (
                r.attachments_extracted,
                r.attachment_failures,
                r.more_pending
            ),
            (0, 0, false)
        );
        assert!(src.calls("fetch_part_full").is_empty());
        let a = &all(&db)[0];
        assert_eq!(a.status, AttachmentStatus::Pending);
        assert_eq!(entry(&db, a.id), Some((0, None)));
        e.max_hung = crate::attachments::run::DEFAULT_MAX_HUNG;
        let r = cycle(&mut e).await;
        assert_eq!(r.attachments_extracted, 1);
    }

    #[tokio::test]
    async fn a_zero_time_budget_still_handles_one_attachment_per_cycle() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        attach_text(&src, 1, "2", "a.txt", "A");
        attach_text(&src, 2, "2", "b.txt", "B");
        let (_, _, mut e) = setup(&src);
        e.attach_time_budget = Duration::ZERO;
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.more_pending), (1, true));
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.more_pending), (1, false));
    }

    static DEDUPE_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn counting(kind: DocKind, b: &[u8], cs: Option<&str>) -> Result<String, ExtractError> {
        DEDUPE_CALLS.fetch_add(1, Ordering::SeqCst);
        extract_text(kind, b, cs)
    }

    #[tokio::test]
    async fn same_content_is_extracted_once() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        attach_text(&src, 1, "2", "a.txt", "Gleicher Inhalt");
        attach_text(&src, 2, "2", "b.txt", "Gleicher Inhalt");
        let (db, _, mut e) = setup(&src);
        e.extractor = counting;
        let r = cycle(&mut e).await;
        assert_eq!(r.attachments_extracted, 2);
        assert_eq!(DEDUPE_CALLS.load(Ordering::SeqCst), 1);
        let rows = all(&db);
        assert!(rows
            .iter()
            .all(|a| a.status == AttachmentStatus::Done
                && a.text.as_deref() == Some("Gleicher Inhalt")));
        assert_eq!(rows[0].content_hash, rows[1].content_hash);
        // both get their own chunks
        for a in &rows {
            assert_eq!(
                db.read(|c| chunks::for_attachment(c, a.id)).unwrap().len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn lowered_limit_skips_by_size_without_fetching() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        // 2 MB, no body yet: the first cycle leaves it queued
        attach(&src, 1, "2", "gross.txt", None, 2_000_000);
        let (db, _, mut e) = setup(&src);
        cycle(&mut e).await;
        let id = all(&db)[0].id;
        assert_eq!(all(&db)[0].status, AttachmentStatus::Pending);
        db.write(|c| settings::set_attachment_max_mb(c, 1)).unwrap();
        src.state().calls.clear();
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (0, 0));
        assert!(src.calls("fetch_part_full").is_empty());
        assert_eq!(all(&db)[0].status, AttachmentStatus::SkippedSize);
        assert_eq!(entry(&db, id), None);
    }

    #[tokio::test]
    async fn vanished_mail_stays_queued() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach(&src, 1, "2", "a.txt", None, 10);
        let (db, _, mut e) = setup(&src);
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (0, 0));
        assert!(!r.more_pending);
        let id = all(&db)[0].id;
        assert_eq!(all(&db)[0].status, AttachmentStatus::Pending);
        assert_eq!(entry(&db, id), Some((0, None)));
        // retried next cycle
        cycle(&mut e).await;
        assert_eq!(src.calls("fetch_part_full").len(), 2);
    }

    #[tokio::test]
    async fn type_no_longer_eligible_is_skipped_without_fetching() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach(&src, 1, "2", "a.txt", None, 10);
        let (db, _, mut e) = setup(&src);
        cycle(&mut e).await;
        db.write(|c| {
            c.execute(
                "UPDATE attachments SET mime_type = 'image/png', filename = 'a.png'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        src.state().calls.clear();
        cycle(&mut e).await;
        assert!(src.calls("fetch_part_full").is_empty());
        assert_eq!(all(&db)[0].status, AttachmentStatus::SkippedType);
    }

    static HOSTILE_CALLS: AtomicUsize = AtomicUsize::new(0);

    /// Panics on `PANIC…`, hangs (for a 50 ms timeout) on `LOOP…`, else extracts normally.
    fn hostile(kind: DocKind, b: &[u8], cs: Option<&str>) -> Result<String, ExtractError> {
        if b.starts_with(b"PANIC") {
            panic!("extractor bug");
        }
        if b.starts_with(b"LOOP") {
            HOSTILE_CALLS.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(3));
        }
        extract_text(kind, b, cs)
    }

    fn by_name<'a>(rows: &'a [attachments::Attachment], n: &str) -> &'a attachments::Attachment {
        rows.iter()
            .find(|a| a.filename.as_deref() == Some(n))
            .unwrap()
    }

    #[tokio::test]
    async fn panicking_extractor_is_charged_retried_and_failed_after_max_attempts() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        // newest first: the hostile one comes before the good one
        attach_text(&src, 2, "2", "panic.txt", "PANIC");
        attach_text(&src, 1, "2", "gut.txt", "Gut");
        let (db, _, mut e) = setup(&src);
        e.extractor = hostile;
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (1, 1));
        let rows = all(&db);
        assert_eq!(by_name(&rows, "gut.txt").status, AttachmentStatus::Done);
        let bad = by_name(&rows, "panic.txt").clone();
        assert_eq!(bad.status, AttachmentStatus::Pending);
        assert_eq!(
            entry(&db, bad.id),
            Some((1, Some("Anhang nicht lesbar".into())))
        );
        // after MAX_ATTEMPTS failures the attachment is `failed`
        for _ in 1..MAX_ATTEMPTS {
            make_due(&db);
            cycle(&mut e).await;
        }
        assert_eq!(
            by_name(&all(&db), "panic.txt").status,
            AttachmentStatus::Failed
        );
        assert_eq!(entry(&db, bad.id).unwrap().0, MAX_ATTEMPTS);
        // exhausted: not tried again
        make_due(&db);
        let r = cycle(&mut e).await;
        assert_eq!(r.attachment_failures, 0);
        let due = db
            .read(|c| queue::next_attachments(c, 1, i64::MAX, 10))
            .unwrap();
        assert!(due.is_empty());
    }

    #[tokio::test]
    async fn timeout_is_final_and_a_hung_hash_is_never_extracted_twice() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        // newest first: two copies of the hanging file, then a good one
        attach_text(&src, 3, "2", "loop1.txt", "LOOP same bytes");
        attach_text(&src, 2, "2", "loop2.txt", "LOOP same bytes");
        attach_text(&src, 1, "2", "gut.txt", "Gut");
        let (db, _, mut e) = setup(&src);
        e.extractor = hostile;
        e.extract_timeout = Duration::from_millis(50);
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (1, 2));
        // the second copy is failed without starting another extraction
        assert_eq!(HOSTILE_CALLS.load(Ordering::SeqCst), 1);
        let rows = all(&db);
        assert_eq!(by_name(&rows, "gut.txt").status, AttachmentStatus::Done);
        for n in ["loop1.txt", "loop2.txt"] {
            let a = by_name(&rows, n);
            // one attempt only: failed at once and not due again
            assert_eq!(a.status, AttachmentStatus::Failed, "{n}");
            assert_eq!(entry(&db, a.id), None, "{n}");
        }
        make_due(&db);
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (0, 0));
        assert_eq!(HOSTILE_CALLS.load(Ordering::SeqCst), 1);
    }

    /// Blocks long enough for the cycle to be dropped mid-extraction.
    fn blocker(_: DocKind, _: &[u8], _: Option<&str>) -> Result<String, ExtractError> {
        std::thread::sleep(Duration::from_millis(1500));
        Ok("spät".into())
    }

    #[tokio::test]
    async fn a_process_that_dies_during_extraction_is_charged_and_failed_after_max_attempts() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach_text(&src, 1, "2", "toedlich.txt", "KILLER unique bytes");
        let (db, _, mut e) = setup(&src);
        e.extractor = blocker;
        e.extract_timeout = Duration::from_secs(60);
        for run in 1..=MAX_ATTEMPTS {
            make_due(&db);
            // Dropping the cycle mid-extraction leaves the database as a crash would: the
            // extraction started, nothing completed.
            let r = tokio::time::timeout(Duration::from_millis(400), cycle(&mut e)).await;
            assert!(r.is_err(), "run {run} finished");
            let id = all(&db)[0].id;
            assert_eq!(entry(&db, id).map(|e| e.0), Some(run), "run {run}");
        }
        let a = &all(&db)[0];
        assert_eq!(a.status, AttachmentStatus::Failed);
        assert_eq!(
            entry(&db, a.id),
            Some((MAX_ATTEMPTS, Some("Anhang nicht lesbar".into())))
        );
        make_due(&db);
        let due = db
            .read(|c| queue::next_attachments(c, 1, i64::MAX, 10))
            .unwrap();
        assert!(due.is_empty());
    }

    fn sleeper(_: DocKind, _: &[u8], _: Option<&str>) -> Result<String, ExtractError> {
        std::thread::sleep(Duration::from_secs(5));
        Ok(String::new())
    }

    #[test]
    fn hung_extraction_does_not_delay_runtime_shutdown() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach_text(&src, 1, "2", "haengt.txt", "SLEEPER unique bytes");
        let (db, _, mut e) = setup(&src);
        e.extractor = sleeper;
        e.extract_timeout = Duration::from_millis(50);
        let r = rt.block_on(cycle(&mut e));
        assert_eq!(r.attachment_failures, 1);
        assert_eq!(all(&db)[0].status, AttachmentStatus::Failed);
        let start = std::time::Instant::now();
        drop(rt);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn empty_text_is_done_without_chunks_or_embed_entry() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach_text(&src, 1, "2", "leer.txt", "   ");
        let (db, _, mut e) = setup(&src);
        let r = cycle(&mut e).await;
        assert_eq!(r.attachments_extracted, 1);
        let a = &all(&db)[0];
        assert_eq!(
            (a.status, a.text.as_deref()),
            (AttachmentStatus::Done, Some(""))
        );
        assert!(db
            .read(|c| chunks::for_attachment(c, a.id))
            .unwrap()
            .is_empty());
        let embeds: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM index_queue
                     WHERE object_type = 'attachment' AND stage = 'embed'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(embeds, 0);
    }

    #[tokio::test]
    async fn progress_runs_after_the_embed_entry_is_written() {
        // The supervisor turns progress into a bump of the watch channel the IndexService
        // waits on: the embed entry must be visible when progress runs.
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1))]);
        attach_text(&src, 1, "2", "a.txt", "Inhalt");
        let (db, _, mut e) = setup(&src);
        let seen = std::sync::Mutex::new(0i64);
        let progress = || {
            let n: i64 = db
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM index_queue
                         WHERE object_type = 'attachment' AND stage = 'embed'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            let mut s = seen.lock().unwrap();
            *s = (*s).max(n);
        };
        e.run_cycle(&CancellationToken::new(), &progress)
            .await
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn protocol_error_on_the_part_fetch_is_charged() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=2))]);
        attach_text(&src, 2, "2", "a.txt", "A");
        attach_text(&src, 1, "2", "b.txt", "B");
        // every fetch for UID 2 fails (its text too)
        src.state().fail_parts_for_uid = Some(2);
        let (db, _, mut e) = setup(&src);
        let r = cycle(&mut e).await;
        assert_eq!((r.attachments_extracted, r.attachment_failures), (1, 1));
        let rows = all(&db);
        let a = rows
            .iter()
            .find(|a| a.filename.as_deref() == Some("a.txt"))
            .unwrap();
        assert_eq!(
            entry(&db, a.id),
            Some((1, Some("Anhang nicht lesbar".into())))
        );
    }
}
