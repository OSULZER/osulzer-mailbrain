//! Embedding model behind a trait: lazy load, e5 prefixes, idle unload.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("model unavailable: {0}")]
    Unavailable(String),
    #[error("embedding failed: {0}")]
    Failed(String),
}

pub trait Embedder: Send {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;
}

pub trait EmbedderProvider: Send + Sync + 'static {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize;
    /// True when the model files are on disk (loading needs no network).
    fn is_cached(&self) -> bool;
    /// Largest cosine distance at which a query and a passage still count as related.
    fn max_distance(&self) -> f32;
    /// Size of the model files on disk once downloaded, in bytes; 0 when unknown.
    fn expected_bytes(&self) -> u64;
    /// Threads the model computes with.
    fn threads(&self) -> u32;
    /// Threads the next `load` uses; a loaded model keeps its count.
    fn set_threads(&self, n: u32);
    /// Blocking; may download the model.
    fn load(&self) -> Result<Box<dyn Embedder>, EmbedError>;
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Missing,
    Loading,
    Ready,
    Unloaded,
    Failed,
}

/// Drop the loaded model after this long without a call.
pub const IDLE_UNLOAD: Duration = Duration::from_secs(180);

/// A passage call embeds this many texts per model lock, so a query waits for one slice at
/// most, not for a whole index batch.
pub const QUERY_SLICE: usize = 8;

/// The loaded model, shared and serialized: loading and embedding run on a blocking thread
/// that holds the `model` lock, so the model is never dropped while a call is in flight.
#[derive(Clone)]
pub struct SharedEmbedder {
    inner: Arc<Inner>,
}

/// What `state()` reports, kept apart from the model lock so it never waits on a call.
#[derive(Clone, Copy)]
enum Status {
    /// Not loaded: `Missing` or `Unloaded`, depending on the files on disk.
    Idle,
    Loading,
    Ready,
    Failed,
}

struct Inner {
    provider: Arc<dyn EmbedderProvider>,
    model: Mutex<Option<Box<dyn Embedder>>>,
    status: Mutex<Status>,
    last_used: Mutex<Instant>,
    /// Set by `unload_now` while a call was in flight: the next call drops the model first.
    stale: AtomicBool,
    /// Queries queued for the model lock; a passage call lets them go first between slices.
    queries_waiting: AtomicUsize,
    /// Text count of every non-empty `embed_passages` call, for tests that check how
    /// callers split their work (the model itself only sees slices).
    #[cfg(test)]
    passage_calls: Mutex<Vec<usize>>,
}

/// Longest a passage call waits between two slices for queued queries.
const QUERY_PRIORITY_WAIT: Duration = Duration::from_secs(2);

/// One `embed_query` call's claim on `queries_waiting`, shared by the async caller and its
/// blocking task.
struct QueryTicket {
    /// Set when the caller stopped waiting (timeout, drop): the task embeds nothing.
    cancel: AtomicBool,
    /// Set once the ticket left `queries_waiting`, so it is counted down exactly once.
    released: AtomicBool,
}

impl QueryTicket {
    fn release(&self, inner: &Inner) {
        if !self.released.swap(true, Ordering::SeqCst) {
            inner.queries_waiting.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Marks the query abandoned when `embed_query` is dropped before its task got the lock.
struct AbandonOnDrop {
    inner: Arc<Inner>,
    ticket: Arc<QueryTicket>,
}

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        // After a finished call both are no-ops for the task.
        self.ticket.cancel.store(true, Ordering::SeqCst);
        self.ticket.release(&self.inner);
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn set_status(&self, s: Status) {
        *lock(&self.status) = s;
    }

    /// Blocking: embeds `texts` in slices of `QUERY_SLICE`, taking the model lock per slice;
    /// between slices queued queries go first. Vectors in input order; any failed slice
    /// fails the whole call.
    fn run_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        let mut vectors = Vec::with_capacity(texts.len());
        for (i, slice) in texts.chunks(QUERY_SLICE).enumerate() {
            if i > 0 {
                self.let_queries_go_first();
            }
            vectors.extend(self.run(&mut lock(&self.model), slice)?);
        }
        Ok(vectors)
    }

    /// Waits while a query is queued for the lock, at most `QUERY_PRIORITY_WAIT`.
    fn let_queries_go_first(&self) {
        let start = Instant::now();
        while self.queries_waiting.load(Ordering::SeqCst) > 0
            && start.elapsed() < QUERY_PRIORITY_WAIT
        {
            // Windows rounds this up to about one timer tick (roughly 15 ms).
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Blocking: takes the lock, then embeds the query unless its caller gave up meanwhile.
    fn run_query(
        &self,
        texts: &[String],
        ticket: &QueryTicket,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let mut slot = lock(&self.model);
        ticket.release(self);
        if ticket.cancel.load(Ordering::SeqCst) {
            return Err(EmbedError::Unavailable("query abandoned".into()));
        }
        self.run(&mut slot, texts)
    }

    /// Under the model lock: loads if needed, then embeds `texts` as given.
    fn run(
        &self,
        slot: &mut Option<Box<dyn Embedder>>,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if self.stale.swap(false, Ordering::SeqCst) {
            *slot = None;
        }
        if slot.is_none() {
            self.set_status(Status::Loading);
            match catch_unwind(AssertUnwindSafe(|| self.provider.load())) {
                Ok(Ok(model)) => {
                    *slot = Some(model);
                    self.set_status(Status::Ready);
                }
                Ok(Err(e)) => {
                    self.set_status(Status::Failed);
                    return Err(e);
                }
                Err(_) => {
                    self.set_status(Status::Failed);
                    return Err(EmbedError::Unavailable("model load panicked".into()));
                }
            }
        }
        let Some(model) = slot.as_mut() else {
            unreachable!("loaded above")
        };
        let out = catch_unwind(AssertUnwindSafe(|| model.embed(texts)));
        *lock(&self.last_used) = Instant::now();
        let vectors = match out {
            Ok(r) => r?,
            Err(_) => {
                // The model may be in a broken state: drop it, the next call loads again.
                *slot = None;
                self.set_status(Status::Idle);
                return Err(EmbedError::Failed("embedder panicked".into()));
            }
        };
        let dim = self.provider.dim();
        // a model that answers in the wrong shape is broken for every mail
        if vectors.len() != texts.len() || vectors.iter().any(|v| v.len() != dim) {
            return Err(EmbedError::Unavailable("unexpected vector shape".into()));
        }
        Ok(vectors)
    }
}

impl SharedEmbedder {
    pub fn new(provider: Arc<dyn EmbedderProvider>) -> Self {
        SharedEmbedder {
            inner: Arc::new(Inner {
                provider,
                model: Mutex::new(None),
                status: Mutex::new(Status::Idle),
                last_used: Mutex::new(Instant::now()),
                stale: AtomicBool::new(false),
                queries_waiting: AtomicUsize::new(0),
                #[cfg(test)]
                passage_calls: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn model_id(&self) -> String {
        self.inner.provider.model_id().to_string()
    }

    pub fn dim(&self) -> usize {
        self.inner.provider.dim()
    }

    /// See `EmbedderProvider::max_distance`.
    pub fn max_distance(&self) -> f32 {
        self.inner.provider.max_distance()
    }

    /// See `EmbedderProvider::expected_bytes`.
    pub fn expected_bytes(&self) -> u64 {
        self.inner.provider.expected_bytes()
    }

    /// See `EmbedderProvider::threads`.
    pub fn threads(&self) -> u32 {
        self.inner.provider.threads()
    }

    /// Changes the thread count and drops the model, so the next call loads with the new
    /// count. A call in flight may still embed its current slice with the old one; the rest of
    /// that call reloads the model with the new count. The same count changes nothing, so a
    /// repeated save does not throw away a loaded model.
    pub fn set_threads(&self, n: u32) {
        if self.inner.provider.threads() == n {
            return;
        }
        self.inner.provider.set_threads(n);
        self.unload_now();
    }

    /// Drops the loaded model now; while a call is in flight (or loading), the next call
    /// drops it before it embeds instead.
    pub fn unload_now(&self) {
        let mut slot = match self.inner.model.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.inner.stale.store(true, Ordering::SeqCst);
                return;
            }
        };
        self.inner.stale.store(false, Ordering::SeqCst);
        if slot.take().is_some() {
            self.inner.set_status(Status::Idle);
        }
    }

    pub fn state(&self) -> ModelState {
        let status = *lock(&self.inner.status);
        match status {
            Status::Idle if self.inner.provider.is_cached() => ModelState::Unloaded,
            Status::Idle => ModelState::Missing,
            Status::Loading => ModelState::Loading,
            Status::Ready => ModelState::Ready,
            Status::Failed => ModelState::Failed,
        }
    }

    async fn embed_raw(
        &self,
        work: impl FnOnce(&Inner) -> Result<Vec<Vec<f32>>, EmbedError> + Send + 'static,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || work(&inner))
            .await
            // the blocking task was cancelled (runtime shutting down): not the mail's fault
            .map_err(|_| EmbedError::Unavailable("embedding task failed".into()))?
    }

    /// Loads on first use (spawn_blocking), adds the e5 prefix, embeds in slices of
    /// `QUERY_SLICE` so a search does not wait for the whole batch.
    pub async fn embed_passages(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(test)]
        lock(&self.inner.passage_calls).push(texts.len());
        let texts: Vec<String> = texts.into_iter().map(|t| format!("passage: {t}")).collect();
        self.embed_raw(move |inner| inner.run_passages(&texts))
            .await
    }

    /// Goes before the rest of a running passage call. Dropped before its task got the
    /// model lock (a search timeout), the query is not embedded at all.
    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let ticket = Arc::new(QueryTicket {
            cancel: AtomicBool::new(false),
            released: AtomicBool::new(false),
        });
        self.inner.queries_waiting.fetch_add(1, Ordering::SeqCst);
        let _abandon = AbandonOnDrop {
            inner: self.inner.clone(),
            ticket: ticket.clone(),
        };
        let texts = vec![format!("query: {text}")];
        let mut v = self
            .embed_raw(move |inner| inner.run_query(&texts, &ticket))
            .await?;
        v.pop()
            .ok_or_else(|| EmbedError::Failed("no vector returned".into()))
    }

    /// Text count of every non-empty `embed_passages` call so far, in call order.
    #[cfg(test)]
    pub(crate) fn passage_calls(&self) -> Vec<usize> {
        lock(&self.inner.passage_calls).clone()
    }

    /// Drops the loaded model when unused for `IDLE_UNLOAD`.
    pub fn unload_if_idle(&self, now: Instant) {
        // A held lock means a call is in flight (or loading): never unload then.
        let mut slot = match self.inner.model.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let last = *lock(&self.inner.last_used);
        if slot.is_some() && now.saturating_duration_since(last) >= IDLE_UNLOAD {
            *slot = None;
            self.inner.set_status(Status::Idle);
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub use fake::FakeProvider;

#[cfg(any(test, feature = "testing"))]
mod fake {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{EmbedError, Embedder, EmbedderProvider};

    #[derive(Default)]
    struct Shared {
        cached: AtomicBool,
        fail_load: AtomicBool,
        fail_embed: AtomicBool,
        /// `embed` fails when a text contains this.
        fail_containing: Mutex<Option<String>>,
        loads: AtomicUsize,
        /// `f32` bits.
        max_distance: AtomicU32,
        /// Last `set_threads` value (1 until set).
        threads: AtomicU32,
        /// Milliseconds every `embed` call sleeps before it answers.
        embed_delay_ms: AtomicU64,
        calls: Mutex<Vec<Vec<String>>>,
    }

    /// Test embedder: dim 8, bag-of-words hash vectors, switches for failures.
    pub struct FakeProvider {
        model_id: String,
        shared: Arc<Shared>,
    }

    pub const FAKE_DIM: usize = 8;
    pub const DEFAULT_MAX_DISTANCE: f32 = 0.5;

    impl FakeProvider {
        /// Cached, loads fine, embeds fine.
        pub fn new(model_id: &str) -> FakeProvider {
            let shared = Shared::default();
            shared.cached.store(true, Ordering::SeqCst);
            shared
                .max_distance
                .store(DEFAULT_MAX_DISTANCE.to_bits(), Ordering::SeqCst);
            shared.threads.store(1, Ordering::SeqCst);
            FakeProvider {
                model_id: model_id.to_string(),
                shared: Arc::new(shared),
            }
        }

        /// Overrides `max_distance` (default `DEFAULT_MAX_DISTANCE`).
        pub fn set_max_distance(&self, d: f32) {
            self.shared
                .max_distance
                .store(d.to_bits(), Ordering::SeqCst);
        }

        pub fn set_cached(&self, on: bool) {
            self.shared.cached.store(on, Ordering::SeqCst);
        }

        /// `load` fails with `EmbedError::Unavailable` while set.
        pub fn set_fail_load(&self, on: bool) {
            self.shared.fail_load.store(on, Ordering::SeqCst);
        }

        /// `embed` fails with `EmbedError::Failed` while set.
        pub fn set_fail_embed(&self, on: bool) {
            self.shared.fail_embed.store(on, Ordering::SeqCst);
        }

        /// `embed` fails with `EmbedError::Failed` for a call with a text containing `marker`.
        pub fn set_fail_containing(&self, marker: Option<&str>) {
            *self
                .shared
                .fail_containing
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = marker.map(str::to_string);
        }

        /// Every `embed` call sleeps `d` first (default none).
        pub fn set_embed_delay(&self, d: Duration) {
            let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
            self.shared.embed_delay_ms.store(ms, Ordering::SeqCst);
        }

        /// Successful loads so far.
        pub fn loads(&self) -> usize {
            self.shared.loads.load(Ordering::SeqCst)
        }

        /// The texts of every successful `embed` call, as received (prefixes included).
        pub fn calls(&self) -> Vec<Vec<String>> {
            self.shared
                .calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        /// The vector the fake gives for `text` (without prefix).
        pub fn vector(text: &str) -> Vec<f32> {
            let mut v = vec![0f32; FAKE_DIM];
            for word in text
                .split(|ch: char| !ch.is_alphanumeric())
                .filter(|w| !w.is_empty())
            {
                // FNV-1a: stable across runs and platforms.
                let mut h: u64 = 0xcbf29ce484222325;
                for b in word.to_lowercase().bytes() {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
                v[(h % FAKE_DIM as u64) as usize] += 1.0;
            }
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm == 0.0 {
                v[0] = 1.0;
            } else {
                v.iter_mut().for_each(|x| *x /= norm);
            }
            v
        }
    }

    fn strip_prefix(t: &str) -> &str {
        t.strip_prefix("passage: ")
            .or_else(|| t.strip_prefix("query: "))
            .unwrap_or(t)
    }

    struct FakeEmbedder {
        shared: Arc<Shared>,
    }

    impl Embedder for FakeEmbedder {
        fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
            let delay = self.shared.embed_delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            if self.shared.fail_embed.load(Ordering::SeqCst) {
                return Err(EmbedError::Failed("fake embed failure".into()));
            }
            let marker = self
                .shared
                .fail_containing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if marker.is_some_and(|m| texts.iter().any(|t| t.contains(&m))) {
                return Err(EmbedError::Failed("fake embed failure".into()));
            }
            self.shared
                .calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(texts.to_vec());
            Ok(texts
                .iter()
                .map(|t| FakeProvider::vector(strip_prefix(t)))
                .collect())
        }
    }

    impl EmbedderProvider for FakeProvider {
        fn model_id(&self) -> &str {
            &self.model_id
        }
        fn dim(&self) -> usize {
            FAKE_DIM
        }
        fn is_cached(&self) -> bool {
            self.shared.cached.load(Ordering::SeqCst)
        }
        fn max_distance(&self) -> f32 {
            f32::from_bits(self.shared.max_distance.load(Ordering::SeqCst))
        }
        fn expected_bytes(&self) -> u64 {
            1000
        }
        fn threads(&self) -> u32 {
            self.shared.threads.load(Ordering::SeqCst)
        }
        fn set_threads(&self, n: u32) {
            self.shared.threads.store(n, Ordering::SeqCst);
        }
        fn load(&self) -> Result<Box<dyn Embedder>, EmbedError> {
            if self.shared.fail_load.load(Ordering::SeqCst) {
                return Err(EmbedError::Unavailable("fake load failure".into()));
            }
            self.shared.loads.fetch_add(1, Ordering::SeqCst);
            self.shared.cached.store(true, Ordering::SeqCst);
            Ok(Box::new(FakeEmbedder {
                shared: self.shared.clone(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(p: &Arc<FakeProvider>) -> SharedEmbedder {
        SharedEmbedder::new(p.clone())
    }

    #[tokio::test]
    async fn shared_embedder_loads_lazily_once_and_adds_prefixes() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        assert_eq!((e.model_id().as_str(), e.dim()), ("fake", 8));
        assert_eq!(p.loads(), 0);
        assert_eq!(e.state(), ModelState::Unloaded);
        let v = e
            .embed_passages(vec!["Rechnung Mai".into(), "Termin".into()])
            .await
            .unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], FakeProvider::vector("Rechnung Mai"));
        let q = e.embed_query("Rechnung").await.unwrap();
        assert_eq!(q, FakeProvider::vector("Rechnung"));
        assert_eq!(p.loads(), 1);
        assert_eq!(e.state(), ModelState::Ready);
        assert_eq!(
            p.calls(),
            vec![
                vec![
                    "passage: Rechnung Mai".to_string(),
                    "passage: Termin".to_string()
                ],
                vec!["query: Rechnung".to_string()],
            ]
        );
    }

    #[test]
    fn idle_unload_is_three_minutes() {
        assert_eq!(IDLE_UNLOAD, Duration::from_secs(180));
    }

    #[tokio::test]
    async fn shared_embedder_unloads_after_idle_and_reloads() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        e.embed_query("a").await.unwrap();
        assert_eq!(e.state(), ModelState::Ready);
        // not idle long enough
        e.unload_if_idle(Instant::now() + IDLE_UNLOAD / 2);
        assert_eq!(e.state(), ModelState::Ready);
        e.unload_if_idle(Instant::now() + IDLE_UNLOAD);
        assert_eq!(e.state(), ModelState::Unloaded);
        e.embed_query("b").await.unwrap();
        assert_eq!(e.state(), ModelState::Ready);
        assert_eq!(p.loads(), 2);
    }

    #[tokio::test]
    async fn set_threads_unloads_an_idle_model_and_waits_for_a_running_call() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        e.embed_query("a").await.unwrap();
        assert_eq!(e.state(), ModelState::Ready);

        e.set_threads(3);
        assert_eq!(e.threads(), 3);
        assert_eq!(e.state(), ModelState::Unloaded);
        e.embed_query("b").await.unwrap();
        assert_eq!(p.loads(), 2);

        // A held model lock is a call in flight: it keeps its model.
        let running = lock(&e.inner.model);
        e.set_threads(4);
        assert_eq!(e.threads(), 4);
        assert_eq!(e.state(), ModelState::Ready);
        drop(running);
        // The next call loads again, now with the new count.
        e.embed_query("c").await.unwrap();
        assert_eq!(p.loads(), 3);
        e.embed_query("d").await.unwrap();
        assert_eq!(p.loads(), 3);
    }

    #[tokio::test]
    async fn set_threads_to_the_current_value_keeps_the_model() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        e.set_threads(3);
        e.embed_query("a").await.unwrap();
        assert_eq!(e.state(), ModelState::Ready);
        e.set_threads(3);
        assert_eq!(e.state(), ModelState::Ready);
        e.embed_query("b").await.unwrap();
        assert_eq!(p.loads(), 1);
        e.set_threads(2);
        assert_eq!(e.state(), ModelState::Unloaded);
    }

    #[tokio::test]
    async fn state_is_missing_when_not_cached_and_failed_after_a_load_error() {
        let p = Arc::new(FakeProvider::new("fake"));
        p.set_cached(false);
        let e = shared(&p);
        assert_eq!(e.state(), ModelState::Missing);
        p.set_fail_load(true);
        let err = e.embed_query("a").await.unwrap_err();
        assert!(matches!(err, EmbedError::Unavailable(_)), "{err}");
        assert_eq!(e.state(), ModelState::Failed);
        // stays failed until the next successful load
        assert!(e.embed_query("a").await.is_err());
        assert_eq!(e.state(), ModelState::Failed);
        p.set_fail_load(false);
        e.embed_query("a").await.unwrap();
        assert_eq!(e.state(), ModelState::Ready);
        assert_eq!(p.loads(), 1);
        e.unload_if_idle(Instant::now() + IDLE_UNLOAD);
        // the load put the files on disk
        assert_eq!(e.state(), ModelState::Unloaded);
    }

    #[tokio::test]
    async fn embed_failure_keeps_the_model_loaded() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        p.set_fail_embed(true);
        let err = e.embed_passages(vec!["x".into()]).await.unwrap_err();
        assert!(matches!(err, EmbedError::Failed(_)), "{err}");
        assert_eq!(e.state(), ModelState::Ready);
        p.set_fail_embed(false);
        e.embed_passages(vec!["x".into()]).await.unwrap();
        assert_eq!(p.loads(), 1);
    }

    /// Loads fine, but every vector has the wrong length.
    struct WrongShape;

    struct WrongShapeEmbedder;

    impl Embedder for WrongShapeEmbedder {
        fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
            Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    impl EmbedderProvider for WrongShape {
        fn model_id(&self) -> &str {
            "wrong"
        }
        fn dim(&self) -> usize {
            8
        }
        fn is_cached(&self) -> bool {
            true
        }
        fn max_distance(&self) -> f32 {
            0.5
        }
        fn expected_bytes(&self) -> u64 {
            0
        }
        fn threads(&self) -> u32 {
            1
        }
        fn set_threads(&self, _: u32) {}
        fn load(&self) -> Result<Box<dyn Embedder>, EmbedError> {
            Ok(Box::new(WrongShapeEmbedder))
        }
    }

    #[tokio::test]
    async fn wrong_vector_shape_is_unavailable_not_a_mail_failure() {
        let e = SharedEmbedder::new(Arc::new(WrongShape));
        let err = e.embed_passages(vec!["x".into()]).await.unwrap_err();
        assert!(matches!(err, EmbedError::Unavailable(_)), "{err}");
    }

    #[tokio::test]
    async fn a_query_runs_between_the_slices_of_a_passage_batch() {
        let p = Arc::new(FakeProvider::new("fake"));
        p.set_embed_delay(Duration::from_millis(50));
        let e = shared(&p);
        let texts: Vec<String> = (0..64).map(|i| format!("teil {i}")).collect();
        let passages = tokio::spawn({
            let e = e.clone();
            async move { e.embed_passages(texts).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        e.embed_query("Rechnung").await.unwrap();
        assert!(
            !passages.is_finished(),
            "the query finished before the passage call"
        );
        assert_eq!(e.inner.queries_waiting.load(Ordering::SeqCst), 0);
        assert_eq!(passages.await.unwrap().unwrap().len(), 64);
        let calls = p.calls();
        let query = calls
            .iter()
            .position(|c| c == &vec!["query: Rechnung".to_string()])
            .expect("the query was embedded");
        assert!(query < calls.len() - 1, "{calls:?}");
        assert!(calls.last().unwrap()[0].starts_with("passage: "));
    }

    #[tokio::test]
    async fn passage_batches_come_back_complete_and_in_order() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        let texts: Vec<String> = (0..20).map(|i| format!("wort{i} teil{i}")).collect();
        let v = e.embed_passages(texts.clone()).await.unwrap();
        let expected: Vec<Vec<f32>> = texts.iter().map(|t| FakeProvider::vector(t)).collect();
        assert_eq!(v, expected);
        let sizes: Vec<usize> = p.calls().iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![QUERY_SLICE, QUERY_SLICE, 4]);
        assert_eq!(
            p.calls().concat(),
            texts
                .iter()
                .map(|t| format!("passage: {t}"))
                .collect::<Vec<_>>()
        );
    }

    // The held lock stands for a call in flight; it is released before the end.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn an_abandoned_query_is_not_embedded() {
        let p = Arc::new(FakeProvider::new("fake"));
        let e = shared(&p);
        let running = lock(&e.inner.model);
        let r = tokio::time::timeout(Duration::from_millis(10), e.embed_query("x")).await;
        assert!(r.is_err(), "the query waits for the lock");
        drop(running);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !p.calls().concat().iter().any(|t| t.starts_with("query: ")),
            "{:?}",
            p.calls()
        );
        assert_eq!(e.inner.queries_waiting.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn fake_vectors_are_normalized_and_share_words() {
        let a = FakeProvider::vector("Rechnung Mai Strom");
        let b = FakeProvider::vector("Rechnung Mai Gas");
        let c = FakeProvider::vector("Urlaub");
        let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f32>();
        assert!((dot(&a, &a) - 1.0).abs() < 1e-5);
        assert_eq!(a, FakeProvider::vector("rechnung mai strom"));
        assert!(dot(&a, &b) > dot(&a, &c));
    }
}
