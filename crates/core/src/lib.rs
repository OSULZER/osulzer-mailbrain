//! Mailbrain core: SQLite storage, sync and indexing building blocks.

pub mod access;
pub mod actions;
pub mod attachments;
pub mod db;
pub mod i18n;
pub mod index;
pub mod llm;
pub mod mail;
pub mod query;
pub mod secrets;
pub mod signature_file;
pub mod signature_import;
pub mod spam;
pub mod status;
pub mod style;
pub mod sync;
pub mod tls;
pub mod util;

pub use db::Db;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    #[error("secret store error: {0}")]
    Secret(String),
    #[error("not found")]
    NotFound,
    #[error("invalid input: {0}")]
    Invalid(String),
    /// A blocking task ended abnormally (panic); never carries mail content.
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;
