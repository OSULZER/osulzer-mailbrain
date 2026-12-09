//! The action service: the single entry point for every change to a mailbox (drafts,
//! sending, moves, flags, undo). Each call reads the account from the database, checks the caller's level for it (the
//! agent's grants; the app is unrestricted), holds the account's lock for its whole read-check-act sequence, opens one
//! IMAP connection (logged out on every path), and changes the local database only after the
//! server confirmed the change.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::compose::{Composed, FileAttachment};
use super::imap_actions::{connect_actions, ActionError, ImapActions};
use super::lookup::{self, Denied, Location};
use super::prepare::{prepare_new, prepare_reply, ReplyOptions};
use super::refusal::core_refusal;
use super::results::AgentKeyword;
use super::smtp::SmtpSender;
use crate::access::Grants;
use crate::db::accounts::{self, Account};
use crate::db::drafts::{self, NewDraft};
use crate::db::folders::{Folder, FolderRole};
use crate::db::{activity, messages};
use crate::i18n::message::{Code, UiMessage};
use crate::i18n::Lang;
use crate::secrets::SecretStore;
use crate::sync::imap_source::ImapConfig;
use crate::util::unix_now;
use crate::{Db, Error};

pub use super::refusal::ActionRefusal;
pub use processed_impl::PROCESSED_KEYWORD;

#[path = "service_forward.rs"]
mod forward;
#[path = "service_processed.rs"]
mod processed_impl;
#[path = "service_send.rs"]
mod send;
#[path = "service_style.rs"]
mod style_impl;
#[path = "service_undo.rs"]
mod undo;

/// Opens an IMAP connection for write actions.
#[async_trait::async_trait]
pub trait ImapConnector: Send + Sync {
    async fn connect(
        &self,
        account: &Account,
        password: &str,
    ) -> Result<Box<dyn ImapActions>, ActionError>;
}

/// The real connector (`connect_actions`).
pub struct ImapActionConnector;

#[async_trait::async_trait]
impl ImapConnector for ImapActionConnector {
    async fn connect(
        &self,
        account: &Account,
        password: &str,
    ) -> Result<Box<dyn ImapActions>, ActionError> {
        let client = connect_actions(&ImapConfig {
            host: account.imap_host.clone(),
            port: account.imap_port,
            security: account.imap_security,
            username: account.username.clone(),
            password: password.to_string(),
        })
        .await?;
        Ok(Box::new(client))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureChoice {
    /// The account's default signature, if it has one.
    Default,
    None,
    /// A signature of this account; another account's id is refused.
    Id(i64),
}

/// A new mail as an agent supplies it: recipients, subject, text and the signature choice.
#[derive(Debug, Clone)]
pub struct NewMail {
    pub account_id: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub signature: SignatureChoice,
}

/// A forward as an agent supplies it (level 3). The subject comes from the original.
#[derive(Debug, Clone)]
pub struct ForwardRequest {
    pub message_id: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    /// The accompanying text; may be empty.
    pub text: String,
    pub signature: SignatureChoice,
    /// Send the original's (non-inline) attachments along.
    pub include_attachments: bool,
    /// The language of the forward header; `None`: the account's mail language.
    pub language: Option<Lang>,
}

/// Largest total of decoded attachment bytes a forward carries: about 24 MB after base64,
/// so the mail fits the common 25 MB SMTP limits.
pub const FORWARD_MAX_BYTES: u64 = 18_000_000;

/// Where a forward gets the original's attachments from (the attachment service: cache
/// first, else the server).
#[async_trait::async_trait]
pub trait AttachmentSource: Send + Sync {
    /// The message's non-inline attachments, full decoded bytes, in part order, fetched only
    /// from locations of `account_id` (the forwarding account). Any attachment that cannot be
    /// fetched refuses the whole call.
    async fn forward_files(
        &self,
        account_id: i64,
        message_id: i64,
        lang: Lang,
    ) -> Result<Vec<FileAttachment>, ActionRefusal>;
}

#[derive(Debug, Clone)]
pub enum SendRequest {
    DraftId(i64),
    New(NewMail),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionOutcome<R = Value> {
    /// Short result for the activity log, a message the window renders in its language:
    /// codes, numbers and folder names, and for a flag change that reached only some
    /// folders the message of the refusal. It carries no server text and no mail addresses;
    /// folder names are rendered as text only, never as markup.
    pub summary: UiMessage,
    /// For the tool answer: own ids only, English keys (a typed result serializes to them).
    pub result: R,
    pub undo: Option<Value>,
    pub account_id: i64,
    pub message_id: Option<i64>,
}

impl<R> ActionOutcome<R> {
    /// The same outcome with its result converted.
    pub fn map<S>(self, f: impl FnOnce(R) -> S) -> ActionOutcome<S> {
        ActionOutcome {
            summary: self.summary,
            result: f(self.result),
            undo: self.undo,
            account_id: self.account_id,
            message_id: self.message_id,
        }
    }
}

/// Undo data stored with move/archive/trash and flag changes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum UndoData {
    Move {
        account_id: i64,
        message_id: i64,
        from_folder_id: i64,
        to_folder_id: i64,
        /// UID in the target folder, when the server reported it for its stored UIDVALIDITY.
        uid_after: Option<u32>,
        uidvalidity_after: Option<u32>,
        message_id_header: Option<String>,
    },
    Flags {
        account_id: i64,
        message_id: i64,
        /// The flags the action set or cleared.
        changed: Vec<String>,
        /// Per changed location.
        before: Vec<FlagsBefore>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct FlagsBefore {
    folder_id: i64,
    uid: u32,
    uidvalidity: u32,
    flags: Vec<String>,
}

const SEEN: &str = "\\Seen";
const FLAGGED: &str = "\\Flagged";

#[derive(Clone, Copy)]
enum Target {
    Folder(i64),
    Archive,
    Trash,
    Junk,
}

/// Summary when the server change succeeded but the local database write failed
/// (`Code::LocalPending`); the English sentence goes to the agent.
const LOCAL_PENDING_EN: &str =
    "Done on the server; the local state will update with the next sync.";

/// Summary and result of a saved draft; `None` = on the server, but not recorded locally.
/// `keyword` is what became of the mailbox's agent keyword (`None`: the mailbox has none).
fn draft_outcome(
    summary: Code,
    draft_id: Option<i64>,
    keyword: Option<AgentKeyword>,
) -> (UiMessage, Value) {
    let (mut summary, mut result) = match draft_id {
        Some(id) => (UiMessage::new(summary), json!({ "draft_id": id })),
        None => (
            UiMessage::new(Code::LocalPending),
            json!({
                "draft_id": null,
                "note": format!(
                    "{LOCAL_PENDING_EN} The draft is in the drafts folder, but no local draft id \
                     is available."
                ),
            }),
        ),
    };
    if let Some(k) = keyword {
        result["agent_keyword"] = json!(k);
        if k == AgentKeyword::Failed {
            summary = with_note(summary, Code::AgentKeywordFailed);
        }
    }
    (summary, result)
}

/// Appends with the mailbox's agent keyword behind `flags`. When the server refuses
/// (`ActionError::Rejected`) it appends once more without the keyword. Any other error is
/// returned as it is (no second attempt: the first may have reached the server).
/// `None`: no keyword configured, or nothing was stored.
pub(super) async fn append_agent_mail(
    conn: &mut dyn ImapActions,
    account: &Account,
    folder: &str,
    flags: &[&str],
    bytes: &[u8],
) -> (
    Result<Option<(u32, u32)>, ActionError>,
    Option<AgentKeyword>,
) {
    let Some(keyword) = account.agent_keyword.as_deref() else {
        return (conn.append(folder, flags, bytes).await, None);
    };
    let marked: Vec<&str> = flags.iter().copied().chain([keyword]).collect();
    match conn.append(folder, &marked, bytes).await {
        Ok(appended) => (Ok(appended), Some(AgentKeyword::Set)),
        Err(ActionError::Rejected(_)) => match conn.append(folder, flags, bytes).await {
            Ok(appended) => (Ok(appended), Some(AgentKeyword::Failed)),
            Err(e) => (Err(e), None),
        },
        Err(e) => (Err(e), None),
    }
}

/// The summary, or the local-pending text (and a note in `result`) when the local database
/// write after a confirmed server change failed.
fn local_state(summary: UiMessage, result: &mut Value, local_ok: bool) -> UiMessage {
    if local_ok {
        return summary;
    }
    result["local_update"] = json!("pending");
    result["note"] = json!(LOCAL_PENDING_EN);
    UiMessage::new(Code::LocalPending)
}

/// `summary – note` (one more remark behind a result).
pub(super) fn with_note(summary: UiMessage, note: Code) -> UiMessage {
    UiMessage::new(Code::WithNote)
        .with_message("base", summary)
        .with_message("note", UiMessage::new(note))
}

/// `summary mit k Anhängen` (the attachments that went along).
pub(super) fn with_attachments(summary: UiMessage, k: usize) -> UiMessage {
    UiMessage::new(Code::WithAttachments)
        .with_message("base", summary)
        .with("k", k)
}

/// "Not sent: recipient not allowed – <what happened to the draft>".
pub(super) fn blocked_summary(detail: Code) -> UiMessage {
    UiMessage::new(Code::NotSentBlocked).with_message("detail", UiMessage::new(detail))
}

fn flag_summary(seen: Option<bool>, flagged: Option<bool>) -> UiMessage {
    let seen = seen.map(|on| UiMessage::new(if on { Code::FlagSeen } else { Code::FlagUnseen }));
    let flagged = flagged.map(|on| {
        UiMessage::new(if on {
            Code::FlagMarked
        } else {
            Code::FlagUnmarked
        })
    });
    match (seen, flagged) {
        (Some(first), Some(second)) => UiMessage::new(Code::FlagsBoth)
            .with_message("first", first)
            .with_message("second", second),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => UiMessage::new(Code::Internal),
    }
}

/// The refusal for a `Denied`: an account the caller does not see is `NotFound`.
fn refusal_of(d: Denied, needed: u8) -> ActionRefusal {
    match d {
        Denied::Missing => ActionRefusal::NotFound,
        Denied::Level { have } => ActionRefusal::Permission { needed, have },
    }
}

pub struct ActionService {
    db: Db,
    secrets: Arc<dyn SecretStore>,
    imap: Arc<dyn ImapConnector>,
    smtp: Arc<dyn SmtpSender>,
    on_change: Arc<dyn Fn(i64) + Send + Sync>,
    /// One lock per account: calls for the same account never interleave.
    locks: StdMutex<HashMap<i64, Arc<AsyncMutex<()>>>>,
    /// Set once after construction (the attachment service holds this service, so a strong
    /// reference here would be a cycle).
    attachments: OnceLock<Weak<dyn AttachmentSource>>,
    /// Set once after construction; see `set_style_hook`.
    style_hook: OnceLock<Arc<dyn Fn(i64) + Send + Sync>>,
}

impl ActionService {
    /// `on_change(account_id)` is called after every server change (and when a folder needs
    /// to be re-read); the app wires it to an immediate sync and its status events.
    pub fn new(
        db: Db,
        secrets: Arc<dyn SecretStore>,
        imap: Arc<dyn ImapConnector>,
        smtp: Arc<dyn SmtpSender>,
        on_change: Arc<dyn Fn(i64) + Send + Sync>,
    ) -> ActionService {
        ActionService {
            db,
            secrets,
            imap,
            smtp,
            on_change,
            locks: StdMutex::new(HashMap::new()),
            attachments: OnceLock::new(),
            style_hook: OnceLock::new(),
        }
    }

    /// Where forwards get the original's attachments from; only the first call counts.
    pub fn set_attachment_source(&self, src: Weak<dyn AttachmentSource>) {
        let _ = self.attachments.set(src);
    }

    /// Called with the account id after a style guide was saved through this service (the agent's
    /// `save_style_guide`); the app wires it to `style-changed`. Only the first call counts.
    pub fn set_style_hook(&self, hook: Arc<dyn Fn(i64) + Send + Sync>) {
        let _ = self.style_hook.set(hook);
    }

    // ------------------------------------------------------------ plumbing

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> crate::Result<T> + Send + 'static,
    ) -> Result<T, ActionRefusal> {
        self.db
            .off_thread(f)
            .await
            .map_err(|_| ActionRefusal::Internal)?
            .map_err(core_refusal)
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> crate::Result<T> + Send + 'static,
    ) -> Result<T, ActionRefusal> {
        self.blocking(move |db| db.read(f)).await
    }

    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> crate::Result<T> + Send + 'static,
    ) -> Result<T, ActionRefusal> {
        self.blocking(move |db| db.write(|tx| f(tx))).await
    }

    async fn lock(&self, account_id: i64) -> OwnedMutexGuard<()> {
        let m = {
            let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(account_id).or_default().clone()
        };
        m.lock_owned().await
    }

    /// The account as stored now, refused below `needed` for these grants. An account the
    /// caller has no grant for is `NotFound`, like one that does not exist.
    async fn account(
        &self,
        id: i64,
        needed: u8,
        grants: &Grants,
    ) -> Result<Account, ActionRefusal> {
        lookup::require(grants, id, needed).map_err(|d| refusal_of(d, needed))?;
        self.read(move |c| accounts::get(c, id)).await
    }

    async fn password(&self, account_id: i64) -> Result<String, ActionRefusal> {
        let secrets = self.secrets.clone();
        tokio::task::spawn_blocking(move || secrets.get_password(account_id))
            .await
            .map_err(|_| ActionRefusal::Internal)?
            .map_err(|_| ActionRefusal::Keyring)?
            .ok_or(ActionRefusal::Auth)
    }

    async fn connect(
        &self,
        account: &Account,
        password: &str,
    ) -> Result<Box<dyn ImapActions>, ActionRefusal> {
        self.imap
            .connect(account, password)
            .await
            .map_err(|e| self.refuse(account.id, e))
    }

    /// A logged-in connection for another service (attachments): the account as stored now,
    /// refused below `needed` for `grants`. No account lock is taken (read-only use); the caller logs out.
    pub(crate) async fn open_for(
        &self,
        account_id: i64,
        needed: u8,
        grants: &Grants,
    ) -> Result<(Account, Box<dyn ImapActions>), ActionRefusal> {
        let account = self.account(account_id, needed, grants).await?;
        let password = self.password(account_id).await?;
        let conn = self.connect(&account, &password).await?;
        Ok((account, conn))
    }

    fn changed(&self, account_id: i64) {
        (self.on_change)(account_id);
    }

    /// Maps a server error; a changed UIDVALIDITY or a half-done move asks for a re-read.
    fn refuse(&self, account_id: i64, e: ActionError) -> ActionRefusal {
        match e {
            ActionError::Auth => ActionRefusal::Auth,
            ActionError::Connection(_) => ActionRefusal::Connection,
            ActionError::NotSupported(what) => ActionRefusal::NotSupported(what),
            ActionError::Gone => ActionRefusal::Gone,
            ActionError::Rejected(t) => ActionRefusal::Rejected(t),
            ActionError::TooLarge(_) => ActionRefusal::MessageTooLarge,
            ActionError::UidValidityChanged => {
                self.changed(account_id);
                ActionRefusal::FolderChanged
            }
            ActionError::Partial(_) => {
                self.changed(account_id);
                ActionRefusal::PartialMove
            }
            ActionError::Core(e) => core_refusal(e),
        }
    }

    /// The account of the location an action on `message_id` would use: the first (see
    /// `lookup::pick`) in an account where `grants` give at least `needed`. If there is none,
    /// the highest visible level is refused as `Permission`; no visible account is `NotFound`.
    async fn account_of(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        account: Option<i64>,
        needed: u8,
        grants: &Grants,
    ) -> Result<i64, ActionRefusal> {
        let grants = grants.clone();
        self.read(move |c| {
            let locs = lookup::locations(c, message_id)?;
            Ok(
                lookup::pick_granted(locs, folder_id, account, needed, &grants)
                    .map(|l| l.account_id),
            )
        })
        .await?
        .map_err(|d| refusal_of(d, needed))
    }

    /// Appends the composed mail to the Drafts folder and records the draft.
    async fn save_draft(
        &self,
        account: &Account,
        composed: &Composed,
        mut draft: NewDraft,
    ) -> Result<(Option<i64>, Option<AgentKeyword>), ActionRefusal> {
        let account_id = account.id;
        let folder = self
            .read(move |c| lookup::role_folder(c, account_id, FolderRole::Drafts))
            .await?
            .ok_or(ActionRefusal::NoFolder("drafts"))?;
        let password = self.password(account_id).await?;
        let mut conn = self.connect(account, &password).await?;
        let (r, keyword) = append_agent_mail(
            &mut *conn,
            account,
            &folder.path,
            &["\\Draft"],
            &composed.bytes,
        )
        .await;
        conn.logout().await;
        let appended = r.map_err(|e| self.refuse(account_id, e))?;
        draft.folder_id = Some(folder.id);
        draft.uid = appended
            .filter(|(v, _)| Some(*v) == folder.uidvalidity)
            .map(|(_, uid)| uid);
        let now = unix_now();
        let id = self.write(move |c| drafts::insert(c, &draft, now)).await;
        self.changed(account_id);
        // The draft is on the server either way; without the local row there is no id.
        Ok((id.ok(), keyword))
    }

    // ------------------------------------------------------------ drafts

    /// Level 2.
    pub async fn create_draft(
        &self,
        mail: NewMail,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        let account_id = mail.account_id;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 2, grants).await?;
        let acc = account.clone();
        let now = unix_now();
        let (composed, draft) = self.read(move |c| prepare_new(c, &acc, &mail, now)).await?;
        let (draft_id, keyword) = self.save_draft(&account, &composed, draft).await?;
        let (summary, result) = draft_outcome(Code::DraftCreated, draft_id, keyword);
        Ok(ActionOutcome {
            summary,
            result,
            undo: None,
            account_id,
            message_id: None,
        })
    }

    /// Level 2. Replies to the sender (and with `reply_all` the other recipients in Cc).
    pub async fn reply_draft(
        &self,
        message_id: i64,
        text: &str,
        reply_all: bool,
        signature: SignatureChoice,
        language: Option<Lang>,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        let account_id = self.account_of(message_id, None, None, 2, grants).await?;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 2, grants).await?;
        let acc = account.clone();
        let text = text.to_string();
        let now = unix_now();
        let opts = ReplyOptions {
            reply_all,
            signature,
            language,
        };
        let (composed, draft) = self
            .read(move |c| prepare_reply(c, &acc, message_id, &text, opts, now))
            .await?;
        let (draft_id, keyword) = self.save_draft(&account, &composed, draft).await?;
        let (summary, mut result) = draft_outcome(Code::ReplyDraftCreated, draft_id, keyword);
        result["in_reply_to"] = json!(message_id);
        Ok(ActionOutcome {
            summary,
            result,
            undo: None,
            account_id,
            message_id: Some(message_id),
        })
    }

    // ------------------------------------------------------------ moves

    /// Level 3. Moves one location (see `lookup::pick`) to the target folder of the account.
    pub async fn move_to(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        target_folder_id: i64,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        self.move_mail(
            message_id,
            folder_id,
            Target::Folder(target_folder_id),
            grants,
        )
        .await
    }

    /// Level 3. Move to the `archive`-role folder.
    pub async fn archive(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        self.move_mail(message_id, folder_id, Target::Archive, grants)
            .await
    }

    /// Level 3. Move to the `trash`-role folder.
    pub async fn trash(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        self.move_mail(message_id, folder_id, Target::Trash, grants)
            .await
    }

    /// Level 3. Move to the `junk`-role folder (the spam filter calls it as the app).
    pub async fn move_to_junk(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        self.move_mail(message_id, folder_id, Target::Junk, grants)
            .await
    }

    async fn move_mail(
        &self,
        message_id: i64,
        folder_id: Option<i64>,
        target: Target,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        let target_account = match target {
            Target::Folder(id) => Some(
                self.read(move |c| crate::db::folders::get(c, id))
                    .await?
                    .ok_or(ActionRefusal::NotFound)?
                    .account_id,
            ),
            _ => None,
        };
        let account_id = self
            .account_of(message_id, folder_id, target_account, 3, grants)
            .await?;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 3, grants).await?;
        let (loc, from, to, header) = self
            .read(move |c| {
                let loc = lookup::pick(
                    lookup::locations(c, message_id)?,
                    folder_id,
                    Some(account_id),
                )
                .ok_or(Error::NotFound)?;
                let from =
                    lookup::own_folder(c, account_id, loc.folder_id)?.ok_or(Error::NotFound)?;
                let to = match target {
                    Target::Folder(id) => lookup::own_folder(c, account_id, id)?,
                    Target::Archive => lookup::role_folder(c, account_id, FolderRole::Archive)?,
                    Target::Trash => lookup::role_folder(c, account_id, FolderRole::Trash)?,
                    Target::Junk => lookup::role_folder(c, account_id, FolderRole::Junk)?,
                };
                Ok((loc, from, to, lookup::message_id_header(c, message_id)?))
            })
            .await?;
        let to = to.ok_or(match target {
            Target::Folder(_) => ActionRefusal::NotFound,
            Target::Archive => ActionRefusal::NoFolder("archive"),
            Target::Trash => ActionRefusal::NoFolder("trash"),
            Target::Junk => ActionRefusal::NoFolder("junk"),
        })?;
        if to.skip_sync {
            return Err(ActionRefusal::ViewFolder);
        }
        if to.id == loc.folder_id {
            return Err(ActionRefusal::AlreadyInFolder);
        }
        let Some(uv) = loc.uidvalidity else {
            self.changed(account_id);
            return Err(ActionRefusal::FolderChanged);
        };

        let password = self.password(account_id).await?;
        let mut conn = self.connect(&account, &password).await?;
        let caps = conn.capabilities().await.unwrap_or_default();
        let stays =
            lookup::source_stays(lookup::is_gmail(caps.gmail, &account.imap_host), &from, &to);
        let r = conn.move_uid(&loc.path, uv, loc.uid, &to.path).await;
        conn.logout().await;
        let new = r.map_err(|e| self.refuse(account_id, e))?;

        // A new UID only counts for the UIDVALIDITY we know; else the next sync adds it.
        let uid_after = new
            .filter(|(v, _)| Some(*v) == to.uidvalidity)
            .map(|(_, uid)| uid);
        let (from_id, to_id) = (loc.folder_id, to.id);
        let written = self
            .write(move |c| {
                if !stays {
                    lookup::delete_location(c, loc.folder_id, loc.uid)?;
                }
                if let Some(uid) = uid_after {
                    messages::upsert_location(
                        c,
                        message_id,
                        to_id,
                        uid,
                        &loc.flags,
                        &loc.text_parts,
                    )?;
                }
                Ok(())
            })
            .await;
        self.changed(account_id);

        let summary = match target {
            Target::Folder(_) => UiMessage::new(Code::Moved).with("folder", to.path.clone()),
            Target::Archive => UiMessage::new(Code::Archived),
            Target::Trash => UiMessage::new(Code::Trashed),
            Target::Junk => UiMessage::new(Code::MovedToSpam),
        };
        let undo = UndoData::Move {
            account_id,
            message_id,
            from_folder_id: from_id,
            to_folder_id: to_id,
            uid_after,
            uidvalidity_after: uid_after.and(to.uidvalidity),
            message_id_header: header,
        };
        let mut result = json!({
            "message_id": message_id,
            "from_folder_id": from_id,
            "folder_id": to_id,
        });
        Ok(ActionOutcome {
            summary: local_state(summary, &mut result, written.is_ok()),
            result,
            undo: Some(serde_json::to_value(&undo).map_err(|_| ActionRefusal::Internal)?),
            account_id,
            message_id: Some(message_id),
        })
    }

    // ------------------------------------------------------------ flags

    /// Level 3. Sets or clears `\Seen` / `\Flagged` on every location of the mail in its
    /// account. Locations that vanished on the server are skipped.
    pub async fn set_flags(
        &self,
        message_id: i64,
        seen: Option<bool>,
        flagged: Option<bool>,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        let changes: Vec<(&'static str, bool)> = [(SEEN, seen), (FLAGGED, flagged)]
            .into_iter()
            .filter_map(|(f, v)| v.map(|v| (f, v)))
            .collect();
        if changes.is_empty() {
            return Err(ActionRefusal::NoFlagChange);
        }
        let add: Vec<&str> = changes.iter().filter(|c| c.1).map(|c| c.0).collect();
        let remove: Vec<&str> = changes.iter().filter(|c| !c.1).map(|c| c.0).collect();

        let account_id = self.account_of(message_id, None, None, 3, grants).await?;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 3, grants).await?;
        let locs: Vec<Location> = self
            .read(move |c| {
                Ok(lookup::locations(c, message_id)?
                    .into_iter()
                    .filter(|l| l.account_id == account_id)
                    .collect())
            })
            .await?;
        if locs.is_empty() {
            return Err(ActionRefusal::NotFound);
        }

        let password = self.password(account_id).await?;
        let mut conn = self.connect(&account, &password).await?;
        let mut applied: Vec<FlagsBefore> = Vec::new();
        let mut folder_changed = false;
        let mut failure = None;
        let mut not_reached = 0;
        for (i, loc) in locs.iter().enumerate() {
            let Some(uv) = loc.uidvalidity else {
                folder_changed = true;
                continue;
            };
            match conn.set_flags(&loc.path, uv, loc.uid, &add, &remove).await {
                Ok(()) => applied.push(FlagsBefore {
                    folder_id: loc.folder_id,
                    uid: loc.uid,
                    uidvalidity: uv,
                    flags: loc.flags.clone(),
                }),
                Err(ActionError::Gone) => {}
                Err(ActionError::UidValidityChanged) => folder_changed = true,
                Err(e) => {
                    failure = Some(e);
                    not_reached = locs.len() - i;
                    break;
                }
            }
        }
        conn.logout().await;

        let mut local_ok = true;
        if !applied.is_empty() {
            let rows: Vec<(i64, u32, Vec<String>)> = applied
                .iter()
                .map(|b| {
                    (
                        b.folder_id,
                        b.uid,
                        lookup::apply_flags(&b.flags, &add, &remove),
                    )
                })
                .collect();
            let written = self
                .write(move |c| {
                    for (folder, uid, flags) in &rows {
                        messages::set_flags(c, *folder, *uid, flags)?;
                    }
                    Ok(())
                })
                .await;
            self.changed(account_id);
            local_ok = written.is_ok();
        } else if folder_changed {
            self.changed(account_id);
        }
        // A failure after some locations were changed is a partial result that keeps its undo.
        let partial = match failure {
            Some(e) if applied.is_empty() => return Err(self.refuse(account_id, e)),
            Some(e) => Some(self.refuse(account_id, e).message()),
            None => None,
        };
        if applied.is_empty() {
            return Err(if folder_changed {
                ActionRefusal::FolderChanged
            } else {
                ActionRefusal::Gone
            });
        }

        let n = applied.len();
        let undo = UndoData::Flags {
            account_id,
            message_id,
            changed: changes.iter().map(|c| c.0.to_string()).collect(),
            before: applied,
        };
        let mut result = json!({ "message_id": message_id, "locations": n });
        let mut summary = flag_summary(seen, flagged);
        if let Some(reason) = partial {
            result["partial"] = json!(true);
            result["failed_locations"] = json!(not_reached);
            summary = UiMessage::new(Code::FlagsPartial)
                .with_message("summary", summary)
                .with("n", n)
                .with("total", locs.len())
                .with_message("reason", reason);
        }
        Ok(ActionOutcome {
            summary: local_state(summary, &mut result, local_ok),
            result,
            undo: Some(serde_json::to_value(&undo).map_err(|_| ActionRefusal::Internal)?),
            account_id,
            message_id: Some(message_id),
        })
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
