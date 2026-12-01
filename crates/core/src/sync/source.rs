//! Abstraction over the mail server so the engine can be tested with a fake.

use crate::mail::model::{FolderState, PartInfo, RemoteFolder, RemoteHeader};

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("sign-in failed")]
    Auth,
    #[error("connection failed: {0}")]
    Connection(String),
    #[error("server is throttling")]
    Throttled,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Core(#[from] crate::Error),
}

#[async_trait::async_trait]
pub trait MailSource: Send {
    async fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, SyncError>;
    async fn examine(&mut self, path: &str) -> Result<FolderState, SyncError>;
    /// Flags of all mails of the selected folder in the UID range lo..=hi.
    async fn fetch_flags(&mut self, lo: u32, hi: u32)
        -> Result<Vec<(u32, Vec<String>)>, SyncError>;
    /// UID, flags, INTERNALDATE, size, envelope, BODYSTRUCTURE and the In-Reply-To and
    /// References ids in the UID range lo..=hi. References is `None` where the server does not
    /// deliver it; it is never a reason to fail.
    async fn fetch_headers(&mut self, lo: u32, hi: u32) -> Result<Vec<RemoteHeader>, SyncError>;
    /// Raw bytes of the given parts via BODY.PEEK; parts above MAX_TEXT_BYTES only up to that limit.
    async fn fetch_parts(
        &mut self,
        uid: u32,
        parts: &[PartInfo],
    ) -> Result<Vec<(String, Vec<u8>)>, SyncError>;
    /// Full bytes of one part (BODY.PEEK[part], no partial fetch), still transfer-encoded.
    /// `size` is the encoded size from BODYSTRUCTURE (it scales the read timeout). None when
    /// the mail is gone; `Protocol` when the transfer timed out or the mail came without the
    /// part (the source stays usable either way).
    async fn fetch_part_full(
        &mut self,
        uid: u32,
        part: &str,
        size: u32,
    ) -> Result<Option<Vec<u8>>, SyncError>;
}
