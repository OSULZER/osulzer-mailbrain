//! One sync cycle for one account, written against `MailSource`.
//!
//! Newest mail first; raw mails are never stored, only the decoded text.

use std::collections::HashSet;
use std::time::Duration;

use rusqlite::Connection;
use tokio_util::sync::CancellationToken;

use super::attachments::{Extractor, ATTACH_TIME_BUDGET, EXTRACT_TIMEOUT};
use super::imap_map::resolve_roles;
use super::source::{MailSource, SyncError};
use super::structure::backfill_structure;
use crate::attachments::extract::{extract_text, is_eligible};
use crate::db::attachments::sync_for_message;
use crate::db::folders::{self, folder_syncs_mails, Folder, FolderRole};
use crate::db::messages::{self, FetchTarget, NewMessage};
use crate::db::queue::{self, STAGE_INDEX, STAGE_SPAM, STAGE_TEXT};
use crate::db::{settings, spam};
use crate::mail::model::{FolderState, PartInfo, RemoteFolder, RemoteHeader};
use crate::mail::parts::{
    bare_message_key, body_text, decode_part, is_bare, message_key, select_text_parts,
};
use crate::util::unix_now;
use crate::{Db, Error};

pub const HEADER_BATCH: u32 = 200;
pub const TEXT_BATCH: u32 = 25;
/// Queue ids read per query in the text stage.
pub const TEXT_PAGE: u32 = 2000;
/// Mails the text stage handles per cycle before it yields to the next cycle.
pub const TEXT_BUDGET: u32 = 1000;
/// UIDs per flag fetch (and transaction) in the reconcile step.
pub const FLAG_WINDOW: u32 = 5000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CycleReport {
    pub folders: u32,
    pub headers_fetched: u32,
    pub texts_fetched: u32,
    pub text_failures: u32,
    /// Folders skipped this cycle because the server rejected a command for them.
    pub folders_failed: u32,
    /// The text or attachment budget ran out while due queue entries remain: run the next
    /// cycle right away.
    pub more_pending: bool,
    pub attachments_extracted: u32,
    pub attachment_failures: u32,
}

/// Turns the raw bytes of a mail's text parts into its body text.
type Decoder = fn(&[(PartInfo, Vec<u8>)]) -> String;

/// Fixed queue error for a mail whose decoding panicked (the panic text may quote the mail).
const DECODE_FAILED: &str = "Text nicht dekodierbar";

fn decode_text(raw: &[(PartInfo, Vec<u8>)]) -> String {
    let decoded: Vec<(PartInfo, String)> = raw
        .iter()
        .map(|(p, bytes)| (p.clone(), decode_part(p, bytes)))
        .collect();
    body_text(&decoded)
}

pub struct SyncEngine<S: MailSource> {
    pub(super) db: Db,
    pub(super) source: S,
    pub(super) account_id: i64,
    decoder: Decoder,
    /// Text extraction of the attachment stage (a test hook).
    pub(super) extractor: Extractor,
    pub(super) extract_timeout: Duration,
    /// Time budget of the attachment stage per cycle (shorter in tests).
    pub(super) attach_time_budget: Duration,
    /// Hung extraction threads at which the attachment stage pauses (a test hook).
    pub(super) max_hung: usize,
}

/// Folder switching of the text and attachment stages: EXAMINE only when the folder changes,
/// and the stored UIDs are used only while the folder keeps its UIDVALIDITY.
#[derive(Default)]
pub(super) struct FolderCursor {
    /// Folder currently selected on the source.
    current: Option<String>,
    /// Folders skipped for the rest of the stage: their UIDVALIDITY changed since the folder
    /// stage, or the server rejected the EXAMINE.
    skipped: HashSet<i64>,
}

impl FolderCursor {
    /// Forgets the selected folder (after a failed command the selection is unknown).
    pub(super) fn reset(&mut self) {
        self.current = None;
    }

    /// Selects the folder on `source` unless it is selected already. `Ok(false)` when the
    /// folder is skipped this cycle (EXAMINE refused or UIDVALIDITY changed): not the mail's
    /// fault, its entry stays queued for the next cycle.
    pub(super) async fn select<S: MailSource>(
        &mut self,
        source: &mut S,
        db: &Db,
        folder_id: i64,
        path: &str,
    ) -> Result<bool, SyncError> {
        if self.skipped.contains(&folder_id) {
            return Ok(false);
        }
        if self.current.as_deref() == Some(path) {
            return Ok(true);
        }
        self.current = None;
        let state = match source.examine(path).await {
            Ok(state) => state,
            Err(SyncError::Protocol(_)) => {
                self.skipped.insert(folder_id);
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let stored = with_db(db, move |db| {
            db.read(|c| folders::uidvalidity(c, folder_id))
        })
        .await?;
        if stored != Some(state.uidvalidity) {
            // The stored UIDs are stale; the next cycle's folder stage rebuilds them.
            self.skipped.insert(folder_id);
            return Ok(false);
        }
        self.current = Some(path.to_string());
        Ok(true)
    }
}

/// Per-cycle state of the text stage.
#[derive(Default)]
struct TextStage {
    folders: FolderCursor,
    /// Messages left queued this cycle.
    skipped: HashSet<i64>,
}

/// A folder together with the UIDVALIDITY its UIDs belong to.
#[derive(Clone, Copy)]
struct FolderKey {
    id: i64,
    uidvalidity: u32,
}

type Progress<'a> = &'a (dyn Fn() + Send + Sync);

/// Runs blocking database work off the async executor.
pub(super) async fn with_db<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&Db) -> crate::Result<T> + Send + 'static,
) -> Result<T, SyncError> {
    db.off_thread(f)
        .await
        // Not a server problem: a failed database task aborts the cycle.
        .map_err(|_| SyncError::Core(crate::Error::Internal("database task failed".into())))?
        .map_err(SyncError::from)
}

/// Stores one batch of headers; queues the text stage where text is still missing. With
/// `spam_check`, a new mail that is neither read nor answered is also queued for the spam filter.
fn store_headers(
    c: &Connection,
    folder_id: i64,
    uidvalidity: u32,
    headers: &[RemoteHeader],
    now: i64,
    spam_check: bool,
) -> crate::Result<()> {
    // Read once per batch; the setting is decimal MB.
    let max_bytes = settings::attachment_max_bytes(c)?;
    for h in headers {
        let bare = is_bare(h);
        if bare && messages::message_at(c, folder_id, h.uid)?.is_some() {
            // Nothing identifies this mail: never re-point a stored location to it.
            continue;
        }
        let text_parts = select_text_parts(&h.parts);
        let new = NewMessage {
            message_key: if bare {
                bare_message_key(folder_id, uidvalidity, h.uid)
            } else {
                message_key(h)
            },
            message_id_header: h.message_id.clone(),
            from: h.from.clone(),
            to: h.to.clone(),
            cc: h.cc.clone(),
            subject: h.subject.clone(),
            date: h.date,
            in_reply_to: h.in_reply_to.clone(),
            references: h.references.clone(),
        };
        let (id, is_new) = messages::upsert_message(c, &new, now)?;
        if spam_check && is_new && !h.flags.iter().any(|f| f == "\\Seen" || f == "\\Answered") {
            queue::enqueue(c, "message", id, STAGE_SPAM)?;
        }
        messages::upsert_location(c, id, folder_id, h.uid, &h.flags, &text_parts)?;
        sync_for_message(c, id, &h.parts, h.date, max_bytes, is_eligible)?;
        if text_parts.is_empty() {
            if is_new {
                // Nothing to fetch: the mail goes straight to the index stage.
                queue::enqueue_prio(c, "message", id, STAGE_INDEX, h.date.unwrap_or(0))?;
            }
        } else if is_new || !messages::has_body(c, id)? {
            queue::enqueue(c, "message", id, STAGE_TEXT)?;
        }
    }
    Ok(())
}

/// Whether the flags of the folder's known mails must be fetched again: not when UIDVALIDITY,
/// HIGHESTMODSEQ and EXISTS are those of the last finished reconcile (a server without
/// CONDSTORE reports no HIGHESTMODSEQ and is reconciled every cycle).
fn reconcile_due(stored: &Folder, examined: &FolderState) -> bool {
    !(stored.uidvalidity == Some(examined.uidvalidity)
        && examined.highestmodseq.is_some()
        && stored.highestmodseq == examined.highestmodseq
        && stored.total == examined.exists)
}

impl<S: MailSource> SyncEngine<S> {
    pub fn new(db: Db, source: S, account_id: i64) -> Self {
        Self {
            db,
            source,
            account_id,
            decoder: decode_text,
            extractor: extract_text,
            extract_timeout: EXTRACT_TIMEOUT,
            attach_time_budget: ATTACH_TIME_BUDGET,
            max_hung: crate::attachments::run::DEFAULT_MAX_HUNG,
        }
    }

    pub async fn run_cycle(
        &mut self,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
    ) -> Result<CycleReport, SyncError> {
        let mut report = CycleReport::default();
        let (folders, unsynced) = self.sync_folder_list().await?;
        report.folders = folders.len() as u32;
        for folder in &folders {
            if cancel.is_cancelled() {
                return Ok(report);
            }
            match self
                .sync_folder(folder, cancel, on_progress, &mut report)
                .await
            {
                Ok(()) => {}
                // The server rejects this folder: skip it, the others still get synced.
                Err(SyncError::Protocol(_)) => report.folders_failed += 1,
                Err(e) => return Err(e),
            }
        }
        for folder in &unsynced {
            if cancel.is_cancelled() {
                return Ok(report);
            }
            self.refresh_unsynced(folder).await?;
        }
        if cancel.is_cancelled() {
            return Ok(report);
        }
        // Only now: a message may have moved between folders or survived a UIDVALIDITY change.
        // Not after a failed folder: a mail moved into it would look orphaned.
        if report.folders_failed == 0 {
            with_db(&self.db, |db| db.write(|tx| messages::delete_orphans(tx))).await?;
        }
        self.fetch_texts(cancel, on_progress, &mut report).await?;
        // Attachments only once the text backlog is done: mail text comes first.
        if !report.more_pending && !cancel.is_cancelled() {
            self.extract_attachments(cancel, on_progress, &mut report)
                .await?;
        }
        Ok(report)
    }

    /// Step 1: mirrors the server's selectable folders with their roles (special-use, else
    /// derived from the name). Returns the folders whose mails are synced, INBOX first and
    /// Gmail's "All Mail" last, and the junk, trash and skipped folders, whose mails are not.
    async fn sync_folder_list(&mut self) -> Result<(Vec<Folder>, Vec<Folder>), SyncError> {
        let mut remote = self.source.list_folders().await?;
        resolve_roles(&mut remote);
        let keep: Vec<RemoteFolder> = remote.into_iter().filter(|f| f.selectable).collect();
        let last: Vec<String> = keep
            .iter()
            .filter(|f| f.sync_last)
            .map(|f| f.path.clone())
            .collect();
        let account_id = self.account_id;
        with_db(&self.db, move |db| {
            db.write(|tx| {
                for f in &keep {
                    folders::upsert_full(
                        tx,
                        account_id,
                        &f.path,
                        f.role,
                        f.role_by_name,
                        f.skip_sync,
                    )?;
                }
                let paths: Vec<String> = keep.iter().map(|f| f.path.clone()).collect();
                folders::delete_missing(tx, account_id, &paths)?;
                let (unsynced, mut synced): (Vec<Folder>, Vec<Folder>) =
                    folders::list(tx, account_id)?
                        .into_iter()
                        .partition(|f| !folder_syncs_mails(f));
                synced.sort_by_key(|f| {
                    (
                        f.role != Some(FolderRole::Inbox),
                        last.contains(&f.path),
                        f.path.clone(),
                    )
                });
                Ok((synced, unsynced))
            })
        })
        .await
    }

    /// A junk, trash or skipped folder: EXAMINE for UIDVALIDITY and the mail count only (not
    /// for a skipped one, which is never opened). Locations stored for it (e.g. by a move into the trash) are dropped together with both sync
    /// markers, so the folder is walked from scratch should it lose the role again; mails
    /// left without any location go with the orphan cleanup. A refused EXAMINE only leaves
    /// the state stale.
    async fn refresh_unsynced(&mut self, folder: &Folder) -> Result<(), SyncError> {
        let state = if folder.skip_sync {
            None
        } else {
            match self.source.examine(&folder.path).await {
                Ok(s) => Some(s),
                Err(SyncError::Protocol(_)) => None,
                Err(e) => return Err(e),
            }
        };
        let id = folder.id;
        with_db(&self.db, move |db| {
            db.write(|tx| {
                folders::reset_for_new_uidvalidity(tx, id)?;
                match state {
                    // A folder deleted meanwhile is no error.
                    Some(s) => match folders::set_state(tx, id, s.uidvalidity, None, s.exists) {
                        Err(Error::NotFound) => Ok(()),
                        r => r,
                    },
                    None => Ok(()),
                }
            })
        })
        .await
    }

    /// Steps 2 to 4 for one folder.
    async fn sync_folder(
        &mut self,
        folder: &Folder,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        let state = self.source.examine(&folder.path).await?;
        let (id, changed) = (
            folder.id,
            folder.uidvalidity.is_some_and(|v| v != state.uidvalidity),
        );
        let reconcile = reconcile_due(folder, &state);
        let st = state.clone();
        with_db(&self.db, move |db| {
            db.write(|tx| {
                if changed {
                    folders::reset_for_new_uidvalidity(tx, id)?;
                }
                // The stored HIGHESTMODSEQ marks a finished reconcile: cleared until it is done.
                let modseq = if reconcile { None } else { st.highestmodseq };
                folders::set_state(tx, id, st.uidvalidity, modseq, st.exists)
            })
        })
        .await?;
        if reconcile {
            self.reconcile_locations(id).await?;
            let modseq = state.highestmodseq;
            with_db(&self.db, move |db| {
                db.write(|tx| folders::set_highestmodseq(tx, id, modseq))
            })
            .await?;
        }
        self.fetch_new_headers(id, &state, cancel, on_progress, report)
            .await?;
        // Existing databases: attachment rows for mails synced before schema 6.
        backfill_structure(&mut self.source, &self.db, id, cancel, on_progress).await
    }

    /// Step 3: refreshes flags of known mails and drops those gone from the server.
    /// Walks the local UIDs in windows of `FLAG_WINDOW` (one fetch and one transaction per
    /// window, empty stretches skipped), so memory stays bounded for any mailbox size.
    async fn reconcile_locations(&mut self, folder_id: i64) -> Result<(), SyncError> {
        let max = with_db(&self.db, move |db| {
            db.read(|c| folders::max_uid(c, folder_id))
        })
        .await?;
        let Some(max) = max else {
            return Ok(());
        };
        let mut from = 1u32;
        loop {
            let start = with_db(&self.db, move |db| {
                db.read(|c| folders::next_uid_from(c, folder_id, from))
            })
            .await?;
            let Some(lo) = start else {
                return Ok(());
            };
            let hi = lo.saturating_add(FLAG_WINDOW - 1).min(max);
            let remote = self.source.fetch_flags(lo, hi).await?;
            with_db(&self.db, move |db| {
                db.write(|tx| {
                    for (uid, flags) in &remote {
                        messages::set_flags(tx, folder_id, *uid, flags)?;
                    }
                    let uids: Vec<u32> = remote.iter().map(|(u, _)| *u).collect();
                    messages::delete_locations_except(tx, folder_id, lo, hi, &uids)?;
                    Ok(())
                })
            })
            .await?;
            if hi >= max {
                return Ok(());
            }
            from = hi + 1;
        }
    }

    /// Step 4: new mails first, then the still missing older range (once per UIDVALIDITY).
    async fn fetch_new_headers(
        &mut self,
        folder_id: i64,
        state: &FolderState,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        let top = state.uidnext.saturating_sub(1);
        let key = FolderKey {
            id: folder_id,
            uidvalidity: state.uidvalidity,
        };
        let account_id = self.account_id;
        let (min, max, folder, is_inbox) = with_db(&self.db, move |db| {
            db.read(|c| {
                let inbox = folders::role_folder(c, account_id, FolderRole::Inbox)?;
                Ok((
                    folders::min_uid(c, folder_id)?,
                    folders::max_uid(c, folder_id)?,
                    folders::get(c, folder_id)?,
                    inbox.is_some_and(|(f, _)| f.id == folder_id) && spam::enabled(c, account_id)?,
                ))
            })
        })
        .await?;
        let Some(folder) = folder else {
            // Deleted meanwhile (account removed): nothing left to sync.
            return Ok(());
        };
        let (synced, done) = (folder.synced_uidnext, folder.backfill_done);
        // Only mail arriving after the first import is judged: `done` is the state at the start
        // of the cycle, so every batch of the first import, the last one included, is excluded.
        let spam_check = is_inbox && done;

        // New mails: down to the stored high-water mark. Only without one (first sync of this
        // UIDVALIDITY) the floor is derived from the local UIDs; the older walk covers the rest.
        let floor = match (synced, max) {
            (Some(s), _) => s,
            (None, Some(m)) => {
                // Persist the floor before walking: if this walk is interrupted too, the next
                // cycle must not derive a higher floor from the UIDs stored meanwhile.
                let floor = m.saturating_add(1);
                with_db(&self.db, move |db| {
                    db.write(|tx| folders::set_synced_uidnext(tx, folder_id, floor))
                })
                .await?;
                floor
            }
            (None, None) => 1,
        };
        if !self
            .fetch_range(key, top, floor, spam_check, cancel, on_progress, report)
            .await?
        {
            return Ok(());
        }
        let uidnext = state.uidnext;
        with_db(&self.db, move |db| {
            db.write(|tx| folders::set_synced_uidnext(tx, folder_id, uidnext))
        })
        .await?;
        if done {
            return Ok(());
        }
        // Older range: below the lowest local UID, or below the new range if nothing is local.
        let older_hi = min.map_or(floor.saturating_sub(1), |m| m.saturating_sub(1));
        if self
            .fetch_range(key, older_hi, 1, false, cancel, on_progress, report)
            .await?
        {
            with_db(&self.db, move |db| {
                db.write(|tx| folders::set_backfill_done(tx, folder_id))
            })
            .await?;
        }
        Ok(())
    }

    /// Fetches headers for UIDs `floor..=hi`, descending in `HEADER_BATCH` windows.
    /// Returns `false` if cancelled before the range was finished.
    #[allow(clippy::too_many_arguments)]
    async fn fetch_range(
        &mut self,
        key: FolderKey,
        mut hi: u32,
        floor: u32,
        spam_check: bool,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
        report: &mut CycleReport,
    ) -> Result<bool, SyncError> {
        while floor >= 1 && hi >= floor {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            let lo = hi.saturating_sub(HEADER_BATCH - 1).max(floor);
            let headers = self.source.fetch_headers(lo, hi).await?;
            report.headers_fetched += headers.len() as u32;
            with_db(&self.db, move |db| {
                db.write(|tx| {
                    store_headers(
                        tx,
                        key.id,
                        key.uidvalidity,
                        &headers,
                        unix_now(),
                        spam_check,
                    )
                })
            })
            .await?;
            on_progress();
            hi = lo - 1;
        }
        Ok(true)
    }

    /// Step 6: downloads and decodes the text of queued mails, newest first.
    async fn fetch_texts(
        &mut self,
        cancel: &CancellationToken,
        on_progress: Progress<'_>,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        let mut stage = TextStage::default();
        // Only stored or failed texts count against the budget; skipped entries cost little.
        let start = report.texts_fetched + report.text_failures;
        loop {
            let page = self.due_texts(&stage, TEXT_PAGE).await?;
            if page.is_empty() {
                return Ok(());
            }
            for group in page.chunks(TEXT_BATCH as usize) {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                if report.texts_fetched + report.text_failures - start >= TEXT_BUDGET {
                    // Let the next cycle run first, so new mail is not stuck behind a backlog.
                    report.more_pending = !self.due_texts(&stage, 1).await?.is_empty();
                    return Ok(());
                }
                for &id in group {
                    self.fetch_one_text(id, &mut stage, report).await?;
                }
                on_progress();
            }
        }
    }

    /// Up to `limit` due text entries, newest first, without those skipped this cycle.
    async fn due_texts(&self, stage: &TextStage, limit: u32) -> Result<Vec<i64>, SyncError> {
        let account_id = self.account_id;
        // Skipped entries stay queued, so ask for that many more and ignore them.
        let limit = limit.saturating_add(stage.skipped.len() as u32);
        let ids = with_db(&self.db, move |db| {
            db.read(|c| queue::next_batch(c, account_id, STAGE_TEXT, unix_now(), limit))
        })
        .await?;
        Ok(ids
            .into_iter()
            .filter(|id| !stage.skipped.contains(id))
            .collect())
    }

    async fn fetch_one_text(
        &mut self,
        message_id: i64,
        stage: &mut TextStage,
        report: &mut CycleReport,
    ) -> Result<(), SyncError> {
        let account_id = self.account_id;
        let target = with_db(&self.db, move |db| {
            db.read(|c| messages::fetch_target(c, message_id, account_id))
        })
        .await?;
        let Some(target) = target else {
            // No location left in this account: nothing to fetch.
            return with_db(&self.db, move |db| {
                db.write(|tx| queue::complete(tx, "message", message_id, STAGE_TEXT))
            })
            .await;
        };
        let raw = match self.download_text(&target, stage).await {
            Ok(None) => {
                stage.skipped.insert(message_id);
                return Ok(());
            }
            Ok(Some(raw)) => raw,
            Err(SyncError::Protocol(msg)) => {
                stage.folders.reset();
                with_db(&self.db, move |db| {
                    db.write(|tx| queue::fail_text(tx, message_id, &msg, unix_now()))
                })
                .await?;
                report.text_failures += 1;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // Untrusted content: a panic while decoding is charged to this mail only.
        let decoder = self.decoder;
        match tokio::task::spawn_blocking(move || decoder(&raw)).await {
            Ok(text) => {
                with_db(&self.db, move |db| {
                    db.write(|tx| {
                        messages::set_body_text(tx, message_id, &text)?;
                        queue::complete(tx, "message", message_id, STAGE_TEXT)?;
                        let date = messages::index_source(tx, message_id)?.and_then(|m| m.date);
                        queue::enqueue_prio(
                            tx,
                            "message",
                            message_id,
                            STAGE_INDEX,
                            date.unwrap_or(0),
                        )
                    })
                })
                .await?;
                report.texts_fetched += 1;
            }
            Err(_) => {
                with_db(&self.db, move |db| {
                    db.write(|tx| queue::fail_text(tx, message_id, DECODE_FAILED, unix_now()))
                })
                .await?;
                report.text_failures += 1;
            }
        }
        Ok(())
    }

    async fn download_text(
        &mut self,
        t: &FetchTarget,
        stage: &mut TextStage,
    ) -> Result<Option<Vec<(PartInfo, Vec<u8>)>>, SyncError> {
        if t.text_parts.is_empty() {
            return Ok(Some(vec![]));
        }
        if !stage
            .folders
            .select(&mut self.source, &self.db, t.folder_id, &t.folder_path)
            .await?
        {
            return Ok(None);
        }
        let mut raw = self.source.fetch_parts(t.uid, &t.text_parts).await?;
        let mut parts = Vec::with_capacity(t.text_parts.len());
        for p in &t.text_parts {
            let Some(i) = raw.iter().position(|(id, _)| *id == p.part) else {
                // The mail vanished (moved or deleted) since the folder stage: leave it queued;
                // the next cycle's reconcile removes or re-points the location.
                return Ok(None);
            };
            parts.push((p.clone(), raw.swap_remove(i).1));
        }
        Ok(Some(parts))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::db::accounts;
    use crate::db::folders::{FolderRole, RoleSource};
    use crate::db::testutil::new_account;
    use crate::mail::model::SpecialUse;
    use crate::sync::imap_map::bare_header;
    use crate::sync::testing::{mail, text_part, FakeFolder, FakeSource};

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

    async fn cycle(e: &mut SyncEngine<FakeSource>) -> Result<CycleReport, SyncError> {
        e.run_cycle(&CancellationToken::new(), &|| {}).await
    }

    fn count(db: &Db, sql: &str) -> i64 {
        db.read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .unwrap()
    }

    fn report(folders: u32, headers: u32, texts: u32, failures: u32) -> CycleReport {
        CycleReport {
            folders,
            headers_fetched: headers,
            texts_fetched: texts,
            text_failures: failures,
            ..CycleReport::default()
        }
    }

    const WITH_BODY: &str = "SELECT COUNT(*) FROM messages WHERE body_text IS NOT NULL";

    #[tokio::test]
    async fn first_cycle_syncs_headers_and_text() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 3, 0));
        assert_eq!(count(&db, WITH_BODY), 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 3);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
        let body: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT body_text FROM messages WHERE message_key='2@x'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(body, "text 2");
    }

    #[tokio::test]
    async fn second_cycle_fetches_nothing_new() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 0, 0, 0));
        assert_eq!(src.calls("fetch_headers").len(), 1);
        assert_eq!(src.calls("fetch_parts").len(), 3);
    }

    #[tokio::test]
    async fn new_mail_is_picked_up() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .insert(4, mail(4));
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 1, 1, 0));
        assert_eq!(
            src.calls("fetch_headers").last().unwrap(),
            "fetch_headers:4..=4"
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 4);
    }

    #[tokio::test]
    async fn newest_first() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=450))]);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let headers = src.calls("fetch_headers");
        assert_eq!(headers[0], "fetch_headers:251..=450");
        assert_eq!(headers[1], "fetch_headers:51..=250");
        assert_eq!(headers[2], "fetch_headers:1..=50");
        let parts = src.calls("fetch_parts");
        assert_eq!(parts.len(), 450);
        assert_eq!(parts[0], "fetch_parts:450");
        assert_eq!(parts[1], "fetch_parts:449");
    }

    #[tokio::test]
    async fn same_mail_in_two_folders_is_one_message() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            (
                "Archive",
                FakeFolder {
                    role: Some(FolderRole::Archive),
                    ..FakeFolder::new([7])
                },
            ),
        ]);
        // Same Message-ID in both folders.
        src.state()
            .folders
            .get_mut("Archive")
            .unwrap()
            .mails
            .get_mut(&7)
            .unwrap()
            .message_id = "<1@x>".into();
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 2);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 2);
        assert_eq!(src.calls("fetch_parts").len(), 1);
        // INBOX is examined first although "Archive" sorts before it.
        assert_eq!(src.calls("examine")[0], "examine:INBOX");
    }

    #[tokio::test]
    async fn uidvalidity_change_rebuilds_locations_without_refetching_text() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        {
            let mut st = src.state();
            let f = st.folders.get_mut("INBOX").unwrap();
            f.uidvalidity = 2;
            f.mails = f.mails.iter().map(|(u, m)| (u + 10, m.clone())).collect();
        }
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 0, 0));
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 3);
        assert_eq!(src.calls("fetch_parts").len(), 3);
        let uids: Vec<u32> = db
            .read(|c| {
                Ok(c.prepare("SELECT uid FROM message_locations ORDER BY uid")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            })
            .unwrap();
        assert_eq!(uids, vec![11, 12, 13]);
    }

    #[tokio::test]
    async fn deleted_on_server_is_removed_locally() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .remove(&2);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 2);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM message_locations WHERE uid = 2"),
            0
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 2);
    }

    #[tokio::test]
    async fn flag_change_is_applied() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&2)
            .unwrap()
            .flags = vec!["\\Seen".into()];
        cycle(&mut e).await.unwrap();
        let flags = |uid: u32| -> String {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT flags FROM message_locations WHERE uid = ?1",
                    [uid],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        assert_eq!(flags(2), r#"["\\Seen"]"#);
        assert_eq!(flags(1), "[]");
        db.read(|c| {
            crate::db::testutil::assert_seen_matches_flags(c);
            Ok(())
        })
        .unwrap();
    }

    /// INBOX with UIDs 1 to 3 whose EXAMINE reports this HIGHESTMODSEQ.
    fn inbox_with_modseq(modseq: Option<u64>) -> FakeSource {
        FakeSource::with(vec![(
            "INBOX",
            FakeFolder {
                highestmodseq: modseq,
                ..inbox(1..=3)
            },
        )])
    }

    fn set_modseq(src: &FakeSource, modseq: u64) {
        src.state().folders.get_mut("INBOX").unwrap().highestmodseq = Some(modseq);
    }

    #[tokio::test]
    async fn unchanged_folder_with_modseq_skips_the_flag_reconcile() {
        let src = inbox_with_modseq(Some(7));
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let after_first = src.calls("fetch_flags").len();
        cycle(&mut e).await.unwrap();
        assert_eq!(src.calls("fetch_flags").len(), after_first);
    }

    #[tokio::test]
    async fn changed_modseq_reconciles_again() {
        let src = inbox_with_modseq(Some(7));
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&2)
            .unwrap()
            .flags = vec!["\\Seen".into()];
        set_modseq(&src, 8);
        cycle(&mut e).await.unwrap();
        assert_eq!(
            count(
                &db,
                r#"SELECT COUNT(*) FROM message_locations WHERE uid = 2 AND flags = '["\\Seen"]'"#
            ),
            1
        );
    }

    #[tokio::test]
    async fn changed_exists_reconciles_again() {
        let src = inbox_with_modseq(Some(7));
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .remove(&2);
        cycle(&mut e).await.unwrap();
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM message_locations WHERE uid = 2"),
            0
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 2);
    }

    #[tokio::test]
    async fn folder_without_modseq_reconciles_every_cycle() {
        let src = inbox_with_modseq(None);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let first = src.calls("fetch_flags").len();
        cycle(&mut e).await.unwrap();
        let second = src.calls("fetch_flags").len();
        cycle(&mut e).await.unwrap();
        assert!(second > first);
        assert!(src.calls("fetch_flags").len() > second);
    }

    #[tokio::test]
    async fn failed_reconcile_runs_again_next_cycle() {
        let src = inbox_with_modseq(Some(7));
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        // The server state changed, so the reconcile is due; it breaks off.
        set_modseq(&src, 8);
        src.state().fail_flags_once = Some(SyncError::Connection("weg".into()));
        let before = src.calls("fetch_flags").len();
        assert!(matches!(cycle(&mut e).await, Err(SyncError::Connection(_))));
        let after_failure = src.calls("fetch_flags").len();
        assert!(after_failure > before);
        // Unchanged state since the failed cycle: the reconcile still runs.
        cycle(&mut e).await.unwrap();
        assert!(src.calls("fetch_flags").len() > after_failure);
    }

    #[tokio::test]
    async fn a_modseq_stored_by_the_old_version_is_reconciled_after_the_update() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mailbrain.sqlite");
        let src = inbox_with_modseq(Some(7));
        let acc = {
            let db = Db::open(&path).unwrap();
            let acc = db
                .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
                .unwrap();
            let mut e = SyncEngine::new(db.clone(), src.clone(), acc);
            cycle(&mut e).await.unwrap();
            assert_eq!(
                count(&db, "SELECT COUNT(*) FROM folders WHERE highestmodseq = 7"),
                1
            );
            // The old version stored the same value but never set the upgrade key.
            db.write(|tx| {
                tx.execute("DELETE FROM meta WHERE key = 'upgrade_review1_done'", [])?;
                Ok(())
            })
            .unwrap();
            acc
        };
        let db = Db::open(&path).unwrap();
        let mut e = SyncEngine::new(db, src.clone(), acc);
        let before = src.calls("fetch_flags").len();
        cycle(&mut e).await.unwrap();
        assert!(src.calls("fetch_flags").len() > before);
    }

    /// `(path, role, role_by_name, uidvalidity, total)` of a stored folder.
    type StoredFolder = (String, Option<FolderRole>, bool, Option<u32>, u32);

    /// Every stored folder, by path.
    fn stored_folders(db: &Db, acc: i64) -> Vec<StoredFolder> {
        db.read(|c| folders::list(c, acc))
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.role, f.role_by_name, f.uidvalidity, f.total))
            .collect()
    }

    #[tokio::test]
    async fn junk_and_trash_rows_are_kept_but_their_mails_are_not_synced() {
        let folder = |role, selectable, uidvalidity| FakeFolder {
            role,
            selectable,
            uidvalidity,
            ..FakeFolder::new([1, 2])
        };
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Junk", folder(Some(FolderRole::Junk), true, 7)),
            ("Papierkorb", folder(None, true, 9)),
            ("[Gmail]", folder(None, false, 1)),
        ]);
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 1, "only INBOX is synced");
        assert_eq!(r.headers_fetched, 1);
        assert_eq!(
            stored_folders(&db, e.account_id),
            [
                ("INBOX".into(), Some(FolderRole::Inbox), false, Some(1), 1),
                ("Junk".into(), Some(FolderRole::Junk), false, Some(7), 2),
                (
                    "Papierkorb".into(),
                    Some(FolderRole::Trash),
                    true,
                    Some(9),
                    2
                ),
            ]
        );
        // Junk and trash are examined, but nothing is fetched while they are selected.
        let calls = src.state().calls.clone();
        for (i, c) in calls.iter().enumerate() {
            if c == "examine:Junk" || c == "examine:Papierkorb" {
                assert!(
                    calls.get(i + 1).is_none_or(|n| !n.starts_with("fetch")),
                    "{calls:?}"
                );
            }
        }
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
    }

    fn special(role: SpecialUse, uids: impl IntoIterator<Item = u32>) -> FakeFolder {
        FakeFolder {
            special: Some(role),
            ..FakeFolder::new(uids)
        }
    }

    /// Gmail as LIST shows it: INBOX, a label sorting after "[Gmail]/...", the views
    /// Important and Flagged and All Mail.
    fn gmail_folders() -> Vec<(&'static str, FakeFolder)> {
        vec![
            ("INBOX", inbox([1, 2])),
            ("a-label", FakeFolder::new([2])),
            ("[Gmail]/Wichtig", special(SpecialUse::Important, [1, 2])),
            ("[Gmail]/Markiert", special(SpecialUse::Flagged, [1, 3])),
            (
                "[Gmail]/Alle Nachrichten",
                special(SpecialUse::All, [1, 2, 3, 4]),
            ),
        ]
    }

    fn locations_in(db: &Db, path: &str) -> i64 {
        count(
            db,
            &format!(
                "SELECT COUNT(*) FROM message_locations l JOIN folders f ON f.id = l.folder_id
                 WHERE f.path = '{path}'"
            ),
        )
    }

    #[tokio::test]
    async fn gmail_views_are_skipped_and_all_mail_is_the_archive_synced_last() {
        let src = FakeSource::with(gmail_folders());
        src.state().gmail = true;
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 3, "INBOX, the label and All Mail");
        // Skipped folders are never opened, so nothing is fetched from them.
        for skipped in ["[Gmail]/Wichtig", "[Gmail]/Markiert"] {
            assert!(src.calls(&format!("examine:{skipped}")).is_empty());
            assert_eq!(locations_in(&db, skipped), 0);
        }
        // the first examines are the folder stage; later ones re-select for texts
        let order: Vec<String> = src.calls("examine:").into_iter().take(3).collect();
        assert_eq!(
            order,
            [
                "examine:INBOX",
                "examine:a-label",
                "examine:[Gmail]/Alle Nachrichten"
            ]
        );
        let stored = db.read(|c| folders::list(c, e.account_id)).unwrap();
        let row = |p: &str| stored.iter().find(|f| f.path == p).unwrap().clone();
        let all = row("[Gmail]/Alle Nachrichten");
        assert_eq!(
            (all.role, all.role_by_name, all.skip_sync),
            (Some(FolderRole::Archive), false, false)
        );
        for p in ["[Gmail]/Wichtig", "[Gmail]/Markiert"] {
            let f = row(p);
            assert_eq!((f.role, f.skip_sync), (None, true), "{p}");
        }
        // 4 distinct mails; INBOX 2 + label 1 + All Mail 4 locations.
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 4);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 7);
        // Settings/actions find All Mail as the server-announced archive.
        let (f, src_of) = db
            .read(|c| folders::role_folder(c, e.account_id, FolderRole::Archive))
            .unwrap()
            .unwrap();
        assert_eq!(
            (f.path.as_str(), src_of),
            ("[Gmail]/Alle Nachrichten", RoleSource::Server)
        );
    }

    #[tokio::test]
    async fn a_users_archive_choice_beats_gmails_all_mail() {
        let src = FakeSource::with(gmail_folders());
        src.state().gmail = true;
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        db.write(|c| {
            folders::set_role_override(c, e.account_id, FolderRole::Archive, Some("a-label"))
        })
        .unwrap();
        cycle(&mut e).await.unwrap();
        let (f, source) = db
            .read(|c| folders::role_folder(c, e.account_id, FolderRole::Archive))
            .unwrap()
            .unwrap();
        assert_eq!((f.path.as_str(), source), ("a-label", RoleSource::Override));
    }

    #[tokio::test]
    async fn a_server_that_is_not_gmail_keeps_all_and_flagged_as_normal_folders() {
        let src = FakeSource::with(gmail_folders());
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 5);
        let stored = db.read(|c| folders::list(c, e.account_id)).unwrap();
        assert!(stored.iter().all(|f| !f.skip_sync));
        // Without a role of its own, "all mail" is no archive.
        let all = stored
            .iter()
            .find(|f| f.path == "[Gmail]/Alle Nachrichten")
            .unwrap();
        assert_eq!(all.role, None);
        assert_eq!(locations_in(&db, "[Gmail]/Markiert"), 2);
        // Order as before: INBOX first, the others by path.
        assert_eq!(
            src.calls("examine:")[..5],
            [
                "examine:INBOX",
                "examine:[Gmail]/Alle Nachrichten",
                "examine:[Gmail]/Markiert",
                "examine:[Gmail]/Wichtig",
                "examine:a-label",
            ]
        );
    }

    /// A folder that turns skipped loses its locations; a mail that is only there goes with
    /// the orphan cleanup, one that is also in INBOX keeps its row.
    #[tokio::test]
    async fn a_folder_that_turns_skipped_loses_its_locations_and_orphans_go() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1, 2])),
            ("[Gmail]/Markiert", special(SpecialUse::Flagged, [1, 3])),
        ]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(locations_in(&db, "[Gmail]/Markiert"), 2);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 3);

        src.state().gmail = true;
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 1);
        assert_eq!(locations_in(&db, "[Gmail]/Markiert"), 0);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM messages"),
            2,
            "mail 3 was only there"
        );
        assert_eq!(locations_in(&db, "INBOX"), 2, "mail 1 stays in INBOX");
        let f = db
            .read(|c| folders::list(c, e.account_id))
            .unwrap()
            .into_iter()
            .find(|f| f.path == "[Gmail]/Markiert")
            .unwrap();
        assert!(f.skip_sync);
        assert_eq!((f.synced_uidnext, f.backfill_done), (None, false));
        // It stays skipped and empty in later cycles.
        cycle(&mut e).await.unwrap();
        assert_eq!(locations_in(&db, "[Gmail]/Markiert"), 0);
    }

    #[tokio::test]
    async fn locations_in_trash_are_cleared_and_orphans_removed() {
        let src = FakeSource::with(vec![("INBOX", inbox([1])), ("Trash", FakeFolder::new([5]))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        // As after a move into the trash that returned the new UID.
        let acc = e.account_id;
        db.write(|c| {
            let trash = folders::list(c, acc)?
                .into_iter()
                .find(|f| f.path == "Trash")
                .unwrap();
            let id: i64 = c.query_row("SELECT id FROM messages", [], |r| r.get(0))?;
            c.execute("DELETE FROM message_locations", [])?;
            messages::upsert_location(c, id, trash.id, 5, &[], &[])?;
            Ok(())
        })
        .unwrap();
        src.state().folders.get_mut("INBOX").unwrap().mails.clear();
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 0);
    }

    /// A folder synced as a normal folder, then junk by name, then normal again: its mails
    /// are indexed again (both sync markers were reset while it was junk).
    #[tokio::test]
    async fn folder_returning_from_junk_is_indexed_again() {
        let announced = FakeFolder {
            role: Some(FolderRole::Junk),
            ..FakeFolder::new([])
        };
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Postmuell", announced),
            ("INBOX/Spam", FakeFolder::new([1, 2, 3])),
        ]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let in_spam =
            "SELECT COUNT(*) FROM message_locations l JOIN folders f ON f.id = l.folder_id \
                       WHERE f.path = 'INBOX/Spam'";
        assert_eq!(count(&db, in_spam), 3);

        // The announced junk folder goes away: INBOX/Spam is junk by name, contents dropped.
        src.state().folders.remove("Postmuell");
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, in_spam), 0);

        // INBOX/Junk wins the name match (shorter path), INBOX/Spam is normal again.
        src.state()
            .folders
            .insert("INBOX/Junk".into(), FakeFolder::new([]));
        cycle(&mut e).await.unwrap();
        cycle(&mut e).await.unwrap();
        let role: Option<String> = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT role FROM folders WHERE path = 'INBOX/Spam'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(role, None, "INBOX/Spam is a normal folder again");
        assert_eq!(count(&db, in_spam), 3, "all three mails are back");
    }

    /// Nested user folders named like junk or trash keep their mails in the index.
    #[tokio::test]
    async fn nested_user_folders_are_not_taken_for_junk_or_trash() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Kunden/Mueller/Deleted", FakeFolder::new([5, 6])),
            ("Projekte/Spam", FakeFolder::new([7, 8, 9])),
        ]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let roles: Vec<_> = stored_folders(&db, e.account_id)
            .into_iter()
            .map(|(p, r, n, _, _)| (p, r, n))
            .collect();
        assert_eq!(
            roles,
            [
                ("INBOX".into(), Some(FolderRole::Inbox), false),
                ("Kunden/Mueller/Deleted".into(), None, false),
                ("Projekte/Spam".into(), None, false),
            ]
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 6);
    }

    #[tokio::test]
    async fn roles_by_name_are_stored_and_overrides_survive_the_sync() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Archive", FakeFolder::new([])),
            ("Sent", FakeFolder::new([])),
            ("Projekte", FakeFolder::new([])),
        ]);
        let (db, mut e) = setup(&src);
        let acc = e.account_id;
        cycle(&mut e).await.unwrap();
        let roles: Vec<_> = stored_folders(&db, acc)
            .into_iter()
            .map(|(p, r, n, _, _)| (p, r, n))
            .collect();
        assert_eq!(
            roles,
            [
                ("Archive".into(), Some(FolderRole::Archive), true),
                ("INBOX".into(), Some(FolderRole::Inbox), false),
                ("Projekte".into(), None, false),
                ("Sent".into(), Some(FolderRole::Sent), true),
            ]
        );
        db.write(|c| folders::set_role_override(c, acc, FolderRole::Archive, Some("Projekte")))
            .unwrap();
        cycle(&mut e).await.unwrap();
        let (f, src_) = db
            .read(|c| folders::role_folder(c, acc, FolderRole::Archive))
            .unwrap()
            .unwrap();
        assert_eq!(
            (f.path.as_str(), src_),
            ("Projekte", folders::RoleSource::Override)
        );
        // The sync keeps writing the detected role into folders.role.
        assert_eq!(
            stored_folders(&db, acc)[0].1,
            Some(FolderRole::Archive),
            "Archive keeps its name role"
        );
    }

    #[tokio::test]
    async fn removed_folder_is_dropped() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox([1])),
            ("Archive", FakeFolder::new([5])),
        ]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM folders"), 2);
        src.state().folders.remove("Archive");
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders, 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM folders"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
    }

    #[tokio::test]
    async fn resume_after_abort_does_not_refetch() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=60))]);
        // The 26th text fetch fails, i.e. right after the first batch of 25.
        src.state().fail_parts_at = Some((25, SyncError::Connection("weg".into())));
        let (db, mut e) = setup(&src);
        let err = cycle(&mut e).await.unwrap_err();
        assert!(matches!(err, SyncError::Connection(_)));
        assert_eq!(count(&db, WITH_BODY), 25);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.texts_fetched, 35);
        assert_eq!(r.headers_fetched, 0);
        // 25 + 1 failed call + 35 = 61 calls, 60 of which delivered text.
        assert_eq!(src.calls("fetch_parts").len(), 61);
        assert_eq!(count(&db, WITH_BODY), 60);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
    }

    #[tokio::test]
    async fn single_broken_mail_does_not_stop_cycle() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        src.state().fail_parts_for_uid = Some(2);
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 2, 1));
        assert_eq!(count(&db, WITH_BODY), 2);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            1
        );
        assert_eq!(
            count(&db, "SELECT attempts FROM index_queue WHERE stage = 'text'"),
            1
        );
    }

    #[tokio::test]
    async fn auth_error_aborts() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        src.state().fail_next = Some(SyncError::Auth);
        let (db, mut e) = setup(&src);
        let err = cycle(&mut e).await.unwrap_err();
        assert!(matches!(err, SyncError::Auth));
        assert_eq!(count(&db, "SELECT COUNT(*) FROM folders"), 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 0);
    }

    const INDEX_ROWS: &str = "SELECT COUNT(*) FROM index_queue WHERE stage = 'index'";

    #[tokio::test]
    async fn stored_text_enqueues_the_index_stage() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 3);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue q JOIN messages m ON m.id = q.object_id
                 WHERE q.stage = 'index' AND q.priority = COALESCE(m.date, 0)"
            ),
            3
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue WHERE stage = 'embed'"
            ),
            0
        );
    }

    #[tokio::test]
    async fn failed_text_is_not_queued_for_indexing() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        src.state().fail_parts_for_uid = Some(2);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 2);
    }

    #[tokio::test]
    async fn text_failing_for_good_enqueues_the_index_stage() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        src.state().fail_parts_for_uid = Some(2);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 2);
        // one attempt left, due now
        db.write(|c| {
            c.execute(
                "UPDATE index_queue SET attempts = ?1, next_attempt_at = 0 WHERE stage = 'text'",
                [queue::MAX_ATTEMPTS - 1],
            )?;
            Ok(())
        })
        .unwrap();
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 3);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue q JOIN messages m ON m.id = q.object_id
                 WHERE q.stage = 'index' AND m.body_text IS NULL
                   AND q.priority = COALESCE(m.date, 0)"
            ),
            1
        );
        // the text entry stays exhausted (stage 1 behaviour)
        assert_eq!(
            count(&db, "SELECT attempts FROM index_queue WHERE stage = 'text'"),
            i64::from(queue::MAX_ATTEMPTS)
        );
    }

    #[tokio::test]
    async fn mail_without_text_parts_enqueues_the_index_stage() {
        let src = pdf_only_source();
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 1);
        // a second cycle does not queue it again
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, INDEX_ROWS), 1);
    }

    fn pdf_only_source() -> FakeSource {
        let src = FakeSource::with(vec![("INBOX", inbox([1]))]);
        {
            let mut st = src.state();
            let m = st
                .folders
                .get_mut("INBOX")
                .unwrap()
                .mails
                .get_mut(&1)
                .unwrap();
            m.parts = vec![PartInfo {
                mime_type: "application/pdf".into(),
                is_attachment: true,
                disposition: None,
                filename: Some("a.pdf".into()),
                ..text_part("1")
            }];
        }
        src
    }

    #[tokio::test]
    async fn mail_without_text_parts_is_not_queued_for_text() {
        let src = pdf_only_source();
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        // the attachment stage reads the "pdf" (the fake's bytes "text 1") and fails
        let expected = CycleReport {
            attachment_failures: 1,
            ..report(1, 1, 0, 0)
        };
        assert_eq!(r, expected);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
        assert!(src.calls("fetch_parts").is_empty());
    }

    #[tokio::test]
    async fn cancel_stops_between_batches() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=60))]);
        let (db, mut e) = setup(&src);
        let cancel = CancellationToken::new();
        let progress = AtomicUsize::new(0);
        let token = cancel.clone();
        // Progress 1 = the header batch, progress 2 = the first text batch.
        let on_progress = move || {
            if progress.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                token.cancel();
            }
        };
        let r = e.run_cycle(&cancel, &on_progress).await.unwrap();
        assert_eq!(r, report(1, 60, 25, 0));
        assert_eq!(count(&db, WITH_BODY), 25);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            35
        );
    }

    #[tokio::test]
    async fn backfill_is_not_repeated_once_complete() {
        let src = FakeSource::with(vec![("INBOX", inbox(500..=502))]);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let before = src.calls("fetch_headers").len();
        assert!(before > 0);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.headers_fetched, 0);
        assert_eq!(src.calls("fetch_headers").len(), before);
    }

    #[tokio::test]
    async fn emptied_folder_is_not_rewalked() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        {
            let mut st = src.state();
            let f = st.folders.get_mut("INBOX").unwrap();
            f.mails.clear();
            f.uidnext_floor = 4;
        }
        let before = src.calls("fetch_headers").len();
        // The first run removes the locations, the second runs on the emptied folder.
        for _ in 0..2 {
            let r = cycle(&mut e).await.unwrap();
            assert_eq!(r.headers_fetched, 0);
        }
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 0);
        assert_eq!(src.calls("fetch_headers").len(), before);
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .insert(4, mail(4));
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.headers_fetched, 1);
        assert_eq!(
            src.calls("fetch_headers").last().unwrap(),
            "fetch_headers:4..=4"
        );
        assert_eq!(src.calls("fetch_headers").len(), before + 1);
    }

    #[tokio::test]
    async fn text_stage_skips_folder_whose_uidvalidity_changed() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        // Examine 0 is the folder stage, examine 1 the text stage.
        src.state().bump_uidvalidity_at = Some((1, 2));
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 0, 0));
        assert!(src.calls("fetch_parts").is_empty());
        assert_eq!(count(&db, WITH_BODY), 0);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            3
        );
        // The next cycle rebuilds the locations and finishes the texts.
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 3, 0));
        assert_eq!(count(&db, WITH_BODY), 3);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
    }

    #[tokio::test]
    async fn interrupted_backfill_is_completed_later() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=450))]);
        let (db, mut e) = setup(&src);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        // Cancel right after the first header batch (progress call 1).
        let r = e.run_cycle(&cancel, &move || token.cancel()).await.unwrap();
        assert_eq!(r, report(1, 200, 0, 0));
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.headers_fetched, 250);
        assert_eq!(
            src.calls("fetch_headers"),
            vec![
                "fetch_headers:251..=450",
                "fetch_headers:51..=250",
                "fetch_headers:1..=50"
            ]
        );
        cycle(&mut e).await.unwrap();
        assert_eq!(src.calls("fetch_headers").len(), 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 450);
    }

    #[tokio::test]
    async fn interrupted_incremental_walk_loses_no_mail() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        {
            let mut st = src.state();
            let f = st.folders.get_mut("INBOX").unwrap();
            f.mails.extend((4..=450).map(|u| (u, mail(u))));
        }
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        // Cancel after the first header batch (window 251..=450).
        let r = e.run_cycle(&cancel, &move || token.cancel()).await.unwrap();
        assert_eq!(r.headers_fetched, 200);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 203);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 450);
        assert_eq!(count(&db, WITH_BODY), 450);
        assert_eq!(src.calls("fetch_headers").len(), 5);
    }

    fn header(uid: u32, mid: &str) -> RemoteHeader {
        RemoteHeader {
            uid,
            flags: vec![],
            size: 100,
            message_id: Some(mid.into()),
            subject: Some("Betreff".into()),
            date: Some(5),
            from: None,
            to: vec![],
            cc: vec![],
            parts: vec![text_part("1")],
            in_reply_to: None,
            references: None,
        }
    }

    fn subject_at(db: &Db, uid: u32) -> Option<String> {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT m.subject FROM message_locations l JOIN messages m ON m.id = l.message_id
                 WHERE l.uid = ?1",
                [uid],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn bare_header_never_replaces_a_stored_message() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, a, "INBOX", None)?;
            store_headers(c, f, 1, &[header(2, "<2@x>"), bare_header(2)], 1, false)?;
            store_headers(c, f, 1, &[bare_header(2)], 1, false)?;
            messages::delete_orphans(c)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(subject_at(&db, 2).as_deref(), Some("Betreff"));
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 1);
    }

    #[test]
    fn store_headers_keeps_the_reply_headers() {
        let db = Db::open_in_memory().unwrap();
        let h = RemoteHeader {
            in_reply_to: Some("<p@x>".into()),
            references: Some("<a@x> <p@x>".into()),
            ..header(2, "<2@x>")
        };
        let stored: (Option<String>, Option<String>) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, a, "INBOX", None)?;
                store_headers(c, f, 1, &[h], 1, false)?;
                Ok(c.query_row(
                    "SELECT in_reply_to_header, references_header FROM messages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(stored, (Some("<p@x>".into()), Some("<a@x> <p@x>".into())));
    }

    #[test]
    fn two_bare_headers_stay_two_messages() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, a, "INBOX", None)?;
            let g = folders::upsert(c, a, "Archive", None)?;
            store_headers(c, f, 1, &[bare_header(1), bare_header(2)], 1, false)?;
            store_headers(c, g, 1, &[bare_header(1)], 1, false)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 3);
    }

    const SPAM_QUEUED: &str = "SELECT COUNT(*) FROM index_queue WHERE stage = 'spam'";

    /// Stores `headers` in a fresh inbox with the given flag; returns the db for counting.
    fn store_in_inbox(batches: &[(&[RemoteHeader], bool)]) -> Db {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, a, "INBOX", None)?;
            for (headers, spam_check) in batches {
                store_headers(c, f, 1, headers, 1, *spam_check)?;
            }
            Ok(())
        })
        .unwrap();
        db
    }

    #[test]
    fn store_headers_queues_a_new_unread_mail_for_the_spam_filter() {
        let db = store_in_inbox(&[(&[header(2, "<2@x>")], true)]);
        assert_eq!(count(&db, SPAM_QUEUED), 1);
    }

    #[test]
    fn store_headers_does_not_queue_for_the_spam_filter_when_not_asked() {
        let db = store_in_inbox(&[(&[header(2, "<2@x>")], false)]);
        assert_eq!(count(&db, SPAM_QUEUED), 0);
    }

    #[test]
    fn store_headers_skips_read_and_answered_mail_for_the_spam_filter() {
        let flagged = |uid, flag: &str| RemoteHeader {
            flags: vec![flag.into()],
            ..header(uid, &format!("<{uid}@x>"))
        };
        let seen = flagged(2, "\\Seen");
        let answered = flagged(3, "\\Answered");
        let db = store_in_inbox(&[(&[seen, answered], true)]);
        assert_eq!(count(&db, SPAM_QUEUED), 0);
    }

    #[test]
    fn store_headers_does_not_queue_a_known_mail_again() {
        let h = header(2, "<2@x>");
        let db = store_in_inbox(&[
            (std::slice::from_ref(&h), false),
            (std::slice::from_ref(&h), true),
        ]);
        assert_eq!(count(&db, SPAM_QUEUED), 0);
    }

    #[tokio::test]
    async fn only_inbox_mail_arriving_after_the_first_import_is_queued_for_the_spam_filter() {
        let src = FakeSource::with(vec![
            ("INBOX", inbox(1..=450)),
            (
                "Archive",
                FakeFolder {
                    role: Some(FolderRole::Archive),
                    ..FakeFolder::new(1..=3)
                },
            ),
        ]);
        let (db, mut e) = setup(&src);
        let acc = e.account_id;
        db.write(|c| crate::db::spam::set_enabled(c, acc, true))
            .unwrap();
        cycle(&mut e).await.unwrap();
        // The first import (several batches, including the last one) queues nothing.
        assert_eq!(count(&db, SPAM_QUEUED), 0);
        {
            let mut st = src.state();
            st.folders
                .get_mut("INBOX")
                .unwrap()
                .mails
                .insert(451, mail(451));
            st.folders
                .get_mut("Archive")
                .unwrap()
                .mails
                .insert(4, mail(4));
        }
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, SPAM_QUEUED), 1);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue q JOIN message_locations l
                   ON l.message_id = q.object_id JOIN folders f ON f.id = l.folder_id
                 WHERE q.stage = 'spam' AND f.path = 'INBOX' AND l.uid = 451"
            ),
            1
        );
    }

    #[tokio::test]
    async fn a_switched_off_filter_queues_nothing_from_the_sync() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .insert(4, mail(4));
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, SPAM_QUEUED), 0);
    }

    #[tokio::test]
    async fn two_interruptions_during_first_sync_leave_no_gap() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1000))]);
        let (db, mut e) = setup(&src);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        // Cancel after the first header batch.
        e.run_cycle(&cancel, &move || token.cancel()).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 200);
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .extend((1001..=2000).map(|u| (u, mail(u))));
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        e.run_cycle(&cancel, &move || token.cancel()).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 400);
        cycle(&mut e).await.unwrap();
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 2000);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 2000);
    }

    #[tokio::test]
    async fn mail_gone_before_text_stage_stays_queued_until_reconciled() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        let s2 = src.clone();
        // The header batch is stored, then UID 2 disappears from the server.
        let on_progress = move || {
            s2.state()
                .folders
                .get_mut("INBOX")
                .unwrap()
                .mails
                .remove(&2);
        };
        let r = e
            .run_cycle(&CancellationToken::new(), &on_progress)
            .await
            .unwrap();
        assert_eq!(r, report(1, 3, 2, 0));
        assert_eq!(count(&db, WITH_BODY), 2);
        // Left queued, no attempt charged.
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue WHERE stage = 'text' AND attempts = 0"
            ),
            1
        );
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 0, 0, 0));
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 2);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM messages WHERE body_text = ''"),
            0
        );
    }

    #[tokio::test]
    async fn present_but_empty_part_is_stored_as_empty_text() {
        let src = FakeSource::with(vec![("INBOX", inbox([1]))]);
        src.state()
            .folders
            .get_mut("INBOX")
            .unwrap()
            .mails
            .get_mut(&1)
            .unwrap()
            .bodies
            .insert("1".into(), vec![]);
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 1, 1, 0));
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM messages WHERE body_text = ''"),
            1
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM index_queue WHERE stage = 'text'"),
            0
        );
    }

    fn two_folders() -> FakeSource {
        FakeSource::with(vec![
            ("INBOX", inbox(1..=3)),
            ("Archive", FakeFolder::new([10, 11])),
        ])
    }

    #[tokio::test]
    async fn folder_that_cannot_be_examined_is_skipped() {
        let src = two_folders();
        src.state().fail_in_folder = Some(("Archive".into(), "examine", vec![]));
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(
            r,
            CycleReport {
                folders_failed: 1,
                ..report(2, 3, 3, 0)
            }
        );
        assert_eq!(count(&db, WITH_BODY), 3);
        // Once readable again, the folder is synced normally.
        src.state().fail_in_folder = None;
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(2, 2, 2, 0));
        assert_eq!(count(&db, WITH_BODY), 5);
    }

    #[tokio::test]
    async fn mail_moved_into_a_failing_folder_is_kept() {
        let src = two_folders();
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        let id_of = |db: &Db| -> i64 {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT id FROM messages WHERE message_key = '1@x'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        let id = id_of(&db);
        {
            // mail 1 moves from INBOX to Archive, which the server refuses this cycle
            let mut st = src.state();
            let m = st
                .folders
                .get_mut("INBOX")
                .unwrap()
                .mails
                .remove(&1)
                .unwrap();
            st.folders.get_mut("Archive").unwrap().mails.insert(12, m);
            st.fail_in_folder = Some(("Archive".into(), "examine", vec![]));
        }
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.folders_failed, 1);
        // not deleted: its new location is just not known yet
        assert_eq!(id_of(&db), id);
        src.state().fail_in_folder = None;
        cycle(&mut e).await.unwrap();
        assert_eq!(id_of(&db), id);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM message_locations l JOIN folders f ON f.id = l.folder_id
                 WHERE f.path = 'Archive' AND l.uid = 12"
            ),
            1
        );
    }

    #[tokio::test]
    async fn protocol_error_in_flag_or_header_fetch_skips_only_that_folder() {
        for method in ["fetch_flags", "fetch_headers"] {
            let src = two_folders();
            let (db, mut e) = setup(&src);
            cycle(&mut e).await.unwrap();
            {
                let mut st = src.state();
                st.fail_in_folder = Some(("Archive".into(), method, vec![]));
                st.folders
                    .get_mut("INBOX")
                    .unwrap()
                    .mails
                    .insert(4, mail(4));
                st.folders
                    .get_mut("Archive")
                    .unwrap()
                    .mails
                    .insert(12, mail(12));
            }
            let r = cycle(&mut e).await.unwrap();
            assert_eq!(
                r,
                CycleReport {
                    folders_failed: 1,
                    ..report(2, 1, 1, 0)
                },
                "{method}"
            );
            assert_eq!(count(&db, WITH_BODY), 6, "{method}");
        }
    }

    #[tokio::test]
    async fn text_stage_skips_folder_whose_examine_fails() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        // Examine 0 is the folder stage, examine 1 the text stage.
        src.state().fail_in_folder = Some(("INBOX".into(), "examine", vec![1]));
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 0, 0));
        assert_eq!(
            src.calls("examine").len(),
            2,
            "examined once in the text stage"
        );
        assert!(src.calls("fetch_parts").is_empty());
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM index_queue WHERE stage = 'text' AND attempts = 0"
            ),
            3
        );
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 0, 3, 0));
    }

    #[tokio::test]
    async fn panic_while_decoding_is_charged_to_that_mail_only() {
        fn panicky(raw: &[(PartInfo, Vec<u8>)]) -> String {
            if raw.iter().any(|(_, b)| b == b"text 2") {
                panic!("decoder bug on text 2");
            }
            decode_text(raw)
        }
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        e.decoder = panicky;
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r, report(1, 3, 2, 1));
        assert_eq!(count(&db, WITH_BODY), 2);
        let err: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT last_error FROM index_queue WHERE stage = 'text' AND attempts = 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(err, DECODE_FAILED);
    }

    #[tokio::test]
    async fn text_budget_ends_the_cycle_and_reports_more_pending() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1500))]);
        let (db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.texts_fetched, TEXT_BUDGET);
        assert!(r.more_pending);
        // Newest first across the budget.
        let parts = src.calls("fetch_parts");
        assert_eq!(parts[0], "fetch_parts:1500");
        assert_eq!(parts[999], "fetch_parts:501");
        let r = cycle(&mut e).await.unwrap();
        assert_eq!(r.texts_fetched, 500);
        assert!(!r.more_pending);
        assert_eq!(count(&db, WITH_BODY), 1500);
    }

    #[tokio::test]
    async fn exactly_the_budget_reports_nothing_pending() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=TEXT_BUDGET))]);
        let (_db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!((r.texts_fetched, r.more_pending), (TEXT_BUDGET, false));
    }

    #[tokio::test]
    async fn skipped_entries_alone_do_not_count_as_pending() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=1001))]);
        // The text stage's examine fails: every entry is skipped, none is pending.
        src.state().fail_in_folder = Some(("INBOX".into(), "examine", vec![1]));
        let (_db, mut e) = setup(&src);
        let r = cycle(&mut e).await.unwrap();
        assert_eq!((r.texts_fetched, r.more_pending), (0, false));
    }

    #[tokio::test]
    async fn flags_are_reconciled_in_windows() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=12000))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        {
            let mut st = src.state();
            let f = st.folders.get_mut("INBOX").unwrap();
            f.mails.get_mut(&11000).unwrap().flags = vec!["\\Seen".into()];
            f.mails.remove(&3);
            f.mails.remove(&7000);
        }
        let before = src.calls("fetch_flags").len();
        cycle(&mut e).await.unwrap();
        assert_eq!(
            src.calls("fetch_flags")[before..],
            [
                "fetch_flags:1..=5000",
                "fetch_flags:5001..=10000",
                "fetch_flags:10001..=12000"
            ]
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 11998);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM message_locations WHERE flags <> '[]'"
            ),
            1
        );
        db.read(|c| {
            crate::db::testutil::assert_seen_matches_flags(c);
            Ok(())
        })
        .unwrap();
    }

    #[tokio::test]
    async fn flag_windows_skip_empty_uid_stretches() {
        let src = FakeSource::with(vec![("INBOX", inbox([1, 100_000]))]);
        let (_db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        cycle(&mut e).await.unwrap();
        assert_eq!(
            src.calls("fetch_flags"),
            ["fetch_flags:1..=5000", "fetch_flags:100000..=100000"]
        );
    }

    #[tokio::test]
    async fn readded_account_is_synced_again() {
        let src = FakeSource::with(vec![("INBOX", inbox(1..=3))]);
        let (db, mut e) = setup(&src);
        cycle(&mut e).await.unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 3);
        db.write(|c| accounts::delete(c, e.account_id)).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM messages"), 0);
        let acc = db
            .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        let mut e2 = SyncEngine::new(db.clone(), src.clone(), acc);
        let r = cycle(&mut e2).await.unwrap();
        assert_eq!(r.headers_fetched, 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM message_locations"), 3);
        assert_eq!(count(&db, WITH_BODY), 3);
    }
}
