//! What kind of build runs: a debug build must not share the release app's identity (its
//! data folder, keyring entries and MCP port), or a dev run would work on the real mailboxes.

use mailbrain_core::secrets::RELEASE_SERVICE;
use serde::Serialize;
use tauri::AppHandle;

/// MCP port for this build: debug builds get their own, so they can run next to the release.
pub const fn mcp_port() -> u16 {
    if cfg!(debug_assertions) {
        mailbrain_mcp::DEV_PORT
    } else {
        mailbrain_mcp::DEFAULT_PORT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// A debug build.
    pub dev: bool,
    /// The app identifier is the release one.
    pub release_identity: bool,
}

pub fn build_info(dev: bool, identifier: &str) -> BuildInfo {
    BuildInfo {
        dev,
        release_identity: identifier == RELEASE_SERVICE,
    }
}

impl BuildInfo {
    /// A dev build running as the release app.
    pub fn is_misconfigured(&self) -> bool {
        self.dev && self.release_identity
    }
}

#[tauri::command]
pub fn get_build_info(app: AppHandle) -> BuildInfo {
    build_info(cfg!(debug_assertions), &app.config().identifier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_dev_build_with_the_release_identifier_is_misconfigured() {
        assert!(build_info(true, "at.osulzer.mailbrain").is_misconfigured());
        assert!(!build_info(true, "at.osulzer.mailbrain.dev").is_misconfigured());
        assert!(!build_info(false, "at.osulzer.mailbrain").is_misconfigured());
    }

    #[test]
    fn release_identity_follows_the_identifier() {
        assert!(build_info(false, "at.osulzer.mailbrain").release_identity);
        assert!(!build_info(true, "at.osulzer.mailbrain.dev").release_identity);
    }
}
