//! Starting the app when it is not running: the bridge spawns it detached and hidden in the
//! tray, at most once per [`LAUNCH_EVERY`]. The single-instance plugin of the app turns a
//! second start into a no-op, so a launch never doubles a running app.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Same values as `HIDDEN_ARG` and `APP_PATH_FILE` in `src-tauri/src/startup.rs` (the bridge
/// does not depend on the app crate): the start argument for a start without the window, and
/// the file in the app data folder with the path of the app (UTF-8, no newline).
pub const HIDDEN_ARG: &str = "--hidden";
pub const APP_PATH_FILE: &str = "app-path";
/// The app identifier; Tauri's `app_data_dir()` is the platform data folder plus this name.
const IDENTIFIER: &str = "at.osulzer.mailbrain";
/// The app executable next to the bridge in an installation.
const SIBLING: &str = if cfg!(windows) {
    "mailbrain.exe"
} else {
    "mailbrain"
};

/// At most one launch per bridge process in this time.
pub const LAUNCH_EVERY: Duration = Duration::from_secs(60);
const WAIT: Duration = Duration::from_secs(30);
const INTERVAL: Duration = Duration::from_millis(500);

/// The app to start: the recorded path if that file exists, else the sibling `mailbrain[.exe]`
/// next to the bridge if it exists, else `None`.
pub fn app_to_launch(recorded: Option<PathBuf>, bridge_exe: &Path) -> Option<PathBuf> {
    let sibling = bridge_exe.with_file_name(SIBLING);
    recorded
        .into_iter()
        .chain(std::iter::once(sibling))
        .find(|p| p.is_file())
}

/// The path the app recorded in `data_dir`, if any.
fn read_app_path(data_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(data_dir.join(APP_PATH_FILE)).ok()?;
    let text = text.trim_end_matches(['\r', '\n']);
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// The working directory of the started app: its own folder, else the home folder. Never the
/// client's: on Windows a running process's working directory cannot be deleted or renamed,
/// so the tray app would lock the client's project folder.
fn launch_dir(app: &Path) -> Option<PathBuf> {
    app.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(dirs::home_dir)
}

/// Starts `app` with [`HIDDEN_ARG`], detached from the bridge: no inherited stdio (stdout is
/// the MCP channel), no console window, its own process group, so it outlives the bridge.
fn spawn_detached(app: &Path) -> std::io::Result<()> {
    let mut command = Command::new(app);
    if let Some(dir) = launch_dir(app) {
        command.current_dir(dir);
    }
    command
        .arg(HIDDEN_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let flags = DETACHED_PROCESS | CREATE_NO_WINDOW;
        // Out of the client's job, so closing the client does not end the app; a job that
        // forbids breaking away refuses the start, then it starts inside the job.
        command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
        if command.spawn().is_ok() {
            return Ok(());
        }
        command.creation_flags(flags);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn().map(drop)
}

/// The real launch: the installed app, never a dev build.
fn launch_app() -> Result<(), String> {
    if cfg!(debug_assertions) {
        return Err("this bridge is a dev build".into());
    }
    let bridge = std::env::current_exe().map_err(|e| format!("no own path: {e}"))?;
    let recorded = dirs::data_dir().and_then(|d| read_app_path(&d.join(IDENTIFIER)));
    let app = app_to_launch(recorded, &bridge).ok_or("no Mailbrain app found")?;
    spawn_detached(&app).map_err(|e| format!("{}: {e}", app.display()))
}

/// Allows one launch, then none until `every` has passed.
struct Gate {
    every: Duration,
    last: Option<Instant>,
}

impl Gate {
    fn new(every: Duration) -> Gate {
        Gate { every, last: None }
    }

    fn allow(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < self.every)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

type Launch = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Starts the app when the bridge finds it not running, then says how long to wait for it.
pub struct Starter {
    launch: Launch,
    gate: Mutex<Gate>,
    /// How long the bridge waits for a started app to answer.
    pub wait: Duration,
    /// How often it asks in that time.
    pub interval: Duration,
}

impl Starter {
    pub fn new(launch: impl Fn() -> Result<(), String> + Send + Sync + 'static) -> Starter {
        Starter {
            launch: Box::new(launch),
            gate: Mutex::new(Gate::new(LAUNCH_EVERY)),
            wait: WAIT,
            interval: INTERVAL,
        }
    }

    /// The installed app.
    pub fn app() -> Starter {
        Starter::new(launch_app)
    }

    /// Launches the app if the gate allows; true when it was started. Why it was not is
    /// written to stderr.
    pub fn start(&self) -> bool {
        let allowed = self
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .allow(Instant::now());
        if !allowed {
            return false;
        }
        match (self.launch)() {
            Ok(()) => {
                eprintln!("mailbrain-mcp-stdio: starting Mailbrain");
                true
            }
            Err(why) => {
                eprintln!("mailbrain-mcp-stdio: cannot start Mailbrain: {why}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recorded_app_wins_then_the_sibling_then_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let bridge = tmp.path().join(if cfg!(windows) {
            "mailbrain-mcp-stdio.exe"
        } else {
            "mailbrain-mcp-stdio"
        });
        let sibling = tmp.path().join(SIBLING);
        let recorded = tmp.path().join("installed").join("mailbrain.exe");
        assert_eq!(app_to_launch(Some(recorded.clone()), &bridge), None);
        assert_eq!(app_to_launch(None, &bridge), None);
        std::fs::write(&sibling, "").unwrap();
        assert_eq!(
            app_to_launch(Some(recorded.clone()), &bridge),
            Some(sibling.clone())
        );
        assert_eq!(app_to_launch(None, &bridge), Some(sibling.clone()));
        std::fs::create_dir_all(recorded.parent().unwrap()).unwrap();
        std::fs::write(&recorded, "").unwrap();
        assert_eq!(
            app_to_launch(Some(recorded.clone()), &bridge),
            Some(recorded)
        );
        // A directory is nothing to start.
        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(app_to_launch(Some(dir), &bridge), Some(sibling));
    }

    #[test]
    fn the_recorded_path_is_read_without_a_trailing_newline() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(read_app_path(tmp.path()), None);
        std::fs::write(tmp.path().join(APP_PATH_FILE), "").unwrap();
        assert_eq!(read_app_path(tmp.path()), None);
        std::fs::write(
            tmp.path().join(APP_PATH_FILE),
            "C:\\Pro gramme\\mailbrain.exe",
        )
        .unwrap();
        assert_eq!(
            read_app_path(tmp.path()),
            Some(PathBuf::from("C:\\Pro gramme\\mailbrain.exe"))
        );
        std::fs::write(tmp.path().join(APP_PATH_FILE), "/opt/ä/mailbrain\r\n").unwrap();
        assert_eq!(
            read_app_path(tmp.path()),
            Some(PathBuf::from("/opt/ä/mailbrain"))
        );
        assert_eq!(APP_PATH_FILE, "app-path");
        assert_eq!(HIDDEN_ARG, "--hidden");
    }

    #[test]
    fn the_gate_allows_one_launch_per_minute() {
        let mut gate = Gate::new(LAUNCH_EVERY);
        let t0 = Instant::now();
        assert!(gate.allow(t0));
        assert!(!gate.allow(t0 + Duration::from_secs(1)));
        assert!(!gate.allow(t0 + Duration::from_secs(59)));
        assert!(gate.allow(t0 + Duration::from_secs(60)));
        assert!(!gate.allow(t0 + Duration::from_secs(61)));
        assert_eq!(LAUNCH_EVERY, Duration::from_secs(60));
    }

    #[test]
    fn a_starter_launches_once_until_the_gate_opens_again() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let starter = Starter::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        assert!(starter.start());
        assert!(!starter.start());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(starter.wait, Duration::from_secs(30));
        assert_eq!(starter.interval, Duration::from_millis(500));
    }

    #[test]
    fn a_failed_launch_counts_as_no_launch() {
        let starter = Starter::new(|| Err("no Mailbrain app found".into()));
        assert!(!starter.start());
    }

    #[test]
    fn the_app_starts_in_its_own_folder_else_in_home() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("OSULZER Mailbrain").join(SIBLING);
        assert_eq!(launch_dir(&app), Some(tmp.path().join("OSULZER Mailbrain")));
        // A bare name has no folder: home (never the client's working directory).
        assert_eq!(launch_dir(Path::new(SIBLING)), dirs::home_dir());
    }

    #[test]
    fn a_missing_app_cannot_be_spawned() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(spawn_detached(&tmp.path().join("missing")).is_err());
    }
}
