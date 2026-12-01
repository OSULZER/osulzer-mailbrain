//! Start at login (hidden in the tray) and the recorded app path.
//!
//! `tauri-plugin-autostart` is used only from here (no plugin permissions for the window). It
//! registers the exe with [`HIDDEN_ARG`]; under an AppImage it takes `$APPIMAGE` itself (not the
//! mount path, which is gone after a reboot). Dev builds never switch it and never write the
//! app path: they share the data folder with an installed release.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::Db;
use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_autostart::{AutoLaunchManager, ManagerExt};

use crate::commands::blocking_msg;

/// The argument the login start passes: the app starts in the tray without its window.
pub const HIDDEN_ARG: &str = "--hidden";
/// File in the data folder with the path of the app (UTF-8, no newline), for the stdio bridge.
pub const APP_PATH_FILE: &str = "app-path";

/// Whether the switch can be used: only in a release build.
pub const AVAILABLE: bool = !cfg!(debug_assertions);

/// True when the arguments (the program name first) contain exactly [`HIDDEN_ARG`].
pub fn starts_hidden(args: &[String]) -> bool {
    args.iter().skip(1).any(|a| a == HIDDEN_ARG)
}

/// The path that starts this app again: the AppImage file when running from one, else `exe`.
pub fn app_path_to_record(exe: &Path, appimage: Option<&OsStr>) -> PathBuf {
    match appimage {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => exe.to_path_buf(),
    }
}

/// The first start of a release build switches the start at login on; later starts leave it.
pub fn first_start_enables(initialized: bool) -> bool {
    !initialized
}

/// Writes [`APP_PATH_FILE`] atomically (temporary file, then rename over the old one).
pub fn write_app_path(data_dir: &Path, path: &Path) -> io::Result<()> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "app path is not UTF-8"))?;
    let tmp = data_dir.join(format!("{APP_PATH_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, data_dir.join(APP_PATH_FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The login start of the system; the real one is the plugin's [`AutoLaunchManager`].
pub trait Launcher {
    fn is_enabled(&self) -> Result<bool, String>;
    fn enable(&self) -> Result<(), String>;
    fn disable(&self) -> Result<(), String>;
}

impl Launcher for AutoLaunchManager {
    fn is_enabled(&self) -> Result<bool, String> {
        AutoLaunchManager::is_enabled(self).map_err(|e| e.to_string())
    }
    fn enable(&self) -> Result<(), String> {
        AutoLaunchManager::enable(self).map_err(|e| e.to_string())
    }
    fn disable(&self) -> Result<(), String> {
        AutoLaunchManager::disable(self).map_err(|e| e.to_string())
    }
}

/// What the settings page shows.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutostartStatus {
    pub enabled: bool,
    /// False in a dev build: the switch is shown disabled.
    pub available: bool,
}

/// The state as the system reports it; an unreadable state counts as off.
pub fn status(l: &dyn Launcher, available: bool) -> AutostartStatus {
    AutostartStatus {
        enabled: l.is_enabled().unwrap_or(false),
        available,
    }
}

/// Switches the login start where `available`; elsewhere only reports the state.
pub fn set(l: &dyn Launcher, available: bool, on: bool) -> Result<AutostartStatus, UiMessage> {
    if available {
        let result = if on { l.enable() } else { l.disable() };
        result.map_err(|_| UiMessage::new(Code::AutostartFailed))?;
    }
    Ok(status(l, available))
}

/// On the first start (flag not set) switches the login start on and sets the flag, even when
/// that failed (logged): the user can switch it on, and no start tries again. An unreadable
/// flag does nothing.
pub fn initialize(db: &Db, l: &dyn Launcher) {
    let Ok(done) = db.read(settings::get_autostart_initialized) else {
        return;
    };
    if !first_start_enables(done) {
        return;
    }
    if let Err(e) = l.enable() {
        eprintln!("Mailbrain: could not switch on the start at login: {e}");
    }
    if let Err(e) = db.write(|tx| settings::set_autostart_initialized(tx, true)) {
        eprintln!("Mailbrain: could not store the start-at-login flag: {e}");
    }
}

/// Release builds only: records the app path and runs the first-start step. Errors are logged;
/// they never fail the start.
pub fn on_release_start(app: &AppHandle, db: &Db, data_dir: &Path) {
    match std::env::current_exe() {
        Ok(exe) => {
            let path = app_path_to_record(&exe, std::env::var_os("APPIMAGE").as_deref());
            if let Err(e) = write_app_path(data_dir, &path) {
                eprintln!("Mailbrain: could not write {APP_PATH_FILE}: {e}");
            }
        }
        Err(e) => eprintln!("Mailbrain: could not find the app path: {e}"),
    }
    initialize(db, &*app.autolaunch());
}

#[tauri::command]
pub async fn get_autostart(app: AppHandle) -> Result<AutostartStatus, UiMessage> {
    blocking_msg(move || Ok(status(&*app.autolaunch(), AVAILABLE))).await
}

#[tauri::command]
pub async fn set_autostart(on: bool, app: AppHandle) -> Result<AutostartStatus, UiMessage> {
    blocking_msg(move || set(&*app.autolaunch(), AVAILABLE, on)).await
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use mailbrain_core::db::settings;
    use mailbrain_core::i18n::message::Code;
    use mailbrain_core::Db;

    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_exact_hidden_flag_starts_hidden() {
        assert!(starts_hidden(&args(&["mailbrain", "--hidden"])));
        assert!(!starts_hidden(&args(&["mailbrain"])));
        assert!(!starts_hidden(&args(&["mailbrain", "--hiddenx"])));
        assert!(!starts_hidden(&[]));
        assert_eq!(HIDDEN_ARG, "--hidden");
    }

    #[test]
    fn the_appimage_path_wins_over_the_exe() {
        let exe = Path::new("/tmp/.mount_abc/usr/bin/mailbrain");
        assert_eq!(
            app_path_to_record(exe, Some(OsStr::new("/home/u/Mailbrain.AppImage"))),
            PathBuf::from("/home/u/Mailbrain.AppImage")
        );
        assert_eq!(app_path_to_record(exe, None), exe.to_path_buf());
        // An empty variable is no AppImage.
        assert_eq!(app_path_to_record(exe, Some(OsStr::new(""))), exe);
    }

    #[test]
    fn only_the_first_start_enables() {
        assert!(first_start_enables(false));
        assert!(!first_start_enables(true));
    }

    #[test]
    fn the_app_path_file_holds_the_path_without_newline_and_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("old").join("mailbrain.exe");
        write_app_path(tmp.path(), &first).unwrap();
        let file = tmp.path().join(APP_PATH_FILE);
        assert_eq!(APP_PATH_FILE, "app-path");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            first.to_str().unwrap()
        );
        let second = tmp.path().join("neu ä").join("mailbrain.exe");
        write_app_path(tmp.path(), &second).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            second.to_str().unwrap()
        );
        // No temporary file is left behind.
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(APP_PATH_FILE)]);
    }

    /// Records the calls; `fail` makes enable and disable fail.
    #[derive(Default)]
    struct Fake {
        on: RefCell<bool>,
        fail: bool,
        calls: RefCell<Vec<&'static str>>,
    }

    impl Launcher for Fake {
        fn is_enabled(&self) -> Result<bool, String> {
            Ok(*self.on.borrow())
        }
        fn enable(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("enable");
            if self.fail {
                return Err("denied".into());
            }
            *self.on.borrow_mut() = true;
            Ok(())
        }
        fn disable(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("disable");
            if self.fail {
                return Err("denied".into());
            }
            *self.on.borrow_mut() = false;
            Ok(())
        }
    }

    #[test]
    fn the_first_start_enables_once_and_sets_the_flag() {
        let db = Db::open_in_memory().unwrap();
        let fake = Fake::default();
        initialize(&db, &fake);
        assert_eq!(*fake.calls.borrow(), vec!["enable"]);
        assert!(db.read(settings::get_autostart_initialized).unwrap());
        // A user who switched it off keeps it off on the next starts.
        fake.disable().unwrap();
        initialize(&db, &fake);
        assert_eq!(*fake.calls.borrow(), vec!["enable", "disable"]);
        assert!(!*fake.on.borrow());
    }

    #[test]
    fn a_failed_first_enable_still_sets_the_flag() {
        let db = Db::open_in_memory().unwrap();
        let fake = Fake {
            fail: true,
            ..Fake::default()
        };
        initialize(&db, &fake);
        assert!(db.read(settings::get_autostart_initialized).unwrap());
        initialize(&db, &fake);
        assert_eq!(*fake.calls.borrow(), vec!["enable"]);
    }

    #[test]
    fn set_switches_only_where_available() {
        let fake = Fake::default();
        assert_eq!(
            set(&fake, true, true).unwrap(),
            AutostartStatus {
                enabled: true,
                available: true
            }
        );
        assert_eq!(
            set(&fake, true, false).unwrap(),
            AutostartStatus {
                enabled: false,
                available: true
            }
        );
        // Dev build: nothing is changed, the status says why.
        assert_eq!(
            set(&fake, false, true).unwrap(),
            AutostartStatus {
                enabled: false,
                available: false
            }
        );
        assert_eq!(*fake.calls.borrow(), vec!["enable", "disable"]);
        assert_eq!(
            status(&fake, false),
            AutostartStatus {
                enabled: false,
                available: false
            }
        );
    }

    #[test]
    fn a_failed_switch_is_an_autostart_error() {
        let fake = Fake {
            fail: true,
            ..Fake::default()
        };
        assert_eq!(
            set(&fake, true, true).unwrap_err().code,
            Code::AutostartFailed
        );
    }

    #[test]
    fn status_serializes_both_fields() {
        let json = serde_json::to_value(AutostartStatus {
            enabled: true,
            available: false,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "enabled": true, "available": false })
        );
    }

    #[test]
    fn the_main_window_is_hidden_at_creation() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["app"]["windows"][0]["visible"], false);
    }
}
