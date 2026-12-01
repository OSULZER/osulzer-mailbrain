//! Process-wide TLS setup.

use std::sync::Once;

/// Installs the `ring` crypto provider as the rustls process default (once).
///
/// reqwest is built with `rustls-no-provider` (no aws-lc), so every binary and test that
/// builds a reqwest client must call this first, or building the client panics.
pub fn install_ring_provider() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        // Err means another provider is already installed; that one is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
