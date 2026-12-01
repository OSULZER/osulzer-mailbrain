//! Long-running sync loop per account: poll, back off on errors, stop on bad credentials.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::{watch, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::engine::{CycleReport, SyncEngine};
use super::imap_source::{ImapConfig, ImapSource};
use super::source::{MailSource, SyncError};
use crate::db::accounts::{self, Account, SyncState};
use crate::i18n::message::{Code, UiMessage};
use crate::secrets::SecretStore;
use crate::util::unix_now;
use crate::{Db, Error};

pub const POLL_INTERVAL: Duration = Duration::from_secs(120);
pub const BACKOFF_START: Duration = Duration::from_secs(30);
pub const BACKOFF_MAX: Duration = Duration::from_secs(1800);

#[async_trait::async_trait]
pub trait SourceFactory: Send + Sync + 'static {
    type Source: MailSource + Sync + 'static;
    async fn connect(&self, account: &Account, password: &str) -> Result<Self::Source, SyncError>;
}

/// Connects to the account's IMAP server.
pub struct ImapFactory;

#[async_trait::async_trait]
impl SourceFactory for ImapFactory {
    type Source = ImapSource;

    async fn connect(&self, account: &Account, password: &str) -> Result<ImapSource, SyncError> {
        ImapSource::connect(&ImapConfig {
            host: account.imap_host.clone(),
            port: account.imap_port,
            security: account.imap_security,
            username: account.username.clone(),
            password: password.to_string(),
        })
        .await
    }
}

/// What the loop does after one attempt.
enum Next {
    /// Success: wait the poll interval.
    Poll,
    /// Success, but the text budget ran out: start the next cycle right away.
    Continue,
    /// Transient error: wait the current backoff, then double it.
    Retry,
    /// Credentials rejected: wait for `sync_now`.
    AuthFailed,
    /// Cancelled, or the account is gone.
    Stop,
}

/// Everything a loop needs; shared by the loops of all accounts.
struct Ctx<F> {
    db: Db,
    secrets: Arc<dyn SecretStore>,
    factory: F,
    changes: Arc<watch::Sender<u64>>,
}

impl<F: SourceFactory> Ctx<F> {
    fn bump(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Runs blocking work (database, keyring) off the async executor.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> crate::Result<T> + Send + 'static,
    ) -> Result<T, SyncError> {
        self.db
            .off_thread(f)
            .await
            .map_err(|_| SyncError::Core(Error::Internal("task failed".into())))?
            .map_err(SyncError::from)
    }

    async fn set_state(
        &self,
        id: i64,
        state: SyncState,
        err: Option<UiMessage>,
    ) -> Result<(), SyncError> {
        self.blocking(move |db| db.write(|tx| accounts::set_state(tx, id, state, err.as_ref())))
            .await?;
        self.bump();
        Ok(())
    }

    /// Marks the account `syncing` and loads what a connect needs.
    async fn prepare(&self, id: i64) -> Result<(Account, String), SyncError> {
        self.set_state(id, SyncState::Syncing, None).await?;
        let account = self
            .blocking(move |db| db.read(|c| accounts::get(c, id)))
            .await?;
        let secrets = self.secrets.clone();
        let password = self
            .blocking(move |_| secrets.get_password(id))
            .await?
            .ok_or(SyncError::Auth)?;
        Ok((account, password))
    }

    /// Connects and runs one cycle. `Ok(None)` means it was cancelled.
    async fn run(
        &self,
        account: &Account,
        password: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<CycleReport>, SyncError> {
        let source = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            r = self.factory.connect(account, password) => r?,
        };
        let mut engine = SyncEngine::new(self.db.clone(), source, account.id);
        let progress = || self.bump();
        let report = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            r = engine.run_cycle(cancel, &progress) => r?,
        };
        Ok((!cancel.is_cancelled()).then_some(report))
    }

    async fn cycle(&self, id: i64, cancel: &CancellationToken) -> Next {
        let (account, password) = match self.prepare(id).await {
            Ok(x) => x,
            Err(e) => return self.fail(id, &e, "").await,
        };
        match self.run(&account, &password, cancel).await {
            Ok(Some(report)) => {
                let synced = self
                    .blocking(move |db| db.write(|tx| accounts::set_synced(tx, id, unix_now())))
                    .await;
                match synced {
                    Ok(()) => {
                        self.bump();
                        if report.more_pending {
                            Next::Continue
                        } else {
                            Next::Poll
                        }
                    }
                    Err(e) => self.fail(id, &e, &password).await,
                }
            }
            Ok(None) => {
                // Stopped mid-cycle: leave no `syncing` behind.
                let _ = self.set_state(id, SyncState::Idle, None).await;
                Next::Stop
            }
            Err(e) => self.fail(id, &e, &password).await,
        }
    }

    /// Stores the failure for the UI; the detail never contains the password.
    async fn fail(&self, id: i64, e: &SyncError, password: &str) -> Next {
        let (state, message, next) = match e {
            SyncError::Core(Error::NotFound) => return Next::Stop,
            SyncError::Auth => (
                SyncState::AuthFailed,
                UiMessage::new(Code::SyncAuthFailed),
                Next::AuthFailed,
            ),
            other => {
                let mask = |detail: &str| {
                    if password.is_empty() {
                        detail.to_string()
                    } else {
                        detail.replace(password, "***")
                    }
                };
                let message = match other {
                    SyncError::Connection(d) => {
                        UiMessage::new(Code::SyncConnection).with("detail", mask(d))
                    }
                    SyncError::Throttled => UiMessage::new(Code::SyncThrottled),
                    SyncError::Protocol(d) => {
                        UiMessage::new(Code::SyncProtocol).with("detail", mask(d))
                    }
                    SyncError::Core(_) | SyncError::Auth => UiMessage::new(Code::SyncInternal),
                };
                (SyncState::Error, message, Next::Retry)
            }
        };
        // If even this write fails the account keeps `syncing` until the next attempt.
        let _ = self.set_state(id, state, Some(message)).await;
        next
    }
}

async fn run_account<F: SourceFactory>(
    ctx: Arc<Ctx<F>>,
    id: i64,
    cancel: CancellationToken,
    wake: Arc<Notify>,
) {
    let mut backoff = BACKOFF_START;
    while !cancel.is_cancelled() {
        // A panic in the cycle must not end the loop with the account left on `syncing`.
        let next = match AssertUnwindSafe(ctx.cycle(id, &cancel))
            .catch_unwind()
            .await
        {
            Ok(next) => next,
            Err(_) => {
                let _ = ctx
                    .set_state(
                        id,
                        SyncState::Error,
                        Some(UiMessage::new(Code::SyncInternal)),
                    )
                    .await;
                Next::Retry
            }
        };
        let wait = match next {
            Next::Stop => return,
            Next::Poll => {
                backoff = BACKOFF_START;
                Some(POLL_INTERVAL)
            }
            Next::Continue => {
                backoff = BACKOFF_START;
                Some(Duration::ZERO)
            }
            Next::Retry => {
                let wait = backoff;
                backoff = (backoff * 2).min(BACKOFF_MAX);
                Some(wait)
            }
            Next::AuthFailed => None,
        };
        let sleep = async {
            match wait {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = cancel.cancelled() => return,
            () = wake.notified() => {}
            () = sleep => {}
        }
    }
}

struct Running {
    cancel: CancellationToken,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

type Spawn = Box<dyn Fn(i64, CancellationToken, Arc<Notify>) -> JoinHandle<()> + Send + Sync>;

/// Owns one sync loop per started account.
pub struct Supervisor {
    spawn: Spawn,
    running: Mutex<HashMap<i64, Running>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Supervisor {
    /// Resets `syncing` states left behind by a crash. Loops are started with `start_account`.
    pub fn new<F: SourceFactory>(db: Db, secrets: Arc<dyn SecretStore>, factory: F) -> Supervisor {
        // A failure here only leaves a stale label that the next cycle overwrites.
        let _ = db.write(|tx| accounts::reset_syncing(tx));
        let changes = Arc::new(watch::channel(0).0);
        let ctx = Arc::new(Ctx {
            db,
            secrets,
            factory,
            changes: changes.clone(),
        });
        Supervisor {
            spawn: Box::new(move |id, cancel, wake| {
                tokio::spawn(run_account(ctx.clone(), id, cancel, wake))
            }),
            running: Mutex::default(),
            changes,
        }
    }

    fn running(&self) -> MutexGuard<'_, HashMap<i64, Running>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counter that increases on every status change and every sync progress step.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Idempotent: an account with a live loop is left alone.
    pub async fn start_account(&self, account_id: i64) {
        let mut running = self.running();
        if running
            .get(&account_id)
            .is_some_and(|r| !r.task.is_finished())
        {
            return;
        }
        let (cancel, wake) = (CancellationToken::new(), Arc::new(Notify::new()));
        let task = (self.spawn)(account_id, cancel.clone(), wake.clone());
        running.insert(account_id, Running { cancel, wake, task });
    }

    /// Cancels the account's loop and waits until it has ended.
    pub async fn stop_account(&self, account_id: i64) {
        let removed = self.running().remove(&account_id);
        if let Some(r) = removed {
            r.cancel.cancel();
            let _ = r.task.await;
        }
    }

    /// Wakes a waiting loop, also one parked in `auth_failed`; a no-op for an account without
    /// a running loop. Always signals a change, so the throttled status forwarder refreshes the
    /// window: the caller has changed the local database either way.
    pub fn sync_now(&self, account_id: i64) {
        if let Some(r) = self.running().get(&account_id) {
            r.wake.notify_one();
        }
        self.changes.send_modify(|n| *n += 1);
    }

    /// Wakes every running loop, as `sync_now` does per account, without reading the
    /// database. Always signals one change: the caller has changed the local database
    /// (for example requeued attachments), whether or not a loop runs.
    pub fn sync_all(&self) {
        for r in self.running().values() {
            r.wake.notify_one();
        }
        self.changes.send_modify(|n| *n += 1);
    }

    pub async fn shutdown(&self) {
        let all: Vec<Running> = self.running().drain().map(|(_, r)| r).collect();
        for r in &all {
            r.cancel.cancel();
        }
        for r in all {
            let _ = r.task.await;
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        for r in self.running().values() {
            r.cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::sync::Notify;
    use tokio::time::Instant;

    use super::*;
    use crate::db::accounts::{self, SyncState};
    use crate::db::folders::FolderRole;
    use crate::db::testutil::new_account;
    use crate::mail::model::{FolderState, PartInfo, RemoteFolder, RemoteHeader};
    use crate::secrets::MemoryStore;
    use crate::sync::testing::{FakeFolder, FakeSource};

    /// Delegates to a `FakeSource`; the hanging variant never answers `list_folders`.
    struct TestSource {
        fake: FakeSource,
        /// Notified once the cycle is inside the source, which then hangs forever.
        hang: Option<Arc<Notify>>,
        /// `list_folders` panics.
        panic: bool,
    }

    #[async_trait::async_trait]
    impl MailSource for TestSource {
        async fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, SyncError> {
            if self.panic {
                panic!("bug in the sync code");
            }
            if let Some(entered) = &self.hang {
                entered.notify_one();
                std::future::pending::<()>().await;
            }
            self.fake.list_folders().await
        }
        async fn examine(&mut self, path: &str) -> Result<FolderState, SyncError> {
            self.fake.examine(path).await
        }
        async fn fetch_flags(
            &mut self,
            lo: u32,
            hi: u32,
        ) -> Result<Vec<(u32, Vec<String>)>, SyncError> {
            self.fake.fetch_flags(lo, hi).await
        }
        async fn fetch_headers(
            &mut self,
            lo: u32,
            hi: u32,
        ) -> Result<Vec<RemoteHeader>, SyncError> {
            self.fake.fetch_headers(lo, hi).await
        }
        async fn fetch_parts(
            &mut self,
            uid: u32,
            parts: &[PartInfo],
        ) -> Result<Vec<(String, Vec<u8>)>, SyncError> {
            self.fake.fetch_parts(uid, parts).await
        }
        async fn fetch_part_full(
            &mut self,
            _uid: u32,
            _part: &str,
            _size: u32,
        ) -> Result<Option<Vec<u8>>, SyncError> {
            Ok(None)
        }
    }

    type Calls = Arc<Mutex<Vec<(Instant, String)>>>;
    type Script = Box<dyn Fn(usize) -> Result<TestSource, SyncError> + Send + Sync>;

    /// Records instant and password of every `connect`; `script(n)` answers call number `n`.
    struct TestFactory {
        calls: Calls,
        script: Script,
    }

    #[async_trait::async_trait]
    impl SourceFactory for TestFactory {
        type Source = TestSource;
        async fn connect(&self, _a: &Account, password: &str) -> Result<TestSource, SyncError> {
            let n = {
                let mut calls = self.calls.lock().unwrap();
                calls.push((Instant::now(), password.to_string()));
                calls.len() - 1
            };
            (self.script)(n)
        }
    }

    struct Fx {
        db: Db,
        acc: i64,
        calls: Calls,
        sup: Supervisor,
        rx: watch::Receiver<u64>,
    }

    impl Fx {
        fn new(
            password: Option<&str>,
            script: impl Fn(usize) -> Result<TestSource, SyncError> + Send + Sync + 'static,
        ) -> Fx {
            let db = Db::open_in_memory().unwrap();
            let acc = db
                .write(|c| accounts::insert(c, &new_account("a@x.de"), 1))
                .unwrap();
            let secrets = Arc::new(MemoryStore::default());
            if let Some(p) = password {
                secrets.set_password(acc, p).unwrap();
            }
            let calls = Calls::default();
            let factory = TestFactory {
                calls: calls.clone(),
                script: Box::new(script),
            };
            let sup = Supervisor::new(db.clone(), secrets, factory);
            let rx = sup.subscribe();
            Fx {
                db,
                acc,
                calls,
                sup,
                rx,
            }
        }

        fn account(&self) -> Account {
            self.db.read(|c| accounts::get(c, self.acc)).unwrap()
        }

        fn connects(&self) -> Vec<Instant> {
            self.calls.lock().unwrap().iter().map(|c| c.0).collect()
        }

        /// Waits (without any timer) until `cond` holds, re-checking on every status change.
        async fn wait(&mut self, mut cond: impl FnMut(&Fx) -> bool) {
            loop {
                self.rx.borrow_and_update();
                if cond(self) {
                    return;
                }
                self.rx.changed().await.unwrap();
            }
        }
    }

    fn ok_source() -> Result<TestSource, SyncError> {
        let inbox = FakeFolder {
            role: Some(FolderRole::Inbox),
            ..FakeFolder::new([1, 2, 3])
        };
        Ok(TestSource {
            fake: FakeSource::with(vec![("INBOX", inbox)]),
            hang: None,
            panic: false,
        })
    }

    fn conn_err() -> Result<TestSource, SyncError> {
        Err(SyncError::Connection("no answer".into()))
    }

    fn hanging(entered: &Arc<Notify>) -> Result<TestSource, SyncError> {
        Ok(TestSource {
            fake: FakeSource::default(),
            hang: Some(entered.clone()),
            panic: false,
        })
    }

    /// Seconds between consecutive instants.
    fn gaps(i: &[Instant]) -> Vec<u64> {
        i.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect()
    }

    fn last_error(fx: &Fx) -> UiMessage {
        UiMessage::from_stored(&fx.account().last_error.unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn successful_cycle_sets_idle_and_last_sync() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().last_sync_at.is_some()).await;
        let a = fx.account();
        assert_eq!(a.sync_state, SyncState::Idle);
        assert_eq!(a.last_error, None);
        let st = fx
            .db
            .read(|c| crate::status::account_status(c, fx.acc))
            .unwrap();
        assert_eq!(st.headers_synced, 3);
        assert_eq!(fx.calls.lock().unwrap()[0].1, "pw");
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn polls_again_after_interval() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.connects().len() >= 2).await;
        assert_eq!(gaps(&fx.connects()), vec![120]);
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn connection_error_backs_off_exponentially() {
        let mut fx = Fx::new(Some("pw"), |_| conn_err());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.connects().len() >= 4 && f.account().sync_state == SyncState::Error)
            .await;
        // Connects at 0 s, 30 s, 90 s and 210 s.
        assert_eq!(gaps(&fx.connects()), vec![30, 60, 120]);
        let err = last_error(&fx);
        assert_eq!(
            err,
            UiMessage::new(Code::SyncConnection).with("detail", "no answer")
        );
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_is_capped_and_resets_after_success() {
        // Calls 0..=7 fail, call 8 succeeds, calls 9 and 10 fail.
        let mut fx = Fx::new(
            Some("pw"),
            |n| if n == 8 { ok_source() } else { conn_err() },
        );
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.connects().len() >= 11).await;
        // 30 doubling to the 1800 cap (held twice), the 120 poll wait after the success,
        // then back to 30.
        assert_eq!(
            gaps(&fx.connects()[..11]),
            vec![30, 60, 120, 240, 480, 960, 1800, 1800, 120, 30]
        );
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn auth_failure_stops_retrying_until_sync_now() {
        let mut fx = Fx::new(Some("pw"), |_| Err(SyncError::Auth));
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::AuthFailed)
            .await;
        assert_eq!(last_error(&fx), UiMessage::new(Code::SyncAuthFailed));
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(fx.connects().len(), 1);
        assert_eq!(fx.account().sync_state, SyncState::AuthFailed);
        fx.sup.sync_now(fx.acc);
        fx.wait(|f| f.connects().len() >= 2 && f.account().sync_state == SyncState::AuthFailed)
            .await;
        assert_eq!(fx.connects().len(), 2);
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn missing_password_is_auth_failed() {
        let mut fx = Fx::new(None, |_| ok_source());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::AuthFailed)
            .await;
        assert_eq!(last_error(&fx), UiMessage::new(Code::SyncAuthFailed));
        assert!(fx.connects().is_empty());
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn error_text_never_contains_password() {
        let mut fx = Fx::new(Some("s3cret!"), |_| {
            Err(SyncError::Connection("Login s3cret! refused".into()))
        });
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::Error)
            .await;
        // The factory really received the password, yet it is not in the stored text.
        assert_eq!(fx.calls.lock().unwrap()[0].1, "s3cret!");
        let stored = fx.account().last_error.unwrap();
        assert!(!stored.contains("s3cret!"), "{stored}");
        assert_eq!(
            UiMessage::from_stored(&stored),
            UiMessage::new(Code::SyncConnection).with("detail", "Login *** refused")
        );
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn stop_account_cancels_running_cycle() {
        let entered = Arc::new(Notify::new());
        let e = entered.clone();
        let fx = Fx::new(Some("pw"), move |_| hanging(&e));
        fx.sup.start_account(fx.acc).await;
        entered.notified().await;
        assert_eq!(fx.account().sync_state, SyncState::Syncing);
        fx.sup.stop_account(fx.acc).await;
        let a = fx.account();
        assert_eq!(a.sync_state, SyncState::Idle);
        assert_eq!(a.last_sync_at, None);
        assert_eq!(a.last_error, None);
        // The cycle and its source are dropped (only test and factory closure still hold the
        // Notify), and nothing restarts the loop.
        assert_eq!(Arc::strong_count(&entered), 2);
        fx.sup.sync_now(fx.acc);
        tokio::time::sleep(POLL_INTERVAL * 3).await;
        assert_eq!(fx.connects().len(), 1);
        assert_eq!(fx.account().sync_state, SyncState::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_stops_all_loops() {
        let entered = Arc::new(Notify::new());
        let e = entered.clone();
        let fx = Fx::new(Some("pw"), move |_| hanging(&e));
        fx.sup.start_account(fx.acc).await;
        entered.notified().await;
        fx.sup.shutdown().await;
        assert_eq!(fx.account().sync_state, SyncState::Idle);
        assert_eq!(Arc::strong_count(&entered), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn start_account_twice_runs_one_loop_and_restart_works() {
        let mut fx = Fx::new(Some("pw"), |_| Err(SyncError::Auth));
        fx.sup.start_account(fx.acc).await;
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::AuthFailed)
            .await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(fx.connects().len(), 1);
        fx.sup.stop_account(fx.acc).await;
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.connects().len() >= 2).await;
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn stale_syncing_state_is_reset_on_start() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| {
                let id = accounts::insert(c, &new_account("a@x.de"), 1)?;
                accounts::set_state(c, id, SyncState::Syncing, None)?;
                Ok(id)
            })
            .unwrap();
        let factory = TestFactory {
            calls: Calls::default(),
            script: Box::new(|_| conn_err()),
        };
        let _sup = Supervisor::new(db.clone(), Arc::new(MemoryStore::default()), factory);
        let a = db.read(|c| accounts::get(c, acc)).unwrap();
        assert_eq!(a.sync_state, SyncState::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn panic_in_cycle_sets_error_and_retries_after_backoff() {
        let mut fx = Fx::new(Some("pw"), |n| {
            if n == 0 {
                Ok(TestSource {
                    fake: FakeSource::default(),
                    hang: None,
                    panic: true,
                })
            } else {
                ok_source()
            }
        });
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::Error)
            .await;
        assert_eq!(last_error(&fx), UiMessage::new(Code::SyncInternal));
        fx.wait(|f| f.account().last_sync_at.is_some()).await;
        assert_eq!(gaps(&fx.connects()), vec![30]);
        assert_eq!(fx.account().sync_state, SyncState::Idle);
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn pending_texts_start_the_next_cycle_right_away() {
        let big = || {
            let inbox = FakeFolder {
                role: Some(FolderRole::Inbox),
                ..FakeFolder::new(1..=1500)
            };
            Ok(TestSource {
                fake: FakeSource::with(vec![("INBOX", inbox)]),
                hang: None,
                panic: false,
            })
        };
        let mut fx = Fx::new(Some("pw"), move |_| big());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.connects().len() >= 3).await;
        // Cycle 1 hits the text budget, cycle 2 follows at once and finishes, then the poll wait.
        assert_eq!(gaps(&fx.connects()[..3]), vec![0, 120]);
        let st = fx
            .db
            .read(|c| crate::status::account_status(c, fx.acc))
            .unwrap();
        assert_eq!(st.text_synced, 1500);
        assert!(fx.account().last_sync_at.is_some());
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn subscribers_are_notified_on_progress() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        let start = *fx.rx.borrow();
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().last_sync_at.is_some()).await;
        // State changes alone (syncing, synced) account for 2; the engine's progress
        // callbacks (headers, texts) add the rest.
        assert!(*fx.rx.borrow() - start > 2);
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn sync_now_signals_a_status_change() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().last_sync_at.is_some()).await;
        fx.rx.borrow_and_update();
        // Checked right away, before the woken loop has run: the signal comes from
        // `sync_now` itself, not from the sync it triggers.
        fx.sup.sync_now(fx.acc);
        assert!(fx.rx.has_changed().unwrap());
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn sync_now_signals_a_change_for_an_account_without_a_loop() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        fx.rx.borrow_and_update();
        fx.sup.sync_now(fx.acc); // no start_account: no loop runs
        assert!(fx.rx.has_changed().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn sync_all_wakes_every_running_loop() {
        let mut fx = Fx::new(Some("pw"), |_| Err(SyncError::Auth));
        fx.sup.start_account(fx.acc).await;
        fx.wait(|f| f.account().sync_state == SyncState::AuthFailed)
            .await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(fx.connects().len(), 1);
        fx.sup.sync_all();
        fx.wait(|f| f.connects().len() >= 2).await;
        fx.sup.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn sync_all_without_running_loops_still_signals_a_change() {
        let mut fx = Fx::new(Some("pw"), |_| ok_source());
        fx.rx.borrow_and_update();
        fx.sup.sync_all();
        assert!(fx.rx.has_changed().unwrap());
    }
}
