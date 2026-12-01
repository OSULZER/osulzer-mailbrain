//! Index stage (cleaned text, content hash, thread and chunks for one mail), embed stage
//! (chunk vectors into the vector store) and the service loop running both.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use rusqlite::{params, Connection, OptionalExtension};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::db::queue::{self, STAGE_EMBED, STAGE_INDEX};
use crate::db::{attachments, chunks, messages, threads};
use crate::index::chunk::{attachment_names_suffix, chunk_text, context_line};
use crate::index::embed::{EmbedError, SharedEmbedder};
use crate::index::vectors::{VectorError, VectorRow, VectorStore};
use crate::mail::clean::{clean_text, content_hash, is_forward_subject};
use crate::util::unix_now;
use crate::{Db, Result};

pub const INDEX_BATCH: u32 = 200;
/// Chunks per embedder call.
pub const EMBED_CHUNKS: usize = 64;
/// Queue objects (messages and attachments) per embed round, then the index stage runs again.
pub const EMBED_BUDGET: u32 = 500;
pub const IDLE_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum StageError {
    /// Model or vector store cannot be used right now; nothing was charged.
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error(transparent)]
    Core(#[from] crate::Error),
}

/// Fixed error text for a failed embed batch: never carries mail content.
const EMBED_FAILED: &str = "Embedding fehlgeschlagen";
const TOMBSTONE_BATCH: u32 = 500;
/// `store.maintain()` runs every this many rounds (and whenever the queue runs empty).
const MAINTAIN_EVERY: u64 = 20;
const META_MODEL: &str = "embedding_model";
const META_DIM: &str = "embedding_dim";

type StageResult<T> = std::result::Result<T, StageError>;

/// Runs blocking database work off the async executor.
pub(crate) async fn blocking<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&Db) -> Result<T> + Send + 'static,
) -> Result<T> {
    db.off_thread(f)
        .await
        .map_err(|_| crate::Error::Internal("database task failed".into()))?
}

fn get_meta(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?,
    )
}

fn set_meta(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Queues `embed` for every message and attachment with chunks, with fresh attempts
/// (model change).
fn requeue_all_for_embed(c: &Connection) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
         SELECT 'message', m.id, ?1, COALESCE(m.date, 0) FROM messages m
         WHERE EXISTS (SELECT 1 FROM chunks c
                       WHERE c.message_id = m.id AND c.attachment_id IS NULL)",
        [STAGE_EMBED],
    )?;
    c.execute(
        "INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
         SELECT 'attachment', a.id, ?1, COALESCE(m.date, 0)
         FROM attachments a JOIN messages m ON m.id = a.message_id
         WHERE EXISTS (SELECT 1 FROM chunks c WHERE c.attachment_id = a.id)",
        [STAGE_EMBED],
    )?;
    c.execute(
        "UPDATE index_queue SET attempts = 0, next_attempt_at = 0, last_error = NULL
         WHERE stage = ?1",
        [STAGE_EMBED],
    )?;
    Ok(())
}

/// A queue object: `(object_type, object_id)`, `message` or `attachment`.
type ObjectKey = (String, i64);

/// A message or attachment due for the embed stage with what its vector rows need.
struct Pending {
    key: ObjectKey,
    /// Account of the (parent) message's lowest location id; `None` without any location.
    account_id: Option<i64>,
    date: i64,
    sender: String,
    chunks: Vec<chunks::Chunk>,
}

/// `None` when the object (or the attachment's message) is gone. Body chunks for a message,
/// the attachment's chunks for an attachment; date, sender and account come from the message.
fn load_pending(c: &Connection, key: &ObjectKey) -> Result<Option<Pending>> {
    let (id, chunks) = match key.0.as_str() {
        "message" => (key.1, chunks::for_message(c, key.1)?),
        "attachment" => match attachments::get(c, key.1)? {
            Some(a) => (a.message_id, chunks::for_attachment(c, key.1)?),
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    let head: Option<(Option<i64>, Option<String>, Option<i64>)> = c
        .query_row(
            "SELECT m.date, m.from_addr,
                    (SELECT f.account_id FROM message_locations l
                     JOIN folders f ON f.id = l.folder_id
                     WHERE l.message_id = m.id ORDER BY l.id LIMIT 1)
             FROM messages m WHERE m.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((date, sender, account_id)) = head else {
        return Ok(None);
    };
    Ok(Some(Pending {
        key: key.clone(),
        account_id,
        date: date.unwrap_or(0),
        sender: sender.unwrap_or_default(),
        chunks,
    }))
}

/// Drains vector tombstones. A `Failed` delete leaves them for the next round.
async fn drain_tombstones(db: &Db, store: &dyn VectorStore) -> StageResult<bool> {
    let mut deleted = false;
    loop {
        let ids = blocking(db, |db| {
            db.read(|c| chunks::take_tombstones(c, TOMBSTONE_BATCH))
        })
        .await?;
        if ids.is_empty() {
            return Ok(deleted);
        }
        match store.delete(&ids).await {
            Ok(()) => {}
            Err(VectorError::Unavailable(e)) => return Err(StageError::Unavailable(e)),
            Err(VectorError::Failed(_)) => return Ok(deleted),
        }
        blocking(db, move |db| {
            db.write(|tx| chunks::clear_tombstones(tx, &ids))
        })
        .await?;
        deleted = true;
    }
}

/// Resets the store and requeues everything when the model (or its dimension) changed.
async fn ensure_model(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
) -> StageResult<()> {
    let (model, dim) = (embedder.model_id(), embedder.dim().to_string());
    let stored = blocking(db, |db| {
        db.read(|c| Ok((get_meta(c, META_MODEL)?, get_meta(c, META_DIM)?)))
    })
    .await?;
    let first_run = match &stored {
        (Some(m), Some(d)) if *m == model && *d == dim => return Ok(()),
        (None, None) => true,
        _ => false,
    };
    let unavailable = |e: VectorError| StageError::Unavailable(e.to_string());
    // First run: vectors can only be left over from an older database; chunk ids restart there.
    if !first_run || store.count().await.map_err(unavailable)? > 0 {
        store.reset().await.map_err(unavailable)?;
    }
    blocking(db, move |db| {
        db.write(|tx| {
            if !first_run {
                requeue_all_for_embed(tx)?;
            }
            set_meta(tx, META_MODEL, &model)?;
            set_meta(tx, META_DIM, &dim)
        })
    })
    .await?;
    Ok(())
}

/// Part of the model check, run once per start: when the store is empty although
/// embeddable chunks exist (store directory lost, table recreated) and no embedding is
/// pending, every message with chunks is queued for `embed` again. Returns whether it did.
/// A model change is left to `ensure_model`.
pub(crate) async fn requeue_lost_vectors(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
) -> StageResult<bool> {
    let (model, dim) = (embedder.model_id(), embedder.dim().to_string());
    let lost = blocking(db, move |db| {
        db.read(|c| {
            let same_model = get_meta(c, META_MODEL)?.as_deref() == Some(model.as_str())
                && get_meta(c, META_DIM)?.as_deref() == Some(dim.as_str());
            let chunks_without_pending: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM chunks c JOIN message_locations l
                                  ON l.message_id = c.message_id)
                    AND NOT EXISTS (SELECT 1 FROM index_queue
                                    WHERE stage = ?1 AND attempts < ?2)",
                params![STAGE_EMBED, queue::MAX_ATTEMPTS],
                |r| r.get(0),
            )?;
            Ok(same_model && chunks_without_pending)
        })
    })
    .await?;
    if !lost
        || store
            .count()
            .await
            .map_err(|e| StageError::Unavailable(e.to_string()))?
            > 0
    {
        return Ok(false);
    }
    blocking(db, |db| db.write(|tx| requeue_all_for_embed(tx))).await?;
    Ok(true)
}

/// Charges every object of the batch with one failed attempt.
async fn charge(db: &Db, keys: Vec<ObjectKey>, now: i64) -> StageResult<()> {
    blocking(db, move |db| {
        db.write(|tx| {
            for (t, id) in &keys {
                queue::fail(tx, t, *id, STAGE_EMBED, EMBED_FAILED, now)?;
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}

async fn complete_all(db: &Db, keys: Vec<ObjectKey>) -> StageResult<()> {
    blocking(db, move |db| {
        db.write(|tx| {
            for (t, id) in &keys {
                queue::complete(tx, t, *id, STAGE_EMBED)?;
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}

/// Embeds all chunks of `msgs` (in calls of at most `EMBED_CHUNKS`) and upserts them.
/// `Ok(false)` when the embedder or the store failed for this data; nothing is written
/// to the database.
async fn embed_and_store(
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    msgs: &[Pending],
) -> StageResult<bool> {
    let texts: Vec<String> = msgs
        .iter()
        .flat_map(|p| p.chunks.iter())
        .map(|c| format!("{}\n{}", c.context, c.text))
        .collect();
    let mut vectors = Vec::with_capacity(texts.len());
    for part in texts.chunks(EMBED_CHUNKS) {
        match embedder.embed_passages(part.to_vec()).await {
            Ok(v) => vectors.extend(v),
            Err(EmbedError::Unavailable(e)) => return Err(StageError::Unavailable(e)),
            Err(EmbedError::Failed(_)) => return Ok(false),
        }
    }
    let rows: Vec<VectorRow> = msgs
        .iter()
        .flat_map(|p| p.chunks.iter().map(move |c| (p, c)))
        .zip(vectors)
        .map(|((p, c), vector)| VectorRow {
            chunk_id: c.id,
            vector,
            // embeddable messages always have a location
            account_id: p.account_id.unwrap_or_default(),
            date: p.date,
            sender: p.sender.clone(),
        })
        .collect();
    match store.upsert(rows).await {
        Ok(()) => Ok(true),
        Err(VectorError::Unavailable(e)) => Err(StageError::Unavailable(e)),
        Err(VectorError::Failed(_)) => Ok(false),
    }
}

/// Fixed text embedded to tell a broken model from broken mails.
const PROBE: &str = "Mailbrain";

/// True when the model embeds a fixed text and the store answers: failures of mails are
/// then caused by the mails.
async fn pipeline_works(embedder: &SharedEmbedder, store: &dyn VectorStore) -> bool {
    embedder.embed_passages(vec![PROBE.into()]).await.is_ok() && store.count().await.is_ok()
}

/// Embeds and upserts the batch, then completes its messages. When the batch fails, each
/// message is retried alone and only those that fail alone are charged. When every message
/// fails, nobody is charged and the round ends (`Unavailable`) unless the model and the store
/// demonstrably work: then the mails are at fault and are charged, so a batch of broken mails
/// that sorts first cannot block the stage for good.
async fn embed_batch(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    batch: Vec<Pending>,
    now: i64,
) -> StageResult<()> {
    let keys: Vec<ObjectKey> = batch.iter().map(|p| p.key.clone()).collect();
    // Upsert before completing: a crash in between only repeats an idempotent upsert.
    if embed_and_store(embedder, store, &batch).await? {
        return complete_all(db, keys).await;
    }
    let mut failed = Vec::new();
    if batch.len() == 1 {
        failed = keys;
    } else {
        for p in &batch {
            if embed_and_store(embedder, store, std::slice::from_ref(p)).await? {
                complete_all(db, vec![p.key.clone()]).await?;
            } else {
                failed.push(p.key.clone());
            }
        }
    }
    if failed.len() == batch.len() && !pipeline_works(embedder, store).await {
        return Err(StageError::Unavailable(
            "every message of the batch failed".into(),
        ));
    }
    charge(db, failed, now).await
}

/// Groups objects into batches of up to `EMBED_CHUNKS` chunks without splitting an object;
/// an object with more chunks forms a batch of its own.
fn batches(pending: Vec<Pending>) -> Vec<Vec<Pending>> {
    let mut out: Vec<Vec<Pending>> = Vec::new();
    let mut cur: Vec<Pending> = Vec::new();
    let mut n = 0;
    for p in pending {
        if !cur.is_empty() && n + p.chunks.len() > EMBED_CHUNKS {
            out.push(std::mem::take(&mut cur));
            n = 0;
        }
        n += p.chunks.len();
        cur.push(p);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// One embed round; `on_batch` runs after every handled batch.
async fn embed_round(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    now: i64,
    maintain_due: bool,
    on_batch: &(dyn Fn() + Sync),
) -> StageResult<u32> {
    let deleted = drain_tombstones(db, store).await?;
    ensure_model(db, embedder, store).await?;
    let loaded = blocking(db, move |db| {
        db.read(|c| {
            queue::next_due_objects(c, STAGE_EMBED, now, EMBED_BUDGET)?
                .into_iter()
                .map(|key| {
                    let p = load_pending(c, &key)?;
                    Ok((key, p))
                })
                .collect::<Result<Vec<_>>>()
        })
    })
    .await?;
    let mut handled = 0u32;
    let mut skip = Vec::new();
    let mut embeddable = Vec::new();
    for (key, p) in loaded {
        match p {
            Some(p) if p.account_id.is_some() && !p.chunks.is_empty() => embeddable.push(p),
            // gone, without location or without chunks: nothing to embed
            _ => skip.push(key),
        }
    }
    if !skip.is_empty() {
        handled += skip.len() as u32;
        complete_all(db, skip).await?;
        on_batch();
    }
    for batch in batches(embeddable) {
        let n = batch.len() as u32;
        embed_batch(db, embedder, store, batch, now).await?;
        handled += n;
        on_batch();
    }
    let ran_empty = (handled > 0 || deleted)
        && blocking(db, move |db| {
            db.read(|c| queue::next_due(c, STAGE_EMBED, now, 1))
        })
        .await?
        .is_empty();
    if maintain_due || ran_empty {
        // Housekeeping only: a failure here is retried on a later round.
        let _ = store.maintain().await;
    }
    Ok(handled)
}

/// One embed round. Returns the number of queue objects handled (charged failures included);
/// `Err(StageError::Unavailable)` when the model or the store cannot be used right now.
pub async fn run_embed_stage(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    now: i64,
) -> StageResult<u32> {
    embed_round(db, embedder, store, now, false, &|| {}).await
}

/// Everything the service loop needs.
struct Worker {
    db: Db,
    embedder: SharedEmbedder,
    store: Arc<dyn VectorStore>,
    changes: Arc<watch::Sender<u64>>,
}

impl Worker {
    fn bump(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Index stage until empty, then one embed round. `Ok(true)` when work was done.
    async fn pass(&self, rounds: &mut u64) -> StageResult<bool> {
        let mut worked = false;
        loop {
            let n = blocking(&self.db, |db| run_index_stage(db, unix_now())).await?;
            if n == 0 {
                break;
            }
            worked = true;
            self.bump();
        }
        *rounds += 1;
        let n = embed_round(
            &self.db,
            &self.embedder,
            self.store.as_ref(),
            unix_now(),
            rounds.is_multiple_of(MAINTAIN_EVERY),
            &|| self.bump(),
        )
        .await?;
        Ok(worked || n > 0)
    }
}

/// Once per start: exhausted `index` and `embed` entries get fresh attempts, so a failure
/// whose cause is gone now (model, disk) is retried. A genuinely broken mail costs
/// `MAX_ATTEMPTS` tries per start.
fn on_start(db: &Db) -> Result<()> {
    db.write(|tx| {
        for stage in [STAGE_INDEX, STAGE_EMBED] {
            queue::reset_exhausted(tx, stage)?;
        }
        Ok(())
    })
}

async fn run_loop(w: Worker, mut wake: watch::Receiver<u64>, cancel: CancellationToken) {
    let mut rounds = 0u64;
    let mut wake_open = true;
    // Failures here only skip the retry of old failures or the vector rebuild.
    let _ = blocking(&w.db, on_start).await;
    let _ = requeue_lost_vectors(&w.db, &w.embedder, w.store.as_ref()).await;
    loop {
        // Changes from now on wake the next wait.
        wake.borrow_and_update();
        // A panic in the pass must not end the loop.
        let pass = AssertUnwindSafe(w.pass(&mut rounds)).catch_unwind();
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            r = pass => r,
        };
        let idle = match outcome {
            Ok(Ok(true)) => continue,
            Ok(Ok(false)) => true,
            // Unavailable model/store, database error or panic: retry after IDLE_WAIT.
            Ok(Err(_)) | Err(_) => false,
        };
        w.embedder.unload_if_idle(Instant::now());
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            r = wake.changed(), if idle && wake_open => {
                if r.is_err() {
                    wake_open = false;
                }
            }
            () = tokio::time::sleep(IDLE_WAIT) => {}
        }
    }
}

/// Owns the background loop that runs the index and embed stages.
pub struct IndexService {
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
    changes: Arc<watch::Sender<u64>>,
}

impl IndexService {
    /// Spawns the loop: index stage until empty, then one embed round, repeat while work was done;
    /// otherwise wait for `wake` to change or `IDLE_WAIT`. Bumps its own change counter after each batch.
    pub fn start(
        db: Db,
        embedder: SharedEmbedder,
        store: Arc<dyn VectorStore>,
        wake: watch::Receiver<u64>,
    ) -> IndexService {
        let changes = Arc::new(watch::channel(0).0);
        let cancel = CancellationToken::new();
        let worker = Worker {
            db,
            embedder,
            store,
            changes: changes.clone(),
        };
        let task = tokio::spawn(run_loop(worker, wake, cancel.clone()));
        IndexService {
            cancel,
            task: Mutex::new(Some(task)),
            changes,
        }
    }

    /// Counter that increases after every handled index or embed batch.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Stops the loop and waits until it has ended. Idempotent.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

impl Drop for IndexService {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Fixed error text for a failed mail: never carries mail content.
const INDEX_FAILED: &str = "Text nicht verarbeitbar";

/// The whole index stage for one message, in the caller's transaction:
/// clean -> hash -> thread -> chunks -> complete `index` -> queue `embed`.
/// A missing message only completes the queue entry.
pub fn index_message(c: &Connection, message_id: i64) -> Result<()> {
    let Some(src) = messages::index_source(c, message_id)? else {
        return queue::complete(c, "message", message_id, STAGE_INDEX);
    };
    let is_forward = src.subject.as_deref().is_some_and(is_forward_subject);
    let clean = clean_text(src.body_text.as_deref().unwrap_or(""), is_forward);
    let hash = content_hash(&clean);
    messages::set_clean(c, message_id, &clean, hash.as_deref())?;
    threads::assign(c, message_id)?;
    let context = body_context(
        c,
        message_id,
        src.subject.as_deref(),
        src.from_name.as_deref(),
        src.from_addr.as_deref(),
        src.date,
    )?;
    chunks::replace_for_message(c, message_id, &context, &chunk_text(&clean))?;
    queue::complete(c, "message", message_id, STAGE_INDEX)?;
    queue::enqueue_prio(c, "message", message_id, STAGE_EMBED, src.date.unwrap_or(0))
}

/// The context line of a mail's body chunks: subject, sender, date and the attachment names
/// (inline images such as signature logos are no attachments).
fn body_context(
    c: &Connection,
    message_id: i64,
    subject: Option<&str>,
    from_name: Option<&str>,
    from_addr: Option<&str>,
    date: Option<i64>,
) -> Result<String> {
    let names: Vec<String> = attachments::for_message(c, message_id)?
        .into_iter()
        .filter(|a| !a.inline)
        .filter_map(|a| a.filename)
        .collect();
    Ok(context_line(subject, from_name, from_addr, date) + &attachment_names_suffix(&names))
}

/// Rewrites the context of the mail's existing body chunks after its attachment rows changed
/// (upgrade backfill), exactly as `index_message` would build it. An in-place update keeps
/// chunk ids and vectors (no tombstones, no re-embedding); the FTS index follows through the
/// update trigger. A mail without body chunks needs nothing: its later `index_message` builds
/// the context itself.
pub fn refresh_body_context(c: &Connection, message_id: i64) -> Result<()> {
    use rusqlite::OptionalExtension;
    type Head = (Option<String>, Option<String>, Option<String>, Option<i64>);
    let head: Option<Head> = c
        .query_row(
            "SELECT subject, from_name, from_addr, date FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((subject, from_name, from_addr, date)) = head else {
        return Ok(());
    };
    let context = body_context(
        c,
        message_id,
        subject.as_deref(),
        from_name.as_deref(),
        from_addr.as_deref(),
        date,
    )?;
    c.execute(
        "UPDATE chunks SET context = ?1
         WHERE message_id = ?2 AND attachment_id IS NULL AND context != ?1",
        rusqlite::params![context, message_id],
    )?;
    Ok(())
}

/// Messages per write transaction of the index stage: few commits, yet the writer lock is
/// released often enough for the sync engine and the MCP server.
const INDEX_GROUP: usize = 25;

/// Takes up to `INDEX_BATCH` due entries (newest first) and indexes them in transactions of
/// `INDEX_GROUP`; each message runs in a savepoint, so a failing one rolls back alone.
/// Returns how many were handled (failures included). Blocking: callers use `spawn_blocking`.
pub fn run_index_stage(db: &Db, now: i64) -> Result<u32> {
    run_index_stage_with(db, now, index_message)
}

/// `run_index_stage` with the per-message step injected (test hook for failures).
pub(crate) fn run_index_stage_with(
    db: &Db,
    now: i64,
    step: impl Fn(&Connection, i64) -> Result<()>,
) -> Result<u32> {
    let ids = db.read(|c| queue::next_due(c, STAGE_INDEX, now, INDEX_BATCH))?;
    for group in ids.chunks(INDEX_GROUP) {
        db.write(|tx| {
            for &id in group {
                tx.execute_batch("SAVEPOINT index_message")?;
                // Untrusted content: a panic is charged to this mail only.
                let outcome = catch_unwind(AssertUnwindSafe(|| step(tx, id)));
                if matches!(outcome, Ok(Ok(()))) {
                    tx.execute_batch("RELEASE index_message")?;
                } else {
                    tx.execute_batch("ROLLBACK TO index_message; RELEASE index_message")?;
                    queue::fail(tx, "message", id, STAGE_INDEX, INDEX_FAILED, now)?;
                }
            }
            Ok(())
        })?;
    }
    Ok(ids.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queue::{self, STAGE_EMBED, STAGE_INDEX};
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, chunks, folders, messages};
    use crate::Db;

    fn setup() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let f = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                folders::upsert(c, a, "INBOX", None)
            })
            .unwrap();
        (db, f)
    }

    /// A message with subject/body, queued for the index stage with priority = date.
    fn queued(db: &Db, f: i64, key: &str, uid: u32, date: i64, body: Option<&str>) -> i64 {
        db.write(|c| {
            let id = add_msg(c, key, date, f, uid);
            c.execute(
                "UPDATE messages SET subject = 'Termin', from_addr = 'eva@x.de',
                   from_name = 'Eva', body_text = ?1 WHERE id = ?2",
                rusqlite::params![body, id],
            )?;
            queue::enqueue_prio(c, "message", id, STAGE_INDEX, date)?;
            Ok(id)
        })
        .unwrap()
    }

    fn row<T: rusqlite::types::FromSql>(db: &Db, sql: &str, id: i64) -> T {
        db.read(|c| Ok(c.query_row(sql, [id], |r| r.get(0))?))
            .unwrap()
    }

    fn queue_rows(db: &Db, stage: &str) -> i64 {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM index_queue WHERE stage = ?1",
                [stage],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn index_message_writes_clean_text_hash_thread_and_chunks() {
        let (db, f) = setup();
        let id = queued(&db, f, "a", 1, 1773309600, Some("Passt.\n\n> alt"));
        db.write(|c| index_message(c, id)).unwrap();
        assert_eq!(
            row::<String>(&db, "SELECT clean_text FROM messages WHERE id = ?1", id),
            "Passt."
        );
        assert!(
            row::<Option<String>>(&db, "SELECT content_hash FROM messages WHERE id = ?1", id)
                .is_some()
        );
        assert!(
            row::<Option<i64>>(&db, "SELECT thread_id FROM messages WHERE id = ?1", id).is_some()
        );
        let ch = db.read(|c| chunks::for_message(c, id)).unwrap();
        assert_eq!(ch.len(), 1);
        assert!(
            ch[0].context.starts_with("Betreff: Termin"),
            "{}",
            ch[0].context
        );
        assert_eq!(ch[0].text, "Passt.");
        assert_eq!(queue_rows(&db, STAGE_INDEX), 0);
        assert_eq!(queue_rows(&db, STAGE_EMBED), 1);
        assert_eq!(
            row::<i64>(
                &db,
                "SELECT priority FROM index_queue WHERE stage = 'embed' AND object_id = ?1",
                id
            ),
            1773309600
        );
    }

    #[test]
    fn context_lists_attachment_filenames_and_fts_finds_them() {
        use crate::mail::model::PartInfo;
        let (db, f) = setup();
        let id = queued(&db, f, "a", 1, 10, Some("Anbei."));
        let part = PartInfo {
            part: "2".into(),
            mime_type: "application/pdf".into(),
            charset: None,
            encoding: Some("base64".into()),
            size: 100,
            filename: Some("rechnung.pdf".into()),
            is_attachment: true,
            disposition: None,
        };
        // a signature logo is no attachment and stays out of the list
        let logo = PartInfo {
            part: "3".into(),
            mime_type: "image/png".into(),
            filename: Some("image001.png".into()),
            disposition: Some("inline".into()),
            ..part.clone()
        };
        db.write(|c| {
            attachments::sync_for_message(c, id, &[part, logo], Some(10), 1_000_000, |_, _| true)?;
            index_message(c, id)
        })
        .unwrap();
        let ch = db.read(|c| chunks::for_message(c, id)).unwrap();
        assert!(
            ch[0].context.ends_with(" | Anhänge: rechnung.pdf"),
            "{}",
            ch[0].context
        );
        let hits: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH 'rechnung'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(hits, 1);
    }

    #[test]
    fn mail_that_cleans_to_empty_still_gets_one_chunk_and_no_hash() {
        let (db, f) = setup();
        let quoted = queued(&db, f, "a", 1, 10, Some("> nur zitiert"));
        let no_text = queued(&db, f, "b", 2, 20, None);
        for id in [quoted, no_text] {
            db.write(|c| index_message(c, id)).unwrap();
            assert_eq!(
                row::<String>(&db, "SELECT clean_text FROM messages WHERE id = ?1", id),
                ""
            );
            assert!(row::<Option<String>>(
                &db,
                "SELECT content_hash FROM messages WHERE id = ?1",
                id
            )
            .is_none());
            let ch = db.read(|c| chunks::for_message(c, id)).unwrap();
            assert_eq!(ch.len(), 1);
            assert_eq!(ch[0].text, "");
            assert!(ch[0].context.starts_with("Betreff: Termin"));
        }
        assert_eq!(queue_rows(&db, STAGE_EMBED), 2);
    }

    #[test]
    fn missing_message_only_completes_the_queue_entry() {
        let (db, _) = setup();
        db.write(|c| queue::enqueue_prio(c, "message", 999, STAGE_INDEX, 1))
            .unwrap();
        db.write(|c| index_message(c, 999)).unwrap();
        assert_eq!(queue_rows(&db, STAGE_INDEX), 0);
        assert_eq!(queue_rows(&db, STAGE_EMBED), 0);
    }

    #[test]
    fn reindex_replaces_chunks() {
        let (db, f) = setup();
        let id = queued(&db, f, "a", 1, 10, Some("Erster Text"));
        db.write(|c| index_message(c, id)).unwrap();
        let old = db.read(|c| chunks::for_message(c, id)).unwrap();
        db.write(|c| {
            messages::set_body_text(c, id, "Zweiter Text")?;
            queue::enqueue_prio(c, "message", id, STAGE_INDEX, 10)
        })
        .unwrap();
        db.write(|c| index_message(c, id)).unwrap();
        let new = db.read(|c| chunks::for_message(c, id)).unwrap();
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].text, "Zweiter Text");
        assert_ne!(new[0].id, old[0].id);
        assert_eq!(
            db.read(|c| chunks::take_tombstones(c, 10)).unwrap(),
            vec![old[0].id]
        );
    }

    #[test]
    fn run_index_stage_takes_newest_first_and_stops_at_the_batch() {
        let (db, f) = setup();
        let ids: Vec<i64> = (1..=250)
            .map(|i| queued(&db, f, &format!("k{i}"), i as u32, i, Some("Text")))
            .collect();
        assert_eq!(run_index_stage(&db, 0).unwrap(), 200);
        let left: Vec<i64> = db
            .read(|c| queue::next_due(c, STAGE_INDEX, 0, 1000))
            .unwrap();
        let mut left_sorted = left.clone();
        left_sorted.sort();
        let mut oldest = ids[..50].to_vec();
        oldest.sort();
        assert_eq!(left_sorted, oldest);
        assert_eq!(queue_rows(&db, STAGE_EMBED), 200);
        assert_eq!(run_index_stage(&db, 0).unwrap(), 50);
        assert_eq!(run_index_stage(&db, 0).unwrap(), 0);
    }

    #[test]
    fn run_index_stage_commits_in_groups() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        let f = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                folders::upsert(c, a, "INBOX", None)
            })
            .unwrap();
        let ids: Vec<i64> = (1..=60)
            .map(|i| queued(&db, f, &format!("k{i}"), i as u32, i, Some("Text")))
            .collect();
        let bad = ids[59 - 30]; // the 31st newest
        let seen = std::cell::RefCell::new(Vec::new());
        let n = run_index_stage_with(&db, 100, |c, id| {
            // committed so far, seen through a reader connection
            let committed: i64 = db.read(|r| {
                Ok(r.query_row(
                    "SELECT COUNT(*) FROM messages WHERE clean_text IS NOT NULL",
                    [],
                    |row| row.get(0),
                )?)
            })?;
            seen.borrow_mut().push(committed);
            if id == bad {
                c.execute(
                    "UPDATE messages SET clean_text = 'half' WHERE id = ?1",
                    [id],
                )?;
                return Err(crate::Error::Invalid("boom".into()));
            }
            index_message(c, id)
        })
        .unwrap();
        assert_eq!(n, 60);
        let seen = seen.into_inner();
        // newest first, 25 messages per transaction; the failing one rolls back alone
        assert_eq!(&seen[..26], &[[0; 25].as_slice(), &[25]].concat()[..]);
        assert_eq!(seen[50], 49);
        assert_eq!(charged(&db, bad).0, 1);
        assert_eq!(
            row::<Option<String>>(&db, "SELECT clean_text FROM messages WHERE id = ?1", bad),
            None
        );
        assert_eq!(queue_rows(&db, STAGE_EMBED), 59);
    }

    fn charged(db: &Db, id: i64) -> (i64, Option<String>) {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT attempts, last_error FROM index_queue
                 WHERE stage = 'index' AND object_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn a_failing_message_is_charged_and_the_batch_continues() {
        let (db, f) = setup();
        let ids: Vec<i64> = (1..=3)
            .map(|i| queued(&db, f, &format!("k{i}"), i as u32, i as i64, Some("Text")))
            .collect();
        let bad = ids[1];
        let n = run_index_stage_with(&db, 100, |c, id| {
            if id == bad {
                // leaves a partial write behind: it must be rolled back
                c.execute(
                    "UPDATE messages SET clean_text = 'half' WHERE id = ?1",
                    [id],
                )?;
                return Err(crate::Error::Invalid("boom with secret mail text".into()));
            }
            index_message(c, id)
        })
        .unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            charged(&db, bad),
            (1, Some("Text nicht verarbeitbar".to_string()))
        );
        assert_eq!(
            row::<Option<String>>(&db, "SELECT clean_text FROM messages WHERE id = ?1", bad),
            None
        );
        for id in [ids[0], ids[2]] {
            assert_eq!(
                row::<String>(&db, "SELECT clean_text FROM messages WHERE id = ?1", id),
                "Text"
            );
        }
        assert_eq!(queue_rows(&db, STAGE_EMBED), 2);
        // backed off: not due right after the failure
        assert_eq!(run_index_stage(&db, 100).unwrap(), 0);
    }

    #[test]
    fn a_panicking_message_is_charged_and_the_batch_continues() {
        let (db, f) = setup();
        let ids: Vec<i64> = (1..=3)
            .map(|i| queued(&db, f, &format!("k{i}"), i as u32, i as i64, Some("Text")))
            .collect();
        let bad = ids[2];
        let n = run_index_stage_with(&db, 100, |c, id| {
            if id == bad {
                panic!("cleaner bug");
            }
            index_message(c, id)
        })
        .unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            charged(&db, bad),
            (1, Some("Text nicht verarbeitbar".to_string()))
        );
        assert_eq!(queue_rows(&db, STAGE_EMBED), 2);
        // the database handle still works after the panic
        assert_eq!(queue_rows(&db, STAGE_INDEX), 1);
    }
}

#[cfg(test)]
mod embed_tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, folders};
    use crate::index::embed::{FakeProvider, SharedEmbedder};
    use crate::index::vectors::{MemoryStore, StoreFailure, VectorError, VectorFilter, VectorRow};

    const CTX: &str = "Betreff: Termin";
    const FAILED: &str = "Embedding fehlgeschlagen";

    struct Fx {
        db: Db,
        acc: i64,
        f: i64,
        provider: Arc<FakeProvider>,
        emb: SharedEmbedder,
        store: Arc<MemoryStore>,
    }

    fn fx() -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (acc, f) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                Ok((a, folders::upsert(c, a, "INBOX", None)?))
            })
            .unwrap();
        let provider = Arc::new(FakeProvider::new("fake-a"));
        Fx {
            db,
            acc,
            f,
            emb: SharedEmbedder::new(provider.clone()),
            provider,
            store: Arc::new(MemoryStore::default()),
        }
    }

    impl Fx {
        /// A located message with chunks, queued for the embed stage (priority = date).
        fn ready(&self, key: &str, uid: u32, date: i64, texts: &[&str]) -> i64 {
            let texts: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
            self.db
                .write(|c| {
                    let id = add_msg(c, key, date, self.f, uid);
                    chunks::replace_for_message(c, id, CTX, &texts)?;
                    queue::enqueue_prio(c, "message", id, STAGE_EMBED, date)?;
                    Ok(id)
                })
                .unwrap()
        }

        async fn round_at(&self, now: i64) -> std::result::Result<u32, StageError> {
            run_embed_stage(&self.db, &self.emb, self.store.as_ref(), now).await
        }

        async fn round(&self) -> std::result::Result<u32, StageError> {
            self.round_at(1000).await
        }

        /// `(attempts, last_error)` of the message's embed entry, if any.
        fn entry(&self, id: i64) -> Option<(i64, Option<String>)> {
            use rusqlite::OptionalExtension;
            self.db
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT attempts, last_error FROM index_queue
                         WHERE stage = 'embed' AND object_id = ?1",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?)
                })
                .unwrap()
        }

        fn embed_queue(&self) -> i64 {
            self.db
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM index_queue WHERE stage = 'embed'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap()
        }

        fn meta(&self, key: &str) -> Option<String> {
            use rusqlite::OptionalExtension;
            self.db
                .read(|c| {
                    Ok(
                        c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
                            .optional()?,
                    )
                })
                .unwrap()
        }

        async fn count(&self) -> u64 {
            self.store.count().await.unwrap()
        }
    }

    fn passage(text: &str) -> String {
        format!("passage: {CTX}\n{text}")
    }

    #[tokio::test]
    async fn embed_stage_writes_one_vector_per_chunk_with_metadata() {
        let fx = fx();
        let old = fx.ready("a", 1, 100, &["eins", "zwei"]);
        let new = fx.ready("b", 2, 200, &["drei"]);
        fx.db
            .write(|c| {
                c.execute(
                    "UPDATE messages SET from_addr = 'eva@x.de' WHERE id = ?1",
                    [new],
                )?;
                // a later location in another account does not change the row's account
                let a2 = accounts::insert(c, &new_account("b@x.de"), 1)?;
                let f2 = folders::upsert(c, a2, "INBOX", None)?;
                messages::upsert_location(c, new, f2, 7, &[], &[])
            })
            .unwrap();
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 3);
        assert_eq!(fx.embed_queue(), 0);
        assert_eq!(fx.meta("embedding_model").as_deref(), Some("fake-a"));
        assert_eq!(fx.meta("embedding_dim").as_deref(), Some("8"));
        // one call, newest mail first
        assert_eq!(
            fx.provider.calls(),
            vec![vec![passage("drei"), passage("eins"), passage("zwei")]]
        );
        let ch_old = fx.db.read(|c| chunks::for_message(c, old)).unwrap();
        let ch_new = fx.db.read(|c| chunks::for_message(c, new)).unwrap();
        let mut expected = vec![
            VectorRow {
                chunk_id: ch_old[0].id,
                vector: FakeProvider::vector(&format!("{CTX}\neins")),
                account_id: fx.acc,
                date: 100,
                sender: String::new(),
            },
            VectorRow {
                chunk_id: ch_old[1].id,
                vector: FakeProvider::vector(&format!("{CTX}\nzwei")),
                account_id: fx.acc,
                date: 100,
                sender: String::new(),
            },
            VectorRow {
                chunk_id: ch_new[0].id,
                vector: FakeProvider::vector(&format!("{CTX}\ndrei")),
                account_id: fx.acc,
                date: 200,
                sender: "eva@x.de".into(),
            },
        ];
        expected.sort_by_key(|r| r.chunk_id);
        assert_eq!(fx.store.rows(), expected);
        // the queue ran empty: housekeeping ran
        assert!(fx.store.maintains() >= 1);
        // nothing left to do
        assert_eq!(fx.round().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn message_without_date_gets_date_zero() {
        let fx = fx();
        let id = fx.ready("a", 1, 100, &["eins"]);
        fx.db
            .write(|c| {
                c.execute("UPDATE messages SET date = NULL WHERE id = ?1", [id])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(fx.round().await.unwrap(), 1);
        assert_eq!(fx.store.rows()[0].date, 0);
    }

    #[tokio::test]
    async fn tombstones_are_deleted_from_the_store() {
        let fx = fx();
        let id = fx.ready("a", 1, 100, &["eins", "zwei"]);
        fx.ready("b", 2, 200, &["drei"]);
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 3);
        fx.db
            .write(|c| {
                c.execute("DELETE FROM messages WHERE id = ?1", [id])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            fx.db
                .read(|c| chunks::take_tombstones(c, 10))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(fx.round().await.unwrap(), 0);
        assert_eq!(fx.count().await, 1);
        assert!(fx
            .db
            .read(|c| chunks::take_tombstones(c, 10))
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn tombstones_stay_while_the_store_is_unavailable() {
        let fx = fx();
        let id = fx.ready("a", 1, 100, &["eins"]);
        assert_eq!(fx.round().await.unwrap(), 1);
        fx.db
            .write(|c| {
                c.execute("DELETE FROM messages WHERE id = ?1", [id])?;
                Ok(())
            })
            .unwrap();
        fx.store.set_failure(Some(StoreFailure::Unavailable));
        assert!(matches!(fx.round().await, Err(StageError::Unavailable(_))));
        assert_eq!(
            fx.db
                .read(|c| chunks::take_tombstones(c, 10))
                .unwrap()
                .len(),
            1
        );
        fx.store.set_failure(None);
        fx.round().await.unwrap();
        assert_eq!(fx.count().await, 0);
    }

    #[tokio::test]
    async fn model_change_resets_the_store_and_requeues_everything() {
        let fx = fx();
        fx.ready("a", 1, 100, &["eins", "zwei"]);
        fx.ready("b", 2, 200, &["drei"]);
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.store.resets(), 0);

        let b = Arc::new(FakeProvider::new("fake-b"));
        let emb_b = SharedEmbedder::new(b.clone());
        let n = run_embed_stage(&fx.db, &emb_b, fx.store.as_ref(), 1000)
            .await
            .unwrap();
        assert_eq!(n, 2);
        assert_eq!(fx.store.resets(), 1);
        assert_eq!(fx.count().await, 3);
        assert_eq!(b.calls().concat().len(), 3);
        assert_eq!(fx.embed_queue(), 0);
        assert_eq!(fx.meta("embedding_model").as_deref(), Some("fake-b"));
        assert_eq!(fx.meta("embedding_dim").as_deref(), Some("8"));
        // same model again: no further reset
        run_embed_stage(&fx.db, &emb_b, fx.store.as_ref(), 1000)
            .await
            .unwrap();
        assert_eq!(fx.store.resets(), 1);
    }

    /// An attachment of message `msg` with chunks, queued for the embed stage.
    fn ready_attachment(fx: &Fx, msg: i64, texts: &[&str]) -> i64 {
        use crate::mail::model::PartInfo;
        let texts: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
        fx.db
            .write(|c| {
                let part = PartInfo {
                    part: "2".into(),
                    mime_type: "application/pdf".into(),
                    charset: None,
                    encoding: None,
                    size: 10,
                    filename: Some("a.pdf".into()),
                    is_attachment: true,
                    disposition: None,
                };
                attachments::sync_for_message(c, msg, &[part], Some(1), 1_000_000, |_, _| true)?;
                let id = attachments::for_message(c, msg)?[0].id;
                chunks::replace_for_attachment(c, id, msg, CTX, &texts)?;
                queue::enqueue_prio(c, "attachment", id, STAGE_EMBED, 1)?;
                Ok(id)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn attachment_chunks_get_the_parent_mails_account_date_and_sender() {
        let fx = fx();
        let msg = fx.ready("a", 1, 100, &["body"]);
        fx.db
            .write(|c| {
                c.execute(
                    "UPDATE messages SET from_addr = 'eva@x.de' WHERE id = ?1",
                    [msg],
                )?;
                Ok(())
            })
            .unwrap();
        let att = ready_attachment(&fx, msg, &["anhang eins", "anhang zwei"]);
        // the message and the attachment are two objects of the round
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 3);
        assert_eq!(fx.embed_queue(), 0);
        let ids: Vec<i64> = fx
            .db
            .read(|c| chunks::for_attachment(c, att))
            .unwrap()
            .iter()
            .map(|c| c.id)
            .collect();
        let rows: Vec<VectorRow> = fx
            .store
            .rows()
            .into_iter()
            .filter(|r| ids.contains(&r.chunk_id))
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| (r.account_id, r.date, r.sender.as_str()) == (fx.acc, 100, "eva@x.de")));
    }

    #[tokio::test]
    async fn bad_attachment_is_charged_under_its_own_key() {
        let fx = fx();
        let msg = fx.ready("a", 1, 100, &["body"]);
        let att = ready_attachment(&fx, msg, &["kaputt"]);
        fx.provider.set_fail_containing(Some("kaputt"));
        assert_eq!(fx.round().await.unwrap(), 2);
        let entry = |t: &str, id: i64| -> Option<i64> {
            use rusqlite::OptionalExtension;
            fx.db
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT attempts FROM index_queue
                         WHERE stage = 'embed' AND object_type = ?1 AND object_id = ?2",
                        rusqlite::params![t, id],
                        |r| r.get(0),
                    )
                    .optional()?)
                })
                .unwrap()
        };
        assert_eq!(entry("attachment", att), Some(1));
        assert_eq!(entry("message", msg), None);
    }

    #[tokio::test]
    async fn model_change_requeues_attachment_embeds() {
        let fx = fx();
        let msg = fx.ready("a", 1, 100, &["body"]);
        ready_attachment(&fx, msg, &["anhang"]);
        assert_eq!(fx.round().await.unwrap(), 2);
        let b = Arc::new(FakeProvider::new("fake-b"));
        let n = run_embed_stage(
            &fx.db,
            &SharedEmbedder::new(b.clone()),
            fx.store.as_ref(),
            1000,
        )
        .await
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(b.calls().concat().len(), 2);
        assert_eq!(fx.count().await, 2);
    }

    #[tokio::test]
    async fn lost_vectors_requeue_attachments_too() {
        let fx = fx();
        let msg = fx.ready("a", 1, 100, &["body"]);
        ready_attachment(&fx, msg, &["anhang"]);
        assert_eq!(fx.round().await.unwrap(), 2);
        fx.store.reset().await.unwrap();
        assert!(requeue_lost_vectors(&fx.db, &fx.emb, fx.store.as_ref())
            .await
            .unwrap());
        assert_eq!(fx.embed_queue(), 2);
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 2);
    }

    #[tokio::test]
    async fn deleted_attachment_is_completed_without_vector() {
        let fx = fx();
        let msg = fx.ready("a", 1, 100, &["body"]);
        let att = ready_attachment(&fx, msg, &["anhang"]);
        fx.db
            .write(|c| {
                // the delete trigger also drops the queue row: put one back
                c.execute("DELETE FROM attachments WHERE id = ?1", [att])?;
                queue::enqueue(c, "attachment", att, STAGE_EMBED)
            })
            .unwrap();
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.embed_queue(), 0);
        assert_eq!(fx.count().await, 1);
    }

    #[tokio::test]
    async fn model_change_also_requeues_exhausted_entries() {
        let fx = fx();
        let id = fx.ready("a", 1, 100, &["eins"]);
        fx.db
            .write(|c| {
                for _ in 0..queue::MAX_ATTEMPTS {
                    queue::fail(c, "message", id, STAGE_EMBED, FAILED, 0)?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(fx.round().await.unwrap(), 0);
        let b = Arc::new(FakeProvider::new("fake-b"));
        let n = run_embed_stage(&fx.db, &SharedEmbedder::new(b), fx.store.as_ref(), 1000)
            .await
            .unwrap();
        assert_eq!((n, fx.count().await), (1, 1));
    }

    #[tokio::test]
    async fn unavailable_model_charges_no_attempt() {
        let fx = fx();
        let a = fx.ready("a", 1, 100, &["eins"]);
        let b = fx.ready("b", 2, 200, &["zwei"]);
        fx.provider.set_fail_load(true);
        assert!(matches!(fx.round().await, Err(StageError::Unavailable(_))));
        assert_eq!(fx.entry(a), Some((0, None)));
        assert_eq!(fx.entry(b), Some((0, None)));
        fx.provider.set_fail_load(false);

        fx.store.set_failure(Some(StoreFailure::Unavailable));
        assert!(matches!(fx.round().await, Err(StageError::Unavailable(_))));
        assert_eq!(fx.entry(a), Some((0, None)));
        assert_eq!(fx.entry(b), Some((0, None)));
        fx.store.set_failure(None);

        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 2);
    }

    #[tokio::test]
    async fn systemic_failure_charges_nobody() {
        let fx = fx();
        let a = fx.ready("a", 1, 100, &["eins"]);
        let b = fx.ready("b", 2, 200, &["zwei"]);
        let lone: Vec<String> = (0..70).map(|i| format!("teil {i}")).collect();
        let lone_refs: Vec<&str> = lone.iter().map(String::as_str).collect();
        // more chunks than one call: a batch of its own
        let c = fx.ready("c", 3, 50, &lone_refs);
        // every embedding call fails: the model, not the mails
        fx.provider.set_fail_embed(true);
        assert!(matches!(
            fx.round_at(1000).await,
            Err(StageError::Unavailable(_))
        ));
        for id in [a, b, c] {
            assert_eq!(fx.entry(id), Some((0, None)));
        }
        fx.provider.set_fail_embed(false);

        // every store write fails as a data error: still nobody is charged
        fx.store.set_failure(Some(StoreFailure::Failed));
        assert!(matches!(
            fx.round_at(2000).await,
            Err(StageError::Unavailable(_))
        ));
        for id in [a, b, c] {
            assert_eq!(fx.entry(id), Some((0, None)));
        }
        fx.store.set_failure(None);
        assert_eq!(fx.count().await, 0);

        assert_eq!(fx.round_at(2000).await.unwrap(), 3);
        assert_eq!((fx.entry(a), fx.count().await), (None, 72));
    }

    #[tokio::test]
    async fn failed_batch_is_retried_per_message_and_only_the_bad_one_is_charged() {
        let fx = fx();
        let a = fx.ready("a", 1, 100, &["eins"]);
        let bad = fx.ready("b", 2, 200, &["kaputt"]);
        let c = fx.ready("c", 3, 300, &["drei"]);
        fx.provider.set_fail_containing(Some("kaputt"));
        assert_eq!(fx.round_at(1000).await.unwrap(), 3);
        assert_eq!(fx.entry(bad), Some((1, Some(FAILED.into()))));
        assert_eq!((fx.entry(a), fx.entry(c)), (None, None));
        assert_eq!(fx.count().await, 2);
        // backed off
        assert_eq!(fx.round_at(1000).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_lone_bad_message_is_charged_when_the_model_works() {
        let fx = fx();
        let bad = fx.ready("b", 2, 200, &["kaputt"]);
        fx.provider.set_fail_containing(Some("kaputt"));
        assert_eq!(fx.round_at(1000).await.unwrap(), 1);
        assert_eq!(fx.entry(bad), Some((1, Some(FAILED.into()))));
        // two bad messages in one batch, nothing else: both charged, not blocked forever
        let bad2 = fx.ready("c", 3, 300, &["auch kaputt"]);
        assert_eq!(fx.round_at(100_000).await.unwrap(), 2);
        assert_eq!(fx.entry(bad), Some((2, Some(FAILED.into()))));
        assert_eq!(fx.entry(bad2), Some((1, Some(FAILED.into()))));
    }

    #[tokio::test]
    async fn lost_vectors_are_requeued_once() {
        let fx = fx();
        let a = fx.ready("a", 1, 100, &["eins"]);
        fx.ready("b", 2, 200, &["zwei", "drei"]);
        assert_eq!(fx.round().await.unwrap(), 2);
        let check = || requeue_lost_vectors(&fx.db, &fx.emb, fx.store.as_ref());
        // vectors present: nothing to do
        assert!(!check().await.unwrap());
        // the store lost its vectors (deleted directory, recreated table)
        fx.store.reset().await.unwrap();
        // embedding still due: not lost, just not done yet
        fx.db
            .write(|c| queue::enqueue(c, "message", a, STAGE_EMBED))
            .unwrap();
        assert!(!check().await.unwrap());
        fx.db
            .write(|c| queue::complete(c, "message", a, STAGE_EMBED))
            .unwrap();
        assert!(check().await.unwrap());
        assert_eq!(fx.embed_queue(), 2);
        assert_eq!(fx.round().await.unwrap(), 2);
        assert_eq!(fx.count().await, 3);
    }

    #[tokio::test]
    async fn service_start_rebuilds_lost_vectors() {
        let fx = fx();
        fx.ready("a", 1, 100, &["eins"]);
        assert_eq!(fx.round().await.unwrap(), 1);
        fx.store.reset().await.unwrap();
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let svc = IndexService::start(fx.db.clone(), fx.emb.clone(), fx.store.clone(), wake_rx);
        let mut rx = svc.subscribe();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                rx.borrow_and_update();
                if fx.store.count().await.unwrap() == 1 {
                    return;
                }
                rx.changed().await.unwrap();
            }
        })
        .await
        .expect("lost vectors are rebuilt after a start");
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn service_start_resets_exhausted_index_and_embed_entries() {
        let fx = fx();
        let id = fx.ready("a", 1, 100, &["eins"]);
        let (text_only, index_only) = fx
            .db
            .write(|c| {
                let t = add_msg(c, "t", 50, fx.f, 2);
                let i = add_msg(c, "i", 60, fx.f, 3);
                queue::enqueue(c, "message", t, queue::STAGE_TEXT)?;
                queue::enqueue(c, "message", i, STAGE_INDEX)?;
                for _ in 0..queue::MAX_ATTEMPTS {
                    queue::fail(c, "message", id, STAGE_EMBED, FAILED, 0)?;
                    queue::fail(c, "message", t, queue::STAGE_TEXT, "e", 0)?;
                    queue::fail(c, "message", i, STAGE_INDEX, "e", 0)?;
                }
                Ok((t, i))
            })
            .unwrap();
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let svc = IndexService::start(fx.db.clone(), fx.emb.clone(), fx.store.clone(), wake_rx);
        let mut rx = svc.subscribe();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                rx.borrow_and_update();
                if fx.store.count().await.unwrap() == 2 {
                    return;
                }
                rx.changed().await.unwrap();
            }
        })
        .await
        .expect("exhausted entries are retried after a start");
        assert_eq!(fx.entry(id), None);
        assert_eq!(chunk_count(&fx.db, index_only), 1);
        // the stage-1 text entry keeps its exhausted attempts
        let text_attempts: i64 = fx
            .db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT attempts FROM index_queue WHERE stage = 'text' AND object_id = ?1",
                    [text_only],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(text_attempts, i64::from(queue::MAX_ATTEMPTS));
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn message_with_more_chunks_than_one_call_is_embedded_completely() {
        let fx = fx();
        let texts: Vec<String> = (0..150).map(|i| format!("teil {i}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let id = fx.ready("a", 1, 100, &refs);
        assert_eq!(fx.round().await.unwrap(), 1);
        assert_eq!(fx.count().await, 150);
        assert_eq!(fx.entry(id), None);
        // `embed_passages` calls, not the model's slices of them
        assert_eq!(fx.emb.passage_calls(), vec![64, 64, 22]);
    }

    #[tokio::test]
    async fn messages_are_not_split_across_calls() {
        let fx = fx();
        let forty: Vec<String> = (0..40).map(|i| format!("x {i}")).collect();
        let refs: Vec<&str> = forty.iter().map(String::as_str).collect();
        fx.ready("a", 1, 300, &refs);
        fx.ready("b", 2, 200, &refs);
        fx.ready("c", 3, 100, &["eins"]);
        assert_eq!(fx.round().await.unwrap(), 3);
        assert_eq!(fx.emb.passage_calls(), vec![40, 41]);
        assert_eq!(fx.count().await, 81);
    }

    #[tokio::test]
    async fn message_without_location_is_completed_without_vector() {
        let fx = fx();
        let id = fx
            .db
            .write(|c| {
                let (id, _) =
                    messages::upsert_message(c, &crate::db::testutil::new_message("lost", 100), 1)?;
                chunks::replace_for_message(c, id, CTX, &["eins".to_string()])?;
                queue::enqueue_prio(c, "message", id, STAGE_EMBED, 100)?;
                Ok(id)
            })
            .unwrap();
        assert_eq!(fx.round().await.unwrap(), 1);
        assert_eq!(fx.entry(id), None);
        assert_eq!(fx.count().await, 0);
        assert!(fx.provider.calls().is_empty());
    }

    /// Inserts a message with text, queued for the index stage.
    fn queue_for_index(db: &Db, f: i64, key: &str, uid: u32) -> i64 {
        db.write(|c| {
            let id = add_msg(c, key, 100, f, uid);
            messages::set_body_text(c, id, "Hallo Eva, der Termin passt.")?;
            queue::enqueue_prio(c, "message", id, STAGE_INDEX, 100)?;
            Ok(id)
        })
        .unwrap()
    }

    fn chunk_count(db: &Db, id: i64) -> usize {
        db.read(|c| chunks::for_message(c, id)).unwrap().len()
    }

    // Real time with short explicit timeouts: the loop does its work in `spawn_blocking`.
    #[tokio::test]
    async fn service_indexes_then_embeds_and_wakes_on_signal() {
        let fx = fx();
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let svc = IndexService::start(fx.db.clone(), fx.emb.clone(), fx.store.clone(), wake_rx);
        let mut rx = svc.subscribe();
        // let the first, empty pass finish so the loop is waiting
        tokio::time::sleep(Duration::from_millis(200)).await;
        let id = queue_for_index(&fx.db, fx.f, "a", 1);
        wake_tx.send_modify(|n| *n += 1);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                rx.borrow_and_update();
                if chunk_count(&fx.db, id) == 1 && fx.store.count().await.unwrap() == 1 {
                    return;
                }
                rx.changed().await.unwrap();
            }
        })
        .await
        .expect("indexed and embedded within the timeout");
        assert!(*rx.borrow() > 0);
        assert_eq!(fx.embed_queue(), 0);
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn service_shutdown_stops_the_loop() {
        let fx = fx();
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let svc = IndexService::start(fx.db.clone(), fx.emb.clone(), fx.store.clone(), wake_rx);
        tokio::time::sleep(Duration::from_millis(100)).await;
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .expect("shutdown returns");
        let id = queue_for_index(&fx.db, fx.f, "a", 1);
        wake_tx.send_modify(|n| *n += 1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(chunk_count(&fx.db, id), 0);
        // a second shutdown is harmless
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .unwrap();
    }

    /// Panics on the first `upsert`, then behaves like a `MemoryStore`.
    #[derive(Default)]
    struct PanicOnce {
        inner: MemoryStore,
        panicked: AtomicBool,
    }

    #[async_trait]
    impl VectorStore for PanicOnce {
        async fn upsert(&self, rows: Vec<VectorRow>) -> std::result::Result<(), VectorError> {
            if !self.panicked.swap(true, Ordering::SeqCst) {
                panic!("store bug");
            }
            self.inner.upsert(rows).await
        }
        async fn delete(&self, ids: &[i64]) -> std::result::Result<(), VectorError> {
            self.inner.delete(ids).await
        }
        async fn search(
            &self,
            v: &[f32],
            limit: usize,
            filter: VectorFilter,
        ) -> std::result::Result<Vec<(i64, f32)>, VectorError> {
            self.inner.search(v, limit, filter).await
        }
        async fn reset(&self) -> std::result::Result<(), VectorError> {
            self.inner.reset().await
        }
        async fn maintain(&self) -> std::result::Result<(), VectorError> {
            self.inner.maintain().await
        }
        async fn count(&self) -> std::result::Result<u64, VectorError> {
            self.inner.count().await
        }
    }

    // Paused time: the retry comes only after IDLE_WAIT (30 s), too long for real time.
    // Tokio does not auto-advance paused time while spawn_blocking work is running.
    #[tokio::test(start_paused = true)]
    async fn panic_in_the_loop_is_caught_and_retried_after_idle_wait() {
        let fx = fx();
        let store = Arc::new(PanicOnce::default());
        fx.ready("a", 1, 100, &["eins"]);
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let start = tokio::time::Instant::now();
        let svc = IndexService::start(fx.db.clone(), fx.emb.clone(), store.clone(), wake_rx);
        let mut rx = svc.subscribe();
        tokio::time::timeout(Duration::from_secs(300), async {
            loop {
                rx.borrow_and_update();
                if store.count().await.unwrap() == 1 {
                    return;
                }
                rx.changed().await.unwrap();
            }
        })
        .await
        .expect("retried after the panic");
        assert!(store.panicked.load(Ordering::SeqCst));
        assert!(start.elapsed() >= IDLE_WAIT, "{:?}", start.elapsed());
        svc.shutdown().await;
    }
}
