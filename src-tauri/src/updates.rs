//! App updates from the GitHub releases: a background check (when switched on), the status for
//! the settings page and the notice, and the install (download, shut down, install, restart).
//!
//! `tauri-plugin-updater` is used only from here (no plugin permissions for the window); it sits
//! behind [`UpdateSource`] so the logic is tested without a network.

use std::ffi::OsStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::util::unix_now;
use mailbrain_core::Db;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::commands::{blocking_msg, user_error, AppState};

/// Event with an [`UpdateStatus`] when the background check found a version.
pub const UPDATE_AVAILABLE: &str = "update-available";
/// The release page, for installs that cannot update themselves (`.deb`).
pub const RELEASE_URL: &str = "https://github.com/OSULZER/osulzer-mailbrain/releases/latest";
/// How often the background loop asks [`should_check`].
const LOOP_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Time between two automatic checks after a successful one.
const CHECK_INTERVAL: i64 = 86_400;
/// Time before the next automatic check after a failed one (offline start).
const RETRY_INTERVAL: i64 = 3_600;

/// A newer version the update endpoint announced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub version: String,
    pub notes: Option<String>,
}

/// Where updates come from; the real one is [`PluginSource`]. `download` and `install` act on
/// the update the last `check` found.
#[async_trait]
pub trait UpdateSource: Send + Sync {
    async fn check(&self) -> Result<Option<Available>, String>;
    async fn download(&self) -> Result<Vec<u8>, String>;
    async fn install(&self, bytes: Vec<u8>) -> Result<(), String>;
}

/// Stopping the app's services and starting it again; injected so tests can count calls.
#[async_trait]
pub trait Lifecycle: Send + Sync {
    async fn shutdown(&self);
    fn restart(&self);
}

/// Whether this install can replace itself or the user is sent to the release page.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    SelfUpdate,
    DownloadPage,
}

/// The updater replaces only an AppImage on Linux (it sets `APPIMAGE`); a `.deb` install gets
/// the release page.
pub fn install_kind(os: &str, appimage: Option<&OsStr>) -> InstallKind {
    if os == "linux" && appimage.is_none() {
        InstallKind::DownloadPage
    } else {
        InstallKind::SelfUpdate
    }
}

/// What the settings page and the notice show.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct UpdateStatus {
    pub current: String,
    pub enabled: bool,
    pub available: Option<String>,
    pub notes: Option<String>,
    /// The user dismissed the notice for exactly this version.
    pub dismissed: bool,
    pub install_kind: InstallKind,
    /// Unix seconds of the last check in this run of the app.
    pub last_checked: Option<i64>,
    pub error: Option<UiMessage>,
    pub release_url: String,
}

/// Switched off: never. Otherwise when never checked in this run, a day has passed since a
/// successful check or an hour since a failed one.
pub fn should_check(enabled: bool, last: Option<i64>, last_failed: bool, now: i64) -> bool {
    let interval = if last_failed {
        RETRY_INTERVAL
    } else {
        CHECK_INTERVAL
    };
    enabled && last.is_none_or(|last| now - last >= interval)
}

/// The result of the last check, kept in memory only.
#[derive(Debug, Default)]
struct UpdateState {
    last_checked: Option<i64>,
    available: Option<Available>,
    error: Option<UiMessage>,
}

/// The update part of the app state (managed by Tauri next to `AppState`).
pub struct Updates {
    source: Arc<dyn UpdateSource>,
    state: Mutex<UpdateState>,
    current: String,
    kind: InstallKind,
    /// One check or install at a time: `download` uses what the last `check` found.
    busy: tokio::sync::Mutex<()>,
}

/// The two stored settings: automatic check on, dismissed version.
fn read_settings(db: &Db) -> Result<(bool, Option<String>), UiMessage> {
    db.read(|c| {
        Ok((
            settings::get_update_check(c)?,
            settings::get_update_dismissed(c)?,
        ))
    })
    .map_err(|e| user_error(&e))
}

impl Updates {
    pub fn new(source: Arc<dyn UpdateSource>, current: String, kind: InstallKind) -> Self {
        Updates {
            source,
            state: Mutex::default(),
            current,
            kind,
            busy: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, UpdateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn compose(&self, enabled: bool, dismissed: Option<String>) -> UpdateStatus {
        let state = self.lock();
        let available = state.available.clone();
        UpdateStatus {
            current: self.current.clone(),
            enabled,
            dismissed: available
                .as_ref()
                .is_some_and(|a| dismissed.as_deref() == Some(a.version.as_str())),
            notes: available.as_ref().and_then(|a| a.notes.clone()),
            available: available.map(|a| a.version),
            install_kind: self.kind,
            last_checked: state.last_checked,
            error: state.error.clone(),
            release_url: RELEASE_URL.to_string(),
        }
    }

    /// The status from the stored settings and the last check.
    pub fn status(&self, db: &Db) -> Result<UpdateStatus, UiMessage> {
        let (enabled, dismissed) = read_settings(db)?;
        Ok(self.compose(enabled, dismissed))
    }

    /// Asks the source and records the result; the caller holds `busy`.
    async fn run_check(&self, now: i64) {
        let result = self.source.check().await;
        let mut state = self.lock();
        state.last_checked = Some(now);
        match result {
            Ok(found) => {
                state.available = found;
                state.error = None;
            }
            Err(_) => state.error = Some(UiMessage::new(Code::UpdateCheckFailed)),
        }
    }

    /// Asks the source, whatever the switch says. A failed check is part of the status, not an
    /// error: offline is no reason for a dialog.
    pub async fn check_now(&self, db: &Db, now: i64) -> Result<UpdateStatus, UiMessage> {
        {
            let _busy = self.busy.lock().await;
            self.run_check(now).await;
        }
        self.status(db)
    }

    /// One pass of the background loop: checks when [`should_check`] says so (the switch is read
    /// anew each time). `Some` when that check found a version.
    pub async fn tick(&self, db: &Db, now: i64) -> Result<Option<UpdateStatus>, UiMessage> {
        let (enabled, _) = read_settings(db)?;
        let (last, failed) = {
            let state = self.lock();
            (state.last_checked, state.error.is_some())
        };
        if !should_check(enabled, last, failed, now) {
            return Ok(None);
        }
        {
            let _busy = self.busy.lock().await;
            self.run_check(now).await;
        }
        let status = self.status(db)?;
        Ok(status.available.is_some().then_some(status))
    }

    pub fn set_enabled(&self, db: &Db, on: bool) -> Result<UpdateStatus, UiMessage> {
        db.write(|tx| settings::set_update_check(tx, on))
            .map_err(|e| user_error(&e))?;
        self.status(db)
    }

    pub fn dismiss(&self, db: &Db, version: &str) -> Result<UpdateStatus, UiMessage> {
        db.write(|tx| settings::set_update_dismissed(tx, version))
            .map_err(|e| user_error(&e))?;
        self.status(db)
    }

    /// Download first (the plugin checks the signature); only then shut down, install and
    /// restart. A failed download leaves the app running. After the shutdown the app restarts
    /// even when the install failed: its services are stopped, so running on is no option.
    pub async fn install(&self, life: &dyn Lifecycle) -> Result<(), UiMessage> {
        let failed = || UiMessage::new(Code::UpdateInstallFailed);
        if self.kind != InstallKind::SelfUpdate {
            return Err(failed());
        }
        let _busy = self.busy.lock().await;
        let bytes = self.source.download().await.map_err(|_| failed())?;
        life.shutdown().await;
        let installed = self.source.install(bytes).await;
        life.restart();
        installed.map_err(|_| failed())
    }
}

/// The real source: `tauri-plugin-updater`, keeping the update `check` found for `download`.
pub struct PluginSource {
    app: AppHandle,
    found: Mutex<Option<Update>>,
}

impl PluginSource {
    pub fn new(app: AppHandle) -> Self {
        PluginSource {
            app,
            found: Mutex::new(None),
        }
    }

    fn found(&self) -> Result<Update, String> {
        self.found
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "no update found".to_string())
    }
}

#[async_trait]
impl UpdateSource for PluginSource {
    async fn check(&self) -> Result<Option<Available>, String> {
        let update = self
            .app
            .updater()
            .map_err(|e| e.to_string())?
            .check()
            .await
            .map_err(|e| e.to_string())?;
        let available = update.as_ref().map(|u| Available {
            version: u.version.clone(),
            notes: u.body.clone(),
        });
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = update;
        Ok(available)
    }

    async fn download(&self) -> Result<Vec<u8>, String> {
        self.found()?
            .download(|_, _| {}, || {})
            .await
            .map_err(|e| e.to_string())
    }

    async fn install(&self, bytes: Vec<u8>) -> Result<(), String> {
        // On Windows this starts the installer and ends the process.
        self.found()?.install(bytes).map_err(|e| e.to_string())
    }
}

/// Shutdown and restart of the running app.
struct AppLifecycle(AppHandle);

#[async_trait]
impl Lifecycle for AppLifecycle {
    async fn shutdown(&self) {
        self.0.state::<AppState>().shutdown().await;
    }
    fn restart(&self) {
        self.0.restart()
    }
}

/// The update state for this install, to be managed by Tauri.
pub fn create(app: &AppHandle) -> Arc<Updates> {
    Arc::new(Updates::new(
        Arc::new(PluginSource::new(app.clone())),
        app.package_info().version.to_string(),
        install_kind(
            std::env::consts::OS,
            std::env::var_os("APPIMAGE").as_deref(),
        ),
    ))
}

/// Every `LOOP_INTERVAL` (the first pass at once, so a start checks): asks `tick` and emits
/// `update-available` on a find. A detached task: it never holds up the exit.
pub fn spawn_loop(app: AppHandle, db: Db, updates: Arc<Updates>) {
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(LOOP_INTERVAL);
        loop {
            tick.tick().await;
            if let Ok(Some(status)) = updates.tick(&db, unix_now()).await {
                let _ = app.emit(UPDATE_AVAILABLE, status);
            }
        }
    });
}

type UpdatesState<'a> = State<'a, Arc<Updates>>;

#[tauri::command]
pub async fn get_update_status(
    state: State<'_, AppState>,
    updates: UpdatesState<'_>,
) -> Result<UpdateStatus, UiMessage> {
    let (db, u) = (state.db.clone(), updates.inner().clone());
    blocking_msg(move || u.status(&db)).await
}

#[tauri::command]
pub async fn check_for_update(
    state: State<'_, AppState>,
    updates: UpdatesState<'_>,
) -> Result<UpdateStatus, UiMessage> {
    updates.check_now(&state.db, unix_now()).await
}

#[tauri::command]
pub async fn set_update_check(
    on: bool,
    state: State<'_, AppState>,
    updates: UpdatesState<'_>,
) -> Result<UpdateStatus, UiMessage> {
    let (db, u) = (state.db.clone(), updates.inner().clone());
    blocking_msg(move || u.set_enabled(&db, on)).await
}

#[tauri::command]
pub async fn dismiss_update(
    version: String,
    state: State<'_, AppState>,
    updates: UpdatesState<'_>,
) -> Result<UpdateStatus, UiMessage> {
    let (db, u) = (state.db.clone(), updates.inner().clone());
    blocking_msg(move || u.dismiss(&db, &version)).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle, updates: UpdatesState<'_>) -> Result<(), UiMessage> {
    updates.install(&AppLifecycle(app)).await
}

/// Opens the fixed release page in the browser. The URL is never taken from the window.
#[tauri::command]
pub fn open_release_page(app: AppHandle) -> Result<(), UiMessage> {
    app.opener()
        .open_url(RELEASE_URL, None::<&str>)
        .map_err(|_| UiMessage::new(Code::OpenFailed))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const NOW: i64 = 2_000_000_000;

    /// Counts calls and logs their order; each answer can be set.
    #[derive(Default)]
    struct Fake {
        found: Mutex<Option<Result<Option<Available>, String>>>,
        download_err: bool,
        checks: AtomicUsize,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Fake {
        fn finding(version: &str) -> Fake {
            let f = Fake::default();
            f.set_found(version);
            f
        }
        fn set_found(&self, version: &str) {
            *self.found.lock().unwrap() = Some(Ok(Some(Available {
                version: version.into(),
                notes: Some("notes".into()),
            })));
        }
    }

    #[async_trait]
    impl UpdateSource for Fake {
        async fn check(&self) -> Result<Option<Available>, String> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            self.found.lock().unwrap().clone().unwrap_or(Ok(None))
        }
        async fn download(&self) -> Result<Vec<u8>, String> {
            self.log.lock().unwrap().push("download");
            if self.download_err {
                Err("bad signature".into())
            } else {
                Ok(vec![1, 2, 3])
            }
        }
        async fn install(&self, bytes: Vec<u8>) -> Result<(), String> {
            assert_eq!(bytes, vec![1, 2, 3]);
            self.log.lock().unwrap().push("install");
            Ok(())
        }
    }

    struct Life {
        shutdowns: AtomicUsize,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Life {
        fn new(log: Arc<Mutex<Vec<&'static str>>>) -> Life {
            Life {
                shutdowns: AtomicUsize::new(0),
                log,
            }
        }
    }

    #[async_trait]
    impl Lifecycle for Life {
        async fn shutdown(&self) {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
            self.log.lock().unwrap().push("shutdown");
        }
        fn restart(&self) {
            self.log.lock().unwrap().push("restart");
        }
    }

    fn updates(source: Arc<Fake>, kind: InstallKind) -> Updates {
        Updates::new(source, "0.1.0".into(), kind)
    }

    #[test]
    fn should_check_respects_switch_and_interval() {
        assert!(!should_check(false, None, false, NOW));
        assert!(!should_check(false, Some(NOW - 1_000_000), false, NOW));
        assert!(should_check(true, None, false, NOW));
        assert!(!should_check(true, Some(NOW - 86_399), false, NOW));
        assert!(should_check(true, Some(NOW - 86_400), false, NOW));
    }

    #[test]
    fn failed_check_retries_after_an_hour() {
        assert!(!should_check(true, Some(NOW - 3_599), true, NOW));
        assert!(should_check(true, Some(NOW - 3_600), true, NOW));
        assert!(!should_check(false, Some(NOW - 3_600), true, NOW));
    }

    #[test]
    fn loop_never_checks_when_disabled() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| settings::set_update_check(tx, false))
            .unwrap();
        let fake = Arc::new(Fake::finding("0.2.0"));
        let u = updates(fake.clone(), InstallKind::SelfUpdate);
        tauri::async_runtime::block_on(async {
            assert_eq!(u.tick(&db, NOW).await.unwrap(), None);
            assert_eq!(u.tick(&db, NOW + 10 * 86_400).await.unwrap(), None);
        });
        assert_eq!(fake.checks.load(Ordering::SeqCst), 0);
        assert_eq!(u.status(&db).unwrap().last_checked, None);

        // Switched on, the next pass checks and reports the find; the one after waits a day.
        db.write(|tx| settings::set_update_check(tx, true)).unwrap();
        tauri::async_runtime::block_on(async {
            let found = u.tick(&db, NOW).await.unwrap().expect("found");
            assert_eq!(found.available.as_deref(), Some("0.2.0"));
            assert_eq!(u.tick(&db, NOW + 60).await.unwrap(), None);
        });
        assert_eq!(fake.checks.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn check_failure_is_status_not_error() {
        let db = Db::open_in_memory().unwrap();
        // Off: "check now" still asks.
        db.write(|tx| settings::set_update_check(tx, false))
            .unwrap();
        let fake = Arc::new(Fake::default());
        *fake.found.lock().unwrap() = Some(Err("offline".into()));
        let u = updates(fake.clone(), InstallKind::SelfUpdate);
        let status = tauri::async_runtime::block_on(u.check_now(&db, NOW)).unwrap();
        assert_eq!(fake.checks.load(Ordering::SeqCst), 1);
        assert_eq!(status.error.unwrap().code, Code::UpdateCheckFailed);
        assert_eq!(status.last_checked, Some(NOW));
        assert_eq!(status.available, None);
        assert!(!status.enabled);

        // The next good check clears the error.
        fake.set_found("0.2.0");
        let status = tauri::async_runtime::block_on(u.check_now(&db, NOW + 5)).unwrap();
        assert_eq!(status.error, None);
        assert_eq!(status.available.as_deref(), Some("0.2.0"));
        assert_eq!(status.notes.as_deref(), Some("notes"));
    }

    #[test]
    fn dismissal_only_hides_that_version() {
        let db = Db::open_in_memory().unwrap();
        let fake = Arc::new(Fake::finding("0.2.0"));
        let u = updates(fake.clone(), InstallKind::SelfUpdate);
        let status = tauri::async_runtime::block_on(u.check_now(&db, NOW)).unwrap();
        assert!(!status.dismissed);
        let status = u.dismiss(&db, "0.2.0").unwrap();
        assert!(status.dismissed);
        assert_eq!(status.available.as_deref(), Some("0.2.0"));

        fake.set_found("0.2.1");
        let status = tauri::async_runtime::block_on(u.check_now(&db, NOW + 5)).unwrap();
        assert_eq!(status.available.as_deref(), Some("0.2.1"));
        assert!(!status.dismissed);
    }

    #[test]
    fn failed_download_does_not_shut_down() {
        let fake = Arc::new(Fake {
            download_err: true,
            ..Fake::default()
        });
        let life = Life::new(fake.log.clone());
        let u = updates(fake.clone(), InstallKind::SelfUpdate);
        let err = tauri::async_runtime::block_on(u.install(&life)).unwrap_err();
        assert_eq!(err.code, Code::UpdateInstallFailed);
        assert_eq!(life.shutdowns.load(Ordering::SeqCst), 0);
        assert_eq!(*fake.log.lock().unwrap(), vec!["download"]);
    }

    #[test]
    fn install_runs_download_shutdown_install_in_order() {
        let fake = Arc::new(Fake::finding("0.2.0"));
        let life = Life::new(fake.log.clone());
        let u = updates(fake.clone(), InstallKind::SelfUpdate);
        tauri::async_runtime::block_on(u.install(&life)).unwrap();
        assert_eq!(
            *fake.log.lock().unwrap(),
            vec!["download", "shutdown", "install", "restart"]
        );
        assert_eq!(life.shutdowns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn download_page_installs_never_touch_the_app() {
        let fake = Arc::new(Fake::finding("0.2.0"));
        let life = Life::new(fake.log.clone());
        let u = updates(fake.clone(), InstallKind::DownloadPage);
        let err = tauri::async_runtime::block_on(u.install(&life)).unwrap_err();
        assert_eq!(err.code, Code::UpdateInstallFailed);
        assert!(fake.log.lock().unwrap().is_empty());
    }

    #[test]
    fn deb_gets_download_page() {
        assert_eq!(install_kind("linux", None), InstallKind::DownloadPage);
        assert_eq!(
            install_kind("linux", Some(OsStr::new("x.AppImage"))),
            InstallKind::SelfUpdate
        );
        assert_eq!(install_kind("windows", None), InstallKind::SelfUpdate);
        assert_eq!(install_kind("macos", None), InstallKind::SelfUpdate);
    }

    #[test]
    fn status_serializes_snake_case_with_release_url() {
        let db = Db::open_in_memory().unwrap();
        let u = updates(Arc::new(Fake::default()), InstallKind::DownloadPage);
        let json = serde_json::to_value(u.status(&db).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "current": "0.1.0",
                "enabled": true,
                "available": null,
                "notes": null,
                "dismissed": false,
                "install_kind": "download_page",
                "last_checked": null,
                "error": null,
                "release_url": RELEASE_URL,
            })
        );
    }

    #[test]
    fn updater_config_points_at_the_github_releases() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"],
            serde_json::json!([
                "https://github.com/OSULZER/osulzer-mailbrain/releases/latest/download/latest.json"
            ])
        );
        assert_eq!(updater["windows"]["installMode"], "passive");
        assert!(updater["pubkey"].as_str().is_some_and(|k| !k.is_empty()));
    }
}
