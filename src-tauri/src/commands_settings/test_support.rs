//! Fixtures shared by the tests of the settings commands.

use std::sync::Arc;

use mailbrain_core::db::accounts::{self, ImapSecurity, NewAccount};
use mailbrain_core::secrets::{MemoryStore, SecretStore};
use mailbrain_core::Db;

pub(super) const NOW: i64 = 2_000_000_000;

pub(super) fn account(db: &Db, address: &str) -> i64 {
    let new = NewAccount {
        address: address.into(),
        imap_host: "imap.firma.at".into(),
        imap_port: 993,
        imap_security: ImapSecurity::Tls,
        username: "user".into(),
        smtp: None,
    };
    db.write(|tx| accounts::insert(tx, &new, 1)).unwrap()
}

pub(super) fn setup() -> (Db, i64) {
    let db = Db::open_in_memory().unwrap();
    let id = account(&db, "a@firma.at");
    (db, id)
}

pub(super) fn store_with_password(id: i64) -> Arc<dyn SecretStore> {
    let s = MemoryStore::default();
    s.set_password(id, "geheim").unwrap();
    Arc::new(s)
}
