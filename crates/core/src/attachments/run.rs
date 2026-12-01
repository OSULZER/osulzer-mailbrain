//! Shared extraction steps of the background stage and on-demand access: decoding, the
//! hardened extraction runner and storing the text with its chunks.
//!
//! Attachments are untrusted: the extractor runs on a dedicated, detached thread under
//! `catch_unwind` and a timeout. A timed-out extraction is final; while its thread still
//! runs, no further extraction of the same bytes (content hash) is started anywhere.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use tokio::sync::oneshot;

use crate::attachments::extract::{DocKind, ExtractError};
use crate::db::attachments::{self, Attachment, AttachmentStatus};
use crate::db::chunks;
use crate::db::messages::{self, IndexSource};
use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_EMBED, STAGE_EXTRACT};
use crate::index::chunk::{chunk_text, context_line};
use crate::mail::parts::decode_transfer;
use crate::util::{sha256_hex, unix_now};
use crate::Db;

/// Time one extraction may take before the attachment is charged.
pub const EXTRACT_TIMEOUT: Duration = Duration::from_secs(60);

/// Fixed queue error for an attachment that could not be fetched or read.
pub(crate) const UNREADABLE: &str = "Anhang nicht lesbar";

/// Upper bound of an attachment chunk's context line.
const MAX_CONTEXT_CHARS: usize = 300;

/// Extracts the text of one document (`extract::extract_text`; replaced in tests).
pub(crate) type Extractor = fn(DocKind, &[u8], Option<&str>) -> Result<String, ExtractError>;

/// Outcome of reading an attachment's text.
#[derive(Debug)]
pub(crate) enum Read {
    /// Text and content hash.
    Text(String, String),
    /// Failed before the extractor started (e.g. hashing): not charged yet.
    Unreadable,
    /// The extractor failed or panicked; its attempt was charged before it started.
    Charged,
    /// The extraction timed out (or the same bytes still hang elsewhere): final.
    Hung,
}

/// Content hashes whose extraction thread still runs after a timeout, with the number of such
/// threads. While a hash is listed no further extraction of those bytes is started.
static HUNG: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Mutex::default);

fn hung() -> std::sync::MutexGuard<'static, HashMap<String, usize>> {
    HUNG.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hung extraction threads at which no new extraction starts: each one keeps a CPU core and
/// its memory until it ends, which may be never.
pub const MAX_HUNG_THREADS: usize = 4;

/// The cap new engines and services start with. Hung threads are counted per process and
/// unit tests run in parallel, so in unit tests only a test that sets the cap itself pauses.
pub(crate) const DEFAULT_MAX_HUNG: usize = if cfg!(test) {
    usize::MAX
} else {
    MAX_HUNG_THREADS
};

/// Extraction threads of this process that still run after their timeout.
pub(crate) fn hung_threads() -> usize {
    hung().values().sum()
}

/// True when `max` or more extraction threads hang: nothing new is extracted until the app
/// restarts (background stage: entries stay due, nothing is charged).
pub(crate) fn extraction_paused(max: usize) -> bool {
    hung_threads() >= max
}

/// Runs blocking database work off the async executor.
pub(crate) async fn db_task<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&Db) -> crate::Result<T> + Send + 'static,
) -> crate::Result<T> {
    db.off_thread(f)
        .await
        .map_err(|_| crate::Error::Internal("database task failed".into()))?
}

/// Undoes the transfer encoding off the executor, consuming the raw bytes. `None` if the
/// encoding is broken or decoding panicked: the attachment is unreadable, its undecoded bytes
/// are never used in its place.
pub(crate) async fn decode(encoding: Option<String>, raw: Vec<u8>) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || decode_transfer(raw, encoding.as_deref()).ok())
        .await
        .ok()
        .flatten()
}

/// Hashes the decoded bytes, then reuses the text of a `done` attachment with the same hash
/// or extracts it with the hardened runner. Before the extractor starts, one attempt is
/// charged in its own committed transaction (`precharge`), so a file that kills the process
/// is still counted.
pub(crate) async fn read_text(
    db: &Db,
    extractor: Extractor,
    timeout: Duration,
    att: &Attachment,
    kind: DocKind,
    bytes: Vec<u8>,
) -> crate::Result<Read> {
    let charset = att.charset.clone();
    let hashed = tokio::task::spawn_blocking(move || {
        let hash = sha256_hex(&bytes);
        (bytes, hash)
    })
    .await;
    let Ok((bytes, hash)) = hashed else {
        return Ok(Read::Unreadable);
    };
    let h = hash.clone();
    let known = db_task(db, move |db| {
        db.read(|c| attachments::done_text_by_hash(c, &h))
    })
    .await?;
    if let Some(text) = known {
        return Ok(Read::Text(text, hash));
    }
    if hung().contains_key(&hash) {
        return Ok(Read::Hung);
    }
    let (id, status) = (att.id, att.status);
    db_task(db, move |db| {
        db.write(|tx| precharge(tx, id, status, unix_now()))
    })
    .await?;
    Ok(
        match run_extraction(extractor, timeout, kind, bytes, charset, hash).await {
            Read::Unreadable => Read::Charged,
            other => other,
        },
    )
}

/// Runs the extractor on a dedicated, detached thread (never tokio's blocking pool, so a hung
/// extraction neither starves database work nor delays runtime shutdown) under `timeout`.
/// A thread that times out is listed in `HUNG` until it ends.
pub(crate) async fn run_extraction(
    extractor: Extractor,
    timeout: Duration,
    kind: DocKind,
    bytes: Vec<u8>,
    charset: Option<String>,
    hash: String,
) -> Read {
    if hung().contains_key(&hash) {
        return Read::Hung;
    }
    // `timed_out` is only read and written under the `HUNG` lock.
    let timed_out = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let (tx, rx) = oneshot::channel();
    let (t, f, h) = (timed_out.clone(), finished.clone(), hash.clone());
    let spawned = std::thread::Builder::new()
        .name("mailbrain-extract".into())
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                extractor(kind, &bytes, charset.as_deref())
            }));
            let _ = tx.send(result);
            let mut set = hung();
            f.store(true, Ordering::SeqCst);
            if t.load(Ordering::SeqCst) {
                if let Some(n) = set.get_mut(&h) {
                    *n -= 1;
                    if *n == 0 {
                        set.remove(&h);
                    }
                }
            }
        });
    if spawned.is_err() {
        return Read::Unreadable;
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(Ok(text)))) => Read::Text(text, hash),
        // Parse error, panic, or a dropped sender (a panic that escaped).
        Ok(_) => Read::Unreadable,
        Err(_) => {
            let mut set = hung();
            if !finished.load(Ordering::SeqCst) {
                timed_out.store(true, Ordering::SeqCst);
                *set.entry(hash).or_insert(0) += 1;
            }
            Read::Hung
        }
    }
}

/// `"Anhang: {filename} | {context line}"`, whitespace-collapsed, at most 300 chars.
pub(crate) fn attachment_context(filename: Option<&str>, src: Option<&IndexSource>) -> String {
    let name = filename
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("(ohne Name)");
    let line = src.map_or_else(String::new, |s| {
        context_line(
            s.subject.as_deref(),
            s.from_name.as_deref(),
            s.from_addr.as_deref(),
            s.date,
        )
    });
    let full = if line.is_empty() {
        format!("Anhang: {name}")
    } else {
        format!("Anhang: {name} | {line}")
    };
    let one_line = full.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = one_line.chars().take(MAX_CONTEXT_CHARS).collect();
    capped.trim_end().to_string()
}

/// Stores text and chunks, completes `extract` and queues `embed`. Call inside one write
/// transaction. No-op for an attachment deleted meanwhile.
pub(crate) fn store_text(
    tx: &Connection,
    att: &Attachment,
    text: &str,
    hash: &str,
    now: i64,
) -> crate::Result<()> {
    let id = att.id;
    if attachments::get(tx, id)?.is_none() {
        // Deleted meanwhile (together with its queue rows).
        return Ok(());
    }
    let src = messages::index_source(tx, att.message_id)?;
    let context = attachment_context(att.filename.as_deref(), src.as_ref());
    // Without text (e.g. an image-only PDF) there is nothing to embed.
    let texts = if text.is_empty() {
        vec![]
    } else {
        chunk_text(text)
    };
    attachments::set_done(tx, id, text, Some(hash), now)?;
    chunks::replace_for_attachment(tx, id, att.message_id, &context, &texts)?;
    queue::complete(tx, "attachment", id, STAGE_EXTRACT)?;
    if !texts.is_empty() {
        let date = src.and_then(|s| s.date).unwrap_or(0);
        queue::enqueue_prio(tx, "attachment", id, STAGE_EMBED, date)?;
    }
    Ok(())
}

/// Persists one attempt before an extractor starts (call in its own write transaction, so
/// it is committed first). A file that kills the process (a failed allocation aborts, which
/// `catch_unwind` cannot stop) is then charged anyway and reaches `failed` after
/// `MAX_ATTEMPTS` restarts instead of being retried forever. `store_text` completes the entry
/// on success. A `pending` attachment is charged on its extract entry (created if missing);
/// `skipped_size` has a single on-demand attempt, so it is `failed` until its text is stored.
pub(crate) fn precharge(
    tx: &Connection,
    id: i64,
    status: AttachmentStatus,
    now: i64,
) -> crate::Result<()> {
    if status == AttachmentStatus::Pending {
        tx.execute(
            "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
             SELECT 'attachment', a.id, ?2, COALESCE(m.date, 0)
             FROM attachments a JOIN messages m ON m.id = a.message_id WHERE a.id = ?1",
            rusqlite::params![id, STAGE_EXTRACT],
        )?;
        charge(tx, id, now)
    } else {
        attachments::set_status(tx, id, AttachmentStatus::Failed)
    }
}

/// Charges one failed extraction attempt (fixed error text, never content); the last allowed
/// attempt marks the attachment `failed`. Call inside one write transaction.
pub(crate) fn charge(tx: &Connection, id: i64, now: i64) -> crate::Result<()> {
    queue::fail(tx, "attachment", id, STAGE_EXTRACT, UNREADABLE, now)?;
    let attempts = queue::attempts(tx, "attachment", id, STAGE_EXTRACT)?;
    if attempts.is_some_and(|n| n >= MAX_ATTEMPTS) {
        attachments::set_status(tx, id, AttachmentStatus::Failed)?;
    }
    Ok(())
}
