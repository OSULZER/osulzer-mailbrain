//! Forwards changes to the frontend: `status-changed` (sync supervisor), `index-changed`
//! (index service and supervisor), `activity-changed` (MCP calls, undo and server changes
//! by the action service), `style-changed` for style guides saved by an agent and
//! `spam-moved` when the spam filter moved a mail and `spam-rated` for every rating it wrote.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mailbrain_core::db::settings;
use mailbrain_core::status;
use mailbrain_core::sync::supervisor::Supervisor;
use mailbrain_core::Db;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch};

use crate::commands::{self, OverviewSource};
use crate::sound;

pub const STATUS_CHANGED: &str = "status-changed";
pub const INDEX_CHANGED: &str = "index-changed";
pub const ACTIVITY_CHANGED: &str = "activity-changed";
/// A style guide or its generation job changed; the payload is `{account_id}`.
pub const STYLE_CHANGED: &str = "style-changed";
/// The spam filter moved a mail; the payload is the account id.
pub const SPAM_MOVED: &str = "spam-moved";
/// The spam filter wrote a rating (moved or not); the payload is the account id.
pub const SPAM_RATED: &str = "spam-rated";
/// Pause between two emissions of the sync status and of the index overview.
pub const STATUS_MIN_INTERVAL: Duration = Duration::from_secs(3);
/// How long the directory sizes of the storage line are reused.
pub const STORAGE_TTL: Duration = Duration::from_secs(30);
/// Pause between two activity notifications (cheap, no queries).
const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// Decides when a forwarder may emit: at once for the first change, then at most once per
/// `min`, with one trailing emit so the last state of a burst is never lost; nothing while
/// the window is hidden, and exactly one emit when it is shown again. Pure: the caller passes
/// the time and does the emitting.
#[derive(Debug)]
pub struct Throttle {
    min: Duration,
    last_emit: Option<Instant>,
    pending: bool,
    visible: bool,
}

impl Throttle {
    pub fn new(min: Duration, visible: bool) -> Self {
        Self {
            min,
            last_emit: None,
            pending: false,
            visible,
        }
    }

    fn emit(&mut self, now: Instant) -> bool {
        self.last_emit = Some(now);
        self.pending = false;
        true
    }

    fn interval_over(&self, now: Instant) -> bool {
        self.last_emit
            .is_none_or(|t| now.saturating_duration_since(t) >= self.min)
    }

    /// A change arrived. `true`: emit now.
    pub fn on_change(&mut self, now: Instant) -> bool {
        if self.visible && self.interval_over(now) {
            return self.emit(now);
        }
        self.pending = true;
        false
    }

    /// The window was shown or hidden. Showing emits once, whatever is pending.
    pub fn set_visible(&mut self, visible: bool, now: Instant) -> bool {
        let shown = visible && !self.visible;
        self.visible = visible;
        shown && self.emit(now)
    }

    /// When the trailing emit is due, if one is waiting.
    pub fn deadline(&self) -> Option<Instant> {
        if self.pending && self.visible {
            Some(self.last_emit.map_or_else(Instant::now, |t| t + self.min))
        } else {
            None
        }
    }

    /// The timer fired. `true`: emit the trailing state now.
    pub fn on_timer(&mut self, now: Instant) -> bool {
        if self.pending && self.visible && self.interval_over(now) {
            return self.emit(now);
        }
        false
    }
}

/// A value computed at most once per `ttl`.
#[derive(Debug)]
pub struct TtlCache<T> {
    ttl: Duration,
    entry: Option<(Instant, T)>,
}

impl<T: Clone> TtlCache<T> {
    pub fn new(ttl: Duration) -> Self {
        Self { ttl, entry: None }
    }

    pub fn get_or_compute(&mut self, now: Instant, compute: impl FnOnce() -> T) -> T {
        if let Some((at, v)) = &self.entry {
            if now.saturating_duration_since(*at) < self.ttl {
                return v.clone();
            }
        }
        let v = compute();
        self.entry = Some((now, v.clone()));
        v
    }

    /// Forgets the value: the next `get_or_compute` computes.
    pub fn clear(&mut self) {
        self.entry = None;
    }
}

/// Whether the main window is shown; the forwarders emit only while it is.
pub struct Visibility(watch::Sender<bool>);

impl Visibility {
    pub fn new(visible: bool) -> Self {
        Self(watch::channel(visible).0)
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }
}

/// Tells the forwarders that the main window was shown or hidden.
pub fn set_window_visible(app: &AppHandle, visible: bool) {
    if let Some(v) = app.try_state::<Visibility>() {
        v.0.send_if_modified(|cur| std::mem::replace(cur, visible) != visible);
    }
}

/// Runs `emit` on changes, throttled by `Throttle`. Ends when a source closes.
async fn run_throttled<F, Fut>(
    mut changes: watch::Receiver<u64>,
    mut visible: watch::Receiver<bool>,
    min: Duration,
    mut emit: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut throttle = Throttle::new(min, *visible.borrow_and_update());
    loop {
        let deadline = throttle.deadline();
        let fire = tokio::select! {
            r = changes.changed() => {
                if r.is_err() { break; }
                throttle.on_change(Instant::now())
            }
            r = visible.changed() => {
                if r.is_err() { break; }
                let v = *visible.borrow_and_update();
                throttle.set_visible(v, Instant::now())
            }
            () = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
                    None => std::future::pending().await,
                }
            } => throttle.on_timer(Instant::now()),
        };
        if fire {
            emit().await;
        }
    }
}

/// One counter that changes whenever any source changes; it closes when all sources have.
pub fn merge(sources: Vec<watch::Receiver<u64>>) -> watch::Receiver<u64> {
    let (tx, rx) = watch::channel(0u64);
    let tx = Arc::new(tx);
    for mut src in sources {
        let tx = tx.clone();
        tauri::async_runtime::spawn(async move {
            while src.changed().await.is_ok() {
                tx.send_modify(|v| *v = v.wrapping_add(1));
            }
        });
    }
    rx
}

/// Emits the index overview on change, throttled (see `Throttle`), last state wins.
pub fn spawn_index_forwarder(
    app: AppHandle,
    src: OverviewSource,
    changes: watch::Receiver<u64>,
    visible: watch::Receiver<bool>,
) {
    tauri::async_runtime::spawn(run_throttled(
        changes,
        visible,
        STATUS_MIN_INTERVAL,
        move || {
            let app = app.clone();
            let s = src.clone();
            async move {
                let overview =
                    tauri::async_runtime::spawn_blocking(move || commands::index_overview(&s))
                        .await;
                if let Ok(Ok(overview)) = overview {
                    let _ = app.emit(INDEX_CHANGED, overview);
                }
            }
        },
    ));
}

/// Tells the windows that new log entries exist, at most once per `MIN_INTERVAL`.
pub fn spawn_activity_forwarder(app: AppHandle, mut changes: watch::Receiver<u64>) {
    tauri::async_runtime::spawn(async move {
        while changes.changed().await.is_ok() {
            let _ = app.emit(ACTIVITY_CHANGED, ());
            tokio::time::sleep(MIN_INTERVAL).await;
        }
    });
}

/// The action service's `on_change` hook. It runs while the service holds the account's lock,
/// so it only queues the account id: no blocking, no call back into the service.
pub fn change_hook(tx: mpsc::UnboundedSender<i64>) -> Arc<dyn Fn(i64) + Send + Sync> {
    Arc::new(move |account_id| {
        // A closed receiver means the app is shutting down; nothing left to tell.
        let _ = tx.send(account_id);
    })
}

/// The action service's style hook: a style guide saved by an agent reaches the style page as
/// `style-changed`, like one generated in the app. It runs after the account lock is released.
pub fn style_hook(app: AppHandle) -> Arc<dyn Fn(i64) + Send + Sync> {
    Arc::new(move |account_id| {
        let _ = app.emit(
            STYLE_CHANGED,
            serde_json::json!({ "account_id": account_id }),
        );
    })
}

/// The spam filter's `on_moved` hook: `spam-moved` with the account id, the activity event (the
/// open activity page reloads) and, when the sound switch is on, the sound. The setting is read
/// off the async thread.
pub fn spam_hook(app: AppHandle, db: Db) -> Arc<dyn Fn(i64) + Send + Sync> {
    Arc::new(move |account_id| {
        let _ = app.emit(SPAM_MOVED, account_id);
        let _ = app.emit(ACTIVITY_CHANGED, ());
        let db = db.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if db.read(settings::get_spam_sound).unwrap_or(false) {
                sound::play_spam();
            }
        });
    })
}

/// The spam filter's `on_rated` hook: `spam-rated` with the account id, so the list of the
/// latest ratings follows ratings that move nothing.
pub fn spam_rated_hook(app: AppHandle) -> Arc<dyn Fn(i64) + Send + Sync> {
    Arc::new(move |account_id| {
        let _ = app.emit(SPAM_RATED, account_id);
    })
}

/// For every account the action service changed on the server: an immediate sync and the
/// activity event. The status reaches the window through the throttled status forwarder, which
/// `Supervisor::sync_now` triggers.
pub fn spawn_change_forwarder(
    app: AppHandle,
    supervisor: Arc<Supervisor>,
    mut changes: mpsc::UnboundedReceiver<i64>,
) {
    tauri::async_runtime::spawn(async move {
        while let Some(account_id) = changes.recv().await {
            supervisor.sync_now(account_id);
            let _ = app.emit(ACTIVITY_CHANGED, ());
        }
    });
}

/// Reads the status of all accounts and emits it to all windows. Failures are dropped: the
/// next change emits again.
pub async fn emit_status(app: &AppHandle, db: &Db) {
    let db = db.clone();
    let all = tauri::async_runtime::spawn_blocking(move || db.read(status::all_status)).await;
    if let Ok(Ok(all)) = all {
        let _ = app.emit(STATUS_CHANGED, all);
    }
}

/// Emits the status to all windows on change, throttled (see `Throttle`): the last state of a
/// burst is sent after the pause, and nothing is sent while the window is hidden.
pub fn spawn_status_forwarder(
    app: AppHandle,
    db: Db,
    changes: watch::Receiver<u64>,
    visible: watch::Receiver<bool>,
) {
    tauri::async_runtime::spawn(run_throttled(
        changes,
        visible,
        STATUS_MIN_INTERVAL,
        move || {
            let app = app.clone();
            let db = db.clone();
            async move { emit_status(&app, &db).await }
        },
    ));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::sync::watch;

    use super::{
        change_hook, merge, run_throttled, Throttle, TtlCache, STATUS_MIN_INTERVAL, STORAGE_TTL,
    };

    #[test]
    fn change_hook_only_queues_the_account() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hook = change_hook(tx);
        hook(3);
        hook(5);
        assert_eq!(rx.try_recv().ok(), Some(3));
        assert_eq!(rx.try_recv().ok(), Some(5));
        drop(rx);
        // A closed receiver (app shutting down) does not panic the action service.
        hook(7);
    }

    #[test]
    fn merged_counter_follows_every_source_and_closes_with_the_last() {
        tauri::async_runtime::block_on(async {
            let (a, a_rx) = watch::channel(0u64);
            let (b, b_rx) = watch::channel(0u64);
            let mut merged = merge(vec![a_rx, b_rx]);
            let wait = Duration::from_secs(5);

            a.send_modify(|v| *v += 1);
            tokio::time::timeout(wait, merged.changed())
                .await
                .unwrap()
                .unwrap();
            b.send_modify(|v| *v += 1);
            tokio::time::timeout(wait, merged.changed())
                .await
                .unwrap()
                .unwrap();

            drop(a);
            drop(b);
            let closed = tokio::time::timeout(wait, merged.changed()).await.unwrap();
            assert!(closed.is_err());
        });
    }

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn intervals_are_the_agreed_ones() {
        assert_eq!(STATUS_MIN_INTERVAL, Duration::from_secs(3));
        assert_eq!(STORAGE_TTL, Duration::from_secs(30));
    }

    #[test]
    fn one_change_emits_at_once_and_nothing_trails() {
        let t0 = Instant::now();
        let mut t = Throttle::new(STATUS_MIN_INTERVAL, true);
        assert!(t.on_change(t0));
        assert_eq!(t.deadline(), None);
        assert!(!t.on_timer(at(t0, 10_000)));
    }

    #[test]
    fn a_burst_emits_once_now_and_once_after_the_interval() {
        let t0 = Instant::now();
        let mut t = Throttle::new(STATUS_MIN_INTERVAL, true);
        let mut emits = 0;
        for i in 0..10 {
            if t.on_change(at(t0, i * 100)) {
                emits += 1;
            }
        }
        assert_eq!(emits, 1);
        // The trailing emit is due one interval after the first one, not before.
        assert_eq!(t.deadline(), Some(t0 + STATUS_MIN_INTERVAL));
        assert!(!t.on_timer(at(t0, 2_999)));
        assert!(t.on_timer(at(t0, 3_000)));
        assert!(!t.on_timer(at(t0, 3_001)));
        assert_eq!(t.deadline(), None);
        // The next burst starts a new interval.
        assert!(!t.on_change(at(t0, 3_500)));
        assert!(t.on_timer(at(t0, 6_000)));
    }

    #[test]
    fn hidden_window_emits_nothing_and_showing_emits_once() {
        let t0 = Instant::now();
        let mut t = Throttle::new(STATUS_MIN_INTERVAL, false);
        for i in 0..5 {
            assert!(!t.on_change(at(t0, i * 1_000)));
        }
        assert_eq!(t.deadline(), None);
        assert!(!t.on_timer(at(t0, 60_000)));
        assert!(t.set_visible(true, at(t0, 61_000)));
        assert_eq!(t.deadline(), None);
        // Showing twice or hiding does not emit.
        assert!(!t.set_visible(true, at(t0, 61_100)));
        assert!(!t.set_visible(false, at(t0, 61_200)));
    }

    #[test]
    fn a_change_pending_while_hiding_is_emitted_on_show() {
        let t0 = Instant::now();
        let mut t = Throttle::new(STATUS_MIN_INTERVAL, true);
        assert!(t.on_change(t0));
        assert!(!t.on_change(at(t0, 100)));
        assert!(!t.set_visible(false, at(t0, 200)));
        assert_eq!(t.deadline(), None);
        assert!(!t.on_timer(at(t0, 5_000)));
        assert!(t.set_visible(true, at(t0, 6_000)));
    }

    #[test]
    fn storage_cache_computes_once_per_ttl() {
        let t0 = Instant::now();
        let mut cache = TtlCache::new(STORAGE_TTL);
        let mut walks = 0;
        for secs in [0, 5, 29] {
            let v = cache.get_or_compute(t0 + Duration::from_secs(secs), || {
                walks += 1;
                walks
            });
            assert_eq!(v, 1);
        }
        assert_eq!(walks, 1);
        let v = cache.get_or_compute(t0 + Duration::from_secs(30), || {
            walks += 1;
            walks
        });
        assert_eq!((v, walks), (2, 2));
    }

    #[test]
    fn forwarder_loop_stays_quiet_hidden_then_emits_on_show_and_trails_a_burst() {
        tauri::async_runtime::block_on(async {
            let (tx, rx) = watch::channel(0u64);
            let (vis_tx, vis_rx) = watch::channel(false);
            let count = Arc::new(AtomicUsize::new(0));
            let c = count.clone();
            let task = tokio::spawn(run_throttled(
                rx,
                vis_rx,
                Duration::from_millis(300),
                move || {
                    let c = c.clone();
                    async move {
                        c.fetch_add(1, Ordering::SeqCst);
                    }
                },
            ));
            let settle = || tokio::time::sleep(Duration::from_millis(900));
            for _ in 0..3 {
                tx.send_modify(|v| *v += 1);
            }
            settle().await;
            assert_eq!(count.load(Ordering::SeqCst), 0);
            vis_tx.send_replace(true);
            settle().await;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            for _ in 0..10 {
                tx.send_modify(|v| *v += 1);
                // Shorter than the interval, long enough for the loop to see each change.
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            settle().await;
            assert_eq!(count.load(Ordering::SeqCst), 3);
            task.abort();
        });
    }
}
