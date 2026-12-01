//! Start at login (hidden in the tray) and the recorded app path.
//!
//! The login entry is written with `auto-launch` ([`LoginStart`]; the window has no access of
//! its own). It registers the quoted exe with [`HIDDEN_ARG`]; under an AppImage `$APPIMAGE`
//! (not the mount path, which is gone after a reboot). Dev builds never switch it and never
//! write the app path: they share the data folder with an installed release.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::Db;
use serde::Serialize;
use tauri::{AppHandle, Manager};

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

/// The app as the login entry names it. `auto-launch` writes `{path} {args}` unquoted into the
/// Windows `Run` value and the Linux `.desktop` `Exec` line, and the per-user install folder
/// ("OSULZER Mailbrain") has a space, so the path is quoted there; under an AppImage it is
/// `$APPIMAGE` (see [`app_path_to_record`]). macOS writes a plist array: the path stays as is.
pub fn login_command_path(exe: &Path, appimage: Option<&OsStr>) -> String {
    #[cfg(windows)]
    {
        let _ = appimage;
        format!("\"{}\"", exe.display())
    }
    #[cfg(target_os = "linux")]
    {
        desktop_exec_quoted(&app_path_to_record(exe, appimage).to_string_lossy())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = appimage;
        exe.display().to_string()
    }
}

/// One quoted argument of a `.desktop` `Exec` line: `"`, `` ` ``, `$` and `\` get a backslash
/// (Exec quoting), then every backslash is doubled (desktop-entry string escaping, applied
/// first by readers), and `%` is doubled (else a field code).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn desktop_exec_quoted(path: &str) -> String {
    let mut out = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The login start of the system; the real one is [`LoginStart`].
pub trait Launcher {
    fn is_enabled(&self) -> Result<bool, String>;
    fn enable(&self) -> Result<(), String>;
    fn disable(&self) -> Result<(), String>;
}

/// The login entry, built as `tauri-plugin-autostart` did (entry name = product name,
/// [`HIDDEN_ARG`], a LaunchAgent on macOS) but with [`login_command_path`]. Managed as app
/// state; a failed build (no own path) makes every call fail with its reason.
pub struct LoginStart(Result<AutoLaunch, String>);

impl LoginStart {
    pub fn new(app_name: &str) -> LoginStart {
        LoginStart(Self::build(app_name))
    }

    fn build(app_name: &str) -> Result<AutoLaunch, String> {
        let exe = std::env::current_exe().map_err(|e| format!("no own path: {e}"))?;
        // A LaunchAgent names the real file, not a symlink.
        #[cfg(target_os = "macos")]
        let exe = exe
            .canonicalize()
            .map_err(|e| format!("no own path: {e}"))?;
        let path = login_command_path(&exe, std::env::var_os("APPIMAGE").as_deref());
        let mut builder = AutoLaunchBuilder::new();
        builder
            .set_app_name(app_name)
            .set_app_path(&path)
            .set_args(&[HIDDEN_ARG]);
        #[cfg(target_os = "macos")]
        builder.set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent);
        builder.build().map_err(|e| e.to_string())
    }

    fn inner(&self) -> Result<&AutoLaunch, String> {
        self.0.as_ref().map_err(Clone::clone)
    }
}

impl Launcher for LoginStart {
    /// On Windows also false when the entry is disabled in the Task Manager.
    fn is_enabled(&self) -> Result<bool, String> {
        self.inner()?.is_enabled().map_err(|e| e.to_string())
    }
    /// Writes the entry again when it exists, so this also refreshes the path.
    fn enable(&self) -> Result<(), String> {
        self.inner()?.enable().map_err(|e| e.to_string())
    }
    fn disable(&self) -> Result<(), String> {
        match self.inner()?.disable() {
            // Windows reports a missing `Run` value as not found; that is already off.
            Err(auto_launch::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result.map_err(|e| e.to_string()),
        }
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
        result.map_err(|e| {
            eprintln!("Mailbrain: could not switch the start at login: {e}");
            UiMessage::new(Code::AutostartFailed)
        })?;
    }
    Ok(status(l, available))
}

/// On the first start (flag not set) switches the login start on and sets the flag, even when
/// that failed (logged): the user can switch it on, and no start tries again. Later starts
/// write an enabled entry again, so its path follows a moved or reinstalled app; an entry that
/// is off (or unreadable) stays as it is. An unreadable flag does nothing.
pub fn initialize(db: &Db, l: &dyn Launcher) {
    let Ok(done) = db.read(settings::get_autostart_initialized) else {
        return;
    };
    if !first_start_enables(done) {
        if l.is_enabled() == Ok(true) {
            if let Err(e) = l.enable() {
                eprintln!("Mailbrain: could not refresh the start at login: {e}");
            }
        }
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
    initialize(db, &*app.state::<LoginStart>());
}

#[tauri::command]
pub async fn get_autostart(app: AppHandle) -> Result<AutostartStatus, UiMessage> {
    blocking_msg(move || Ok(status(&*app.state::<LoginStart>(), AVAILABLE))).await
}

#[tauri::command]
pub async fn set_autostart(on: bool, app: AppHandle) -> Result<AutostartStatus, UiMessage> {
    blocking_msg(move || set(&*app.state::<LoginStart>(), AVAILABLE, on)).await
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

    /// Records the calls; `fail` makes enable and disable fail, `unreadable` the state.
    #[derive(Default)]
    struct Fake {
        on: RefCell<bool>,
        fail: bool,
        unreadable: bool,
        calls: RefCell<Vec<&'static str>>,
    }

    impl Launcher for Fake {
        fn is_enabled(&self) -> Result<bool, String> {
            if self.unreadable {
                return Err("no access".into());
            }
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
    fn a_later_start_refreshes_an_enabled_login_start_and_leaves_an_off_one_off() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| settings::set_autostart_initialized(tx, true))
            .unwrap();
        // On: registered again, so the entry follows a moved or reinstalled app.
        let on = Fake {
            on: RefCell::new(true),
            ..Fake::default()
        };
        initialize(&db, &on);
        assert_eq!(*on.calls.borrow(), vec!["enable"]);
        // Off (also: disabled in the Task Manager): stays off.
        let off = Fake::default();
        initialize(&db, &off);
        assert!(off.calls.borrow().is_empty());
        // Unreadable: nothing is switched.
        let unreadable = Fake {
            unreadable: true,
            ..Fake::default()
        };
        initialize(&db, &unreadable);
        assert!(unreadable.calls.borrow().is_empty());
    }

    #[test]
    fn the_login_command_quotes_the_app_on_windows_and_linux() {
        let exe = Path::new("C:/Users/u/AppData/Local/OSULZER Mailbrain/mailbrain.exe");
        let appimage = Some(OsStr::new("/home/u/Apps/OSULZER Mailbrain.AppImage"));
        if cfg!(windows) {
            assert_eq!(
                login_command_path(exe, appimage),
                "\"C:/Users/u/AppData/Local/OSULZER Mailbrain/mailbrain.exe\""
            );
        } else if cfg!(target_os = "linux") {
            assert_eq!(
                login_command_path(exe, appimage),
                "\"/home/u/Apps/OSULZER Mailbrain.AppImage\""
            );
            assert_eq!(
                login_command_path(Path::new("/opt/mailbrain"), None),
                "\"/opt/mailbrain\""
            );
        } else {
            // macOS writes a plist array: the path stays as it is.
            assert_eq!(login_command_path(exe, appimage), exe.to_str().unwrap());
        }
    }

    #[test]
    fn a_desktop_exec_argument_escapes_quotes_backslashes_dollars_and_percent() {
        assert_eq!(desktop_exec_quoted("/opt/a b/app"), "\"/opt/a b/app\"");
        // Exec quoting escapes `"` `` ` `` `$` `\` with a backslash; the desktop-entry string
        // rule then doubles every backslash. `%` is a field code unless doubled.
        assert_eq!(
            desktop_exec_quoted(r#"/x/"q"`b`$v\w%u"#),
            r#""/x/\\"q\\"\\`b\\`\\$v\\\\w%%u""#
        );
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
