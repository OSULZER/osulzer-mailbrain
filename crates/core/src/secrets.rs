//! Password storage for mail accounts, backed by the OS keyring.

use crate::{Error, Result};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Storage for account passwords. Passwords must never be logged or put into errors.
pub trait SecretStore: Send + Sync {
    fn set_password(&self, account_id: i64, password: &str) -> Result<()>;
    fn get_password(&self, account_id: i64) -> Result<Option<String>>;
    /// Deleting a missing entry is not an error.
    fn delete_password(&self, account_id: i64) -> Result<()>;
    /// Named secrets (e.g. API keys) that do not belong to an account.
    fn set_secret(&self, name: &str, value: &str) -> Result<()>;
    fn get_secret(&self, name: &str) -> Result<Option<String>>;
    /// Deleting a missing entry is not an error.
    fn delete_secret(&self, name: &str) -> Result<()>;
}

/// Name of the API key of the LLM endpoint.
pub const LLM_API_KEY: &str = "llm-endpoint";

/// Keyring service of the release build. Existing passwords and agent keys live under it, so it
/// never changes.
pub const RELEASE_SERVICE: &str = "at.osulzer.mailbrain";

static SERVICE: OnceLock<String> = OnceLock::new();

/// Sets the keyring service (the app identifier, so a dev build keeps its own entries). Call it
/// once at startup, before any secret access; later calls and calls after the first access are
/// ignored. Without it the release service is used.
pub fn set_service(name: &str) {
    let _ = SERVICE.set(name.to_string());
}

fn service() -> &'static str {
    SERVICE.get_or_init(|| RELEASE_SERVICE.to_string())
}

/// Store backed by the native OS credential store.
#[derive(Debug, Default)]
pub struct KeyringStore;

fn secret_err(e: keyring::Error) -> Error {
    Error::Secret(e.to_string())
}

/// Keyring entry of an account password. Existing passwords are stored under this name.
fn account_entry_name(account_id: i64) -> String {
    format!("account-{account_id}")
}

impl KeyringStore {
    fn named_entry(name: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(service(), name).map_err(secret_err)
    }
}

impl SecretStore for KeyringStore {
    fn set_password(&self, account_id: i64, password: &str) -> Result<()> {
        self.set_secret(&account_entry_name(account_id), password)
    }

    fn get_password(&self, account_id: i64) -> Result<Option<String>> {
        self.get_secret(&account_entry_name(account_id))
    }

    fn delete_password(&self, account_id: i64) -> Result<()> {
        self.delete_secret(&account_entry_name(account_id))
    }

    fn set_secret(&self, name: &str, value: &str) -> Result<()> {
        Self::named_entry(name)?
            .set_password(value)
            .map_err(secret_err)
    }

    fn get_secret(&self, name: &str) -> Result<Option<String>> {
        match Self::named_entry(name)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(secret_err(e)),
        }
    }

    fn delete_secret(&self, name: &str) -> Result<()> {
        match Self::named_entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(secret_err(e)),
        }
    }
}

/// In-memory store for tests. The `Debug` output hides the contents.
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<HashMap<i64, String>>,
    named: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryStore").finish_non_exhaustive()
    }
}

impl MemoryStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<i64, String>>> {
        self.map
            .lock()
            .map_err(|_| Error::Secret("memory store poisoned".into()))
    }

    fn lock_named(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, String>>> {
        self.named
            .lock()
            .map_err(|_| Error::Secret("memory store poisoned".into()))
    }
}

impl SecretStore for MemoryStore {
    fn set_password(&self, account_id: i64, password: &str) -> Result<()> {
        self.lock()?.insert(account_id, password.to_owned());
        Ok(())
    }

    fn get_password(&self, account_id: i64) -> Result<Option<String>> {
        Ok(self.lock()?.get(&account_id).cloned())
    }

    fn delete_password(&self, account_id: i64) -> Result<()> {
        self.lock()?.remove(&account_id);
        Ok(())
    }

    fn set_secret(&self, name: &str, value: &str) -> Result<()> {
        self.lock_named()?.insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    fn get_secret(&self, name: &str) -> Result<Option<String>> {
        Ok(self.lock_named()?.get(name).cloned())
    }

    fn delete_secret(&self, name: &str) -> Result<()> {
        self.lock_named()?.remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_service_is_unchanged() {
        assert_eq!(RELEASE_SERVICE, "at.osulzer.mailbrain");
    }

    #[test]
    fn account_entries_keep_their_keyring_name() {
        assert_eq!(account_entry_name(7), "account-7");
    }

    fn roundtrip(store: &dyn SecretStore, id: i64) {
        store.set_password(id, "geheim").unwrap();
        assert_eq!(store.get_password(id).unwrap(), Some("geheim".to_string()));
        store.delete_password(id).unwrap();
        assert_eq!(store.get_password(id).unwrap(), None);
        store.delete_password(id).unwrap();
    }

    #[test]
    fn memory_store_roundtrip() {
        roundtrip(&MemoryStore::default(), 1);
    }

    #[test]
    fn memory_store_named_secret_roundtrip() {
        let store = MemoryStore::default();
        assert_eq!(store.get_secret(LLM_API_KEY).unwrap(), None);
        store.set_secret(LLM_API_KEY, "sk-1").unwrap();
        store.set_password(1, "pw").unwrap();
        assert_eq!(
            store.get_secret(LLM_API_KEY).unwrap().as_deref(),
            Some("sk-1")
        );
        assert_eq!(store.get_password(1).unwrap().as_deref(), Some("pw"));
        store.delete_secret(LLM_API_KEY).unwrap();
        assert_eq!(store.get_secret(LLM_API_KEY).unwrap(), None);
        store.delete_secret(LLM_API_KEY).unwrap();
    }

    #[test]
    #[ignore = "touches the real OS keyring"]
    fn keyring_roundtrip() {
        let store = KeyringStore;
        let _ = store.delete_password(-1);
        roundtrip(&store, -1);
    }
}
