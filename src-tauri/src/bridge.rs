//! Where the stdio bridge (`mailbrain-mcp-stdio`) lives after installation.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const FILE: &str = if cfg!(windows) {
    "mailbrain-mcp-stdio.exe"
} else {
    "mailbrain-mcp-stdio"
};

/// The installed bridge: the file next to the running executable. Under an AppImage that
/// directory is a read-only mount that vanishes with the process, so the file is copied to
/// `<data_dir>/bin/` (when missing or of another size) and that path is returned. `None` when
/// there is no bridge (dev build) or the copy failed; neither stops the app.
pub fn bridge_path(exe_dir: &Path, data_dir: &Path, appimage: Option<&OsStr>) -> Option<PathBuf> {
    let source = exe_dir.join(FILE);
    let source_len = std::fs::metadata(&source)
        .ok()
        .filter(|m| m.is_file())?
        .len();
    if appimage.is_none() {
        return Some(source);
    }
    let target_dir = data_dir.join("bin");
    let target = target_dir.join(FILE);
    let current = std::fs::metadata(&target).map(|m| m.len()).ok();
    if current != Some(source_len) {
        if let Err(e) = copy_executable(&source, &target_dir, &target) {
            eprintln!("could not copy the stdio bridge out of the AppImage: {e}");
            return None;
        }
    }
    Some(target)
}

fn copy_executable(source: &Path, dir: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Copy next to the target and rename over it: a running bridge (ETXTBSY) is replaced, not written.
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::copy(source, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, target)
}

/// Computed once at start for the overview.
pub fn installed_bridge(data_dir: &Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let appimage = std::env::var_os("APPIMAGE");
    bridge_path(exe.parent()?, data_dir, appimage.as_deref())
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_next_to_exe_is_found() {
        let exe = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(exe.path().join(FILE), b"bridge").unwrap();
        assert_eq!(
            bridge_path(exe.path(), data.path(), None),
            Some(exe.path().join(FILE))
        );
    }

    #[test]
    fn missing_bridge_is_none() {
        let exe = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        assert_eq!(bridge_path(exe.path(), data.path(), None), None);
        let image = OsStr::new("/x.AppImage");
        assert_eq!(bridge_path(exe.path(), data.path(), Some(image)), None);
    }

    #[test]
    fn appimage_bridge_is_copied_to_data_dir() {
        let exe = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(exe.path().join(FILE), b"bridge").unwrap();
        let image = OsStr::new("/x.AppImage");
        let want = data.path().join("bin").join(FILE);
        assert_eq!(
            bridge_path(exe.path(), data.path(), Some(image)),
            Some(want.clone())
        );
        assert_eq!(std::fs::read(&want).unwrap(), b"bridge");
        // A newer bridge of another size replaces the copy.
        std::fs::write(exe.path().join(FILE), b"bridge v2").unwrap();
        bridge_path(exe.path(), data.path(), Some(image)).unwrap();
        assert_eq!(std::fs::read(&want).unwrap(), b"bridge v2");
    }
}
