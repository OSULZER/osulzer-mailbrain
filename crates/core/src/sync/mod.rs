//! IMAP synchronisation: the source abstraction and the per-account sync cycle.

pub mod attachments;
pub mod engine;
pub mod imap_map;
pub mod imap_source;
pub mod source;
mod structure;
pub mod supervisor;
#[cfg(test)]
pub(crate) mod testing;

pub use engine::{CycleReport, SyncEngine, HEADER_BATCH, TEXT_BATCH};
pub use source::{MailSource, SyncError};
