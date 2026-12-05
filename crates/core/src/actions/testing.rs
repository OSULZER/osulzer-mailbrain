//! Scripted fakes of the IMAP connector, the SMTP sender and the attachment source, for the
//! action service tests here and in the crates on top (feature `testing`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use super::compose::{Composed, FileAttachment};
use super::imap_actions::{ActionError, Caps, ImapActions, PART_MISSING, TOO_LARGE};
use super::refusal::ActionRefusal;
use super::service::{AttachmentSource, ImapConnector};
use super::smtp::SmtpSender;
use crate::db::accounts::Account;
use crate::i18n::Lang;

pub type MoveResult = Result<Option<(u32, u32)>, ActionError>;

/// What the fake server answers (queues, popped per call; empty = success without new UID)
/// and what it saw.
#[derive(Default)]
pub struct FakeImapState {
    /// Every connect asserts this password when set.
    pub expected_password: Option<String>,
    pub caps: Caps,
    pub connect_error: Option<ActionError>,
    pub moves: VecDeque<MoveResult>,
    pub appends: VecDeque<MoveResult>,
    pub flags: VecDeque<Result<(), ActionError>>,
    /// A server without keyword support: flag changes with a keyword (no backslash) get NO.
    pub reject_keywords: bool,
    pub removes: VecDeque<Result<(), ActionError>>,
    pub searches: VecDeque<Result<Vec<u32>, ActionError>>,
    /// Message-ID search hits by folder, used when `searches` is empty.
    pub search_hits: HashMap<String, Vec<u32>>,
    /// Raw part bytes the server holds, by `(folder, uid, part)`; a missing entry is `Gone`.
    pub parts: HashMap<(String, u32, String), Vec<u8>>,
    /// Mails `(folder, uid)` the server holds without the asked part (`Rejected(PART_MISSING)`).
    pub uids: HashSet<(String, u32)>,
    pub calls: Vec<String>,
    pub appended: Vec<(String, Vec<String>, Vec<u8>)>,
    pub connects: usize,
    pub logouts: usize,
    pub active: usize,
    pub max_active: usize,
    pub delay: Option<Duration>,
}

pub type SharedFakeImap = Arc<StdMutex<FakeImapState>>;

pub struct FakeImapConnector(pub SharedFakeImap);

struct FakeConn(SharedFakeImap);

#[async_trait::async_trait]
impl ImapConnector for FakeImapConnector {
    async fn connect(
        &self,
        _account: &Account,
        password: &str,
    ) -> Result<Box<dyn ImapActions>, ActionError> {
        let mut s = self.0.lock().unwrap();
        if let Some(pw) = &s.expected_password {
            assert_eq!(password, pw);
        }
        s.connects += 1;
        if let Some(e) = s.connect_error.take() {
            return Err(e);
        }
        s.active += 1;
        s.max_active = s.max_active.max(s.active);
        Ok(Box::new(FakeConn(self.0.clone())))
    }
}

impl FakeConn {
    fn record(&self, call: String) -> Option<Duration> {
        let mut s = self.0.lock().unwrap();
        s.calls.push(call);
        s.delay
    }
}

#[async_trait::async_trait]
impl ImapActions for FakeConn {
    async fn capabilities(&mut self) -> Result<Caps, ActionError> {
        Ok(self.0.lock().unwrap().caps)
    }

    async fn append(
        &mut self,
        folder: &str,
        flags: &[&str],
        bytes: &[u8],
    ) -> Result<Option<(u32, u32)>, ActionError> {
        self.record(format!("append {folder}"));
        let mut s = self.0.lock().unwrap();
        if s.reject_keywords && flags.iter().any(|f| !f.starts_with('\\')) {
            return Err(ActionError::Rejected(
                "NO [CANNOT] keyword not permitted".into(),
            ));
        }
        s.appended.push((
            folder.to_string(),
            flags.iter().map(|f| f.to_string()).collect(),
            bytes.to_vec(),
        ));
        s.appends.pop_front().unwrap_or(Ok(None))
    }

    async fn move_uid(
        &mut self,
        from: &str,
        expected_uidvalidity: u32,
        uid: u32,
        to: &str,
    ) -> Result<Option<(u32, u32)>, ActionError> {
        if let Some(d) = self.record(format!("move {from} {expected_uidvalidity} {uid} -> {to}")) {
            tokio::time::sleep(d).await;
        }
        self.0.lock().unwrap().moves.pop_front().unwrap_or(Ok(None))
    }

    async fn set_flags(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        add: &[&str],
        remove: &[&str],
    ) -> Result<(), ActionError> {
        self.record(format!(
            "flags {folder} {expected_uidvalidity} {uid} +{} -{}",
            add.join(","),
            remove.join(",")
        ));
        let mut s = self.0.lock().unwrap();
        if s.reject_keywords && add.iter().chain(remove).any(|f| !f.starts_with('\\')) {
            return Err(ActionError::Rejected(
                "NO [CANNOT] keyword not permitted".into(),
            ));
        }
        s.flags.pop_front().unwrap_or(Ok(()))
    }

    async fn remove_uid(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<(), ActionError> {
        self.record(format!("remove {folder} {expected_uidvalidity} {uid}"));
        self.0.lock().unwrap().removes.pop_front().unwrap_or(Ok(()))
    }

    async fn exists(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<bool, ActionError> {
        self.record(format!("exists {folder} {expected_uidvalidity} {uid}"));
        Ok(true)
    }

    async fn search_message_id(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        message_id_header: &str,
    ) -> Result<Vec<u32>, ActionError> {
        self.record(format!(
            "search {folder} {expected_uidvalidity} {message_id_header}"
        ));
        let mut s = self.0.lock().unwrap();
        let hits = s.search_hits.get(folder).cloned().unwrap_or_default();
        s.searches.pop_front().unwrap_or(Ok(hits))
    }

    async fn fetch_part(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        part: &str,
        _size: u32,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ActionError> {
        self.record(format!(
            "fetch_part {folder} {expected_uidvalidity} {uid} {part}"
        ));
        let s = self.0.lock().unwrap();
        match s.parts.get(&(folder.to_string(), uid, part.to_string())) {
            None if s.uids.contains(&(folder.to_string(), uid)) => {
                Err(ActionError::Rejected(PART_MISSING.into()))
            }
            None => Err(ActionError::Gone),
            Some(b) if b.len() as u64 > max_bytes => Err(ActionError::Rejected(TOO_LARGE.into())),
            Some(b) => Ok(b.clone()),
        }
    }

    async fn logout(&mut self) {
        let mut s = self.0.lock().unwrap();
        s.logouts += 1;
        s.active -= 1;
    }
}

/// Records what it sent; `results` scripts failures (empty = success).
#[derive(Default)]
pub struct FakeSmtp {
    /// Every send asserts this password when set.
    pub expected_password: Option<String>,
    /// `(envelope recipients, message bytes)` of every successful send.
    pub sent: StdMutex<Vec<(Vec<String>, Vec<u8>)>>,
    pub results: StdMutex<VecDeque<Result<(), ActionError>>>,
}

#[async_trait::async_trait]
impl SmtpSender for FakeSmtp {
    async fn send(
        &self,
        _account: &Account,
        password: &str,
        composed: &Composed,
    ) -> Result<(), ActionError> {
        if let Some(pw) = &self.expected_password {
            assert_eq!(password, pw);
        }
        let r = self.results.lock().unwrap().pop_front().unwrap_or(Ok(()));
        if r.is_ok() {
            self.sent
                .lock()
                .unwrap()
                .push((composed.envelope_recipients.clone(), composed.bytes.clone()));
        }
        r
    }
}

/// Answers every `forward_files` with `result` and records the asked
/// `(account_id, message_id)` pairs.
pub struct FakeAttachmentSource {
    pub result: StdMutex<Result<Vec<FileAttachment>, ActionRefusal>>,
    pub calls: StdMutex<Vec<(i64, i64)>>,
}

impl FakeAttachmentSource {
    pub fn new(result: Result<Vec<FileAttachment>, ActionRefusal>) -> FakeAttachmentSource {
        FakeAttachmentSource {
            result: StdMutex::new(result),
            calls: StdMutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<(i64, i64)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl AttachmentSource for FakeAttachmentSource {
    async fn forward_files(
        &self,
        account_id: i64,
        message_id: i64,
        _lang: Lang,
    ) -> Result<Vec<FileAttachment>, ActionRefusal> {
        self.calls.lock().unwrap().push((account_id, message_id));
        self.result.lock().unwrap().clone()
    }
}

/// A typed action result as the JSON the tool answer carries, for assertions by key.
pub fn result_json<R: serde::Serialize>(r: &R) -> serde_json::Value {
    serde_json::to_value(r).unwrap()
}
