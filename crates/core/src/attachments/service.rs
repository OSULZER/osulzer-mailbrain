//! On-demand access to attachments for the MCP tools: read an attachment's text (extracting
//! it right away when the background stage has not) and save the original file into the
//! user's target folder.
//!
//! Server access goes through the action service's connection (one per call, EXAMINE,
//! `BODY.PEEK`). Location order: every local location of the mail in its account (lowest
//! location id first), then a Message-ID search in each synced folder of the account. The
//! caller's grants (level per mailbox) are checked on every call. Activity rows are written by
//! the caller (MCP layer).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::cache::AttachmentCache;
use super::run::{self, db_task, store_text, Extractor, Read, DEFAULT_MAX_HUNG, EXTRACT_TIMEOUT};
use crate::access::Grants;
use crate::actions::compose::{attachment_file_name, FileAttachment};
use crate::actions::imap_actions::{ActionError, ImapActions, PART_MISSING, TOO_LARGE};
use crate::actions::lookup::{self, Denied, Location};
use crate::actions::refusal::ActionRefusal;
use crate::actions::service::{ActionService, AttachmentSource};
use crate::attachments::extract::{extract_text, kind_of};
pub use crate::db::attachments::AttachmentInfo;
use crate::db::attachments::{self, estimated_size, Attachment, AttachmentStatus};
use crate::db::folders::{self, Folder};
use crate::db::queue::{self, STAGE_EXTRACT};
use crate::i18n::message::{Code, UiMessage};
use crate::i18n::Lang;
use crate::query::read::{slice_chars, MAX_CHARS_CAP};
use crate::util::unix_now;
use crate::Db;

/// Largest attachment `save` (and on-demand extraction) downloads, decoded.
pub const SAVE_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// `note` for an attachment whose type has no text extraction.
pub const NOTE_UNSUPPORTED: &str = "Text extraction is not supported for this file type.";
/// `note` for an attachment whose extraction failed.
pub const NOTE_FAILED: &str = "Text extraction failed for this file.";
/// `note` for an unextracted attachment while extraction is paused (`MAX_HUNG_THREADS`).
pub const NOTE_PAUSED: &str = "Text extraction is paused because earlier files could not be \
                               processed; restart the Mailbrain app.";

/// Longest sanitized file name (chars), extension included.
const MAX_NAME_CHARS: usize = 150;
/// Longest extension kept when a name is shortened.
const MAX_EXT_CHARS: usize = 20;
/// ` (2)` … ` (n)`: candidates tried before giving up.
const MAX_COPIES: u32 = 10_000;

/// Extensions (lowercase, without the dot) saved under their own name. Every other
/// extension, or none, gets `.txt` appended. Not on it on purpose: macro formats, `svg`,
/// `html`, shortcuts, scripts, executables, disk images.
pub const SAFE_EXTENSIONS: &[&str] = &[
    "pdf", "txt", "md", "csv", "tsv", "rtf", "doc", "docx", "odt", "xls", "xlsx", "ods", "ppt",
    "pptx", "odp", "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "heic", "zip", "eml",
    "ics", "vcf", "json", "log", "mp3", "wav", "m4a", "mp4", "mov",
];
/// Allowlisted types whose protection depends on the Mark of the Web (Office blocks macros,
/// Explorer marks the contents of a zip only when the file carries the mark). Without a
/// mark they are saved with `.txt` appended; builds without Mark of the Web always do.
pub const MOTW_REQUIRED_EXTENSIONS: &[&str] = &["doc", "xls", "ppt", "rtf", "zip"];
/// Appended to a saved name whose extension is not on `SAFE_EXTENSIONS`.
const TEXT_SUFFIX: &str = ".txt";

/// Whether, and why, a saved file got `.txt` appended to its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renamed {
    /// Saved under its own (sanitized) name.
    No,
    /// The file type is not on the allowlist.
    UnsafeType,
    /// The type needs the Mark of the Web, and the mark could not be written.
    Unmarked,
}

/// The result of `AttachmentService::save`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub path: PathBuf,
    pub renamed: Renamed,
}

/// An attachment's text, paged by chars; without text `note` explains why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentText {
    pub attachment: AttachmentInfo,
    pub text: Option<String>,
    pub offset: usize,
    pub truncated: bool,
    pub total_chars: usize,
    pub note: Option<&'static str>,
}

/// Why an attachment request was not carried out. `Display` is the English text for agents.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttachmentRefusal {
    #[error("attachment not found")]
    NotFound,
    #[error("the agent's level for this mailbox is {have}; this action needs level {needed}")]
    Permission { needed: u8, have: u8 },
    #[error(
        "the email is no longer on the mail server (moved or deleted); stored text is still \
         available with get_attachment"
    )]
    Gone,
    #[error("the attachment is larger than 100 MB")]
    TooLarge,
    #[error("the mail server rejected the login, or no password is stored")]
    Auth,
    #[error("the mail server could not be reached")]
    Connection,
    #[error("the attachment could not be read")]
    Failed,
    #[error("the file could not be written to the save folder")]
    SaveFailed,
}

impl AttachmentRefusal {
    /// What the app shows, in the language of the window.
    pub fn message(&self) -> UiMessage {
        let m = UiMessage::new;
        match self {
            AttachmentRefusal::NotFound => m(Code::AttachmentNotFound),
            AttachmentRefusal::Permission { needed, have } => m(Code::RefusalPermission)
                .with("needed", *needed)
                .with("have", *have),
            AttachmentRefusal::Gone => m(Code::AttachmentGone),
            AttachmentRefusal::TooLarge => m(Code::AttachmentTooLarge).with("mb", 100),
            AttachmentRefusal::Auth => m(Code::RefusalAuth),
            AttachmentRefusal::Connection => m(Code::RefusalConnection),
            AttachmentRefusal::Failed => m(Code::AttachmentFailed),
            AttachmentRefusal::SaveFailed => m(Code::AttachmentSaveFailed),
        }
    }
}

fn from_action(e: ActionRefusal) -> AttachmentRefusal {
    match e {
        ActionRefusal::Permission { needed, have } => {
            AttachmentRefusal::Permission { needed, have }
        }
        ActionRefusal::NotFound => AttachmentRefusal::NotFound,
        ActionRefusal::Gone => AttachmentRefusal::Gone,
        ActionRefusal::Auth => AttachmentRefusal::Auth,
        ActionRefusal::Connection => AttachmentRefusal::Connection,
        _ => AttachmentRefusal::Failed,
    }
}

fn from_server(e: ActionError) -> AttachmentRefusal {
    match e {
        ActionError::Auth => AttachmentRefusal::Auth,
        ActionError::Connection(_) => AttachmentRefusal::Connection,
        ActionError::Gone => AttachmentRefusal::Gone,
        ActionError::Rejected(t) if t == TOO_LARGE => AttachmentRefusal::TooLarge,
        _ => AttachmentRefusal::Failed,
    }
}

/// A forward's view of a failed attachment fetch: the forward is refused as a whole.
fn forward_refusal(e: AttachmentRefusal) -> ActionRefusal {
    match e {
        AttachmentRefusal::Permission { needed, have } => {
            ActionRefusal::Permission { needed, have }
        }
        AttachmentRefusal::NotFound | AttachmentRefusal::Gone => ActionRefusal::Gone,
        AttachmentRefusal::TooLarge => ActionRefusal::TooLarge { draft: false },
        AttachmentRefusal::Auth => ActionRefusal::Auth,
        AttachmentRefusal::Connection => ActionRefusal::Connection,
        AttachmentRefusal::Failed | AttachmentRefusal::SaveFailed => {
            ActionRefusal::AttachmentNotFetched
        }
    }
}

fn internal(_: crate::Error) -> AttachmentRefusal {
    AttachmentRefusal::Failed
}

/// Largest transfer-encoded part downloaded for `SAVE_MAX_BYTES` decoded (base64 and
/// quoted-printable grow the data; the decoded size is checked again).
fn wire_limit(encoding: Option<&str>) -> u64 {
    match encoding.map(str::to_ascii_lowercase).as_deref() {
        None | Some("7bit" | "8bit" | "binary") => SAVE_MAX_BYTES,
        Some(_) => SAVE_MAX_BYTES * 3 / 2,
    }
}

/// Where the mail can be looked for on the server.
struct Search {
    /// Locations in the account, lowest location id first.
    locations: Vec<Location>,
    message_id_header: Option<String>,
    /// Synced folders of the account (with UIDVALIDITY) for the Message-ID fallback.
    folders: Vec<Folder>,
}

pub struct AttachmentService {
    db: Db,
    actions: Arc<ActionService>,
    cache: AttachmentCache,
    save_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    pub(super) extractor: Extractor,
    pub(super) extract_timeout: Duration,
    /// Hung extraction threads at which extraction pauses (`MAX_HUNG_THREADS`; a test hook).
    pub(super) max_hung: usize,
    /// Writes the Mark of the Web; whether it worked (a test hook).
    pub(super) marker: fn(&Path) -> bool,
}

impl AttachmentService {
    /// `save_dir()` gives the target folder of `save` (read on every call; created if
    /// missing).
    pub fn new(
        db: Db,
        actions: Arc<ActionService>,
        cache: AttachmentCache,
        save_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    ) -> AttachmentService {
        AttachmentService {
            db,
            actions,
            cache,
            save_dir,
            extractor: extract_text,
            extract_timeout: EXTRACT_TIMEOUT,
            max_hung: DEFAULT_MAX_HUNG,
            marker: mark_from_internet,
        }
    }

    pub fn cache(&self) -> &AttachmentCache {
        &self.cache
    }

    /// Level 1. The stored text, paged by chars (`max_chars` capped at `MAX_CHARS_CAP`).
    /// `pending` and `skipped_size` attachments are fetched, extracted and stored first.
    pub async fn get_text(
        &self,
        id: i64,
        offset: usize,
        max_chars: usize,
        grants: &Grants,
    ) -> Result<AttachmentText, AttachmentRefusal> {
        let (mut att, account) = self.load(id, 1, grants).await?;
        let note = |att: &Attachment, note| AttachmentText {
            attachment: AttachmentInfo::of(att),
            text: None,
            offset,
            truncated: false,
            total_chars: 0,
            note: Some(note),
        };
        match att.status {
            AttachmentStatus::Done => {
                let text = att.text.clone().unwrap_or_default();
                return Ok(paged(&att, &text, offset, max_chars));
            }
            AttachmentStatus::SkippedType => return Ok(note(&att, NOTE_UNSUPPORTED)),
            AttachmentStatus::Failed => return Ok(note(&att, NOTE_FAILED)),
            AttachmentStatus::Pending | AttachmentStatus::SkippedSize => {}
        }
        let Some(kind) = kind_of(&att.mime_type, att.filename.as_deref()) else {
            return Ok(note(&att, NOTE_UNSUPPORTED));
        };
        if estimated_size(att.size, att.encoding.as_deref()) > SAVE_MAX_BYTES {
            return Err(AttachmentRefusal::TooLarge);
        }
        if run::extraction_paused(self.max_hung) {
            return Ok(note(&att, NOTE_PAUSED));
        }
        let account = account.ok_or(AttachmentRefusal::Gone)?;
        let bytes = self.original(&att, account, 1, grants).await?;
        let read = run::read_text(
            &self.db,
            self.extractor,
            self.extract_timeout,
            &att,
            kind,
            bytes,
        )
        .await
        .map_err(internal)?;
        match read {
            Read::Text(text, hash) => {
                let (a, t) = (att.clone(), text.clone());
                db_task(&self.db, move |db| {
                    db.write(|tx| store_text(tx, &a, &t, &hash, unix_now()))
                })
                .await
                .map_err(internal)?;
                att.status = AttachmentStatus::Done;
                Ok(paged(&att, &text, offset, max_chars))
            }
            // `pending`: charged like the background stage does (the last attempt fails it).
            // `skipped_size` has no queue entry and would be re-parsed on every call: final.
            // `Charged` was charged (or failed) before the extractor started.
            Read::Unreadable | Read::Charged => {
                let (was, charged) = (att.status, matches!(read, Read::Charged));
                let now = unix_now();
                let status = db_task(&self.db, move |db| {
                    db.write(|tx| {
                        if !charged {
                            run::precharge(tx, id, was, now)?;
                        }
                        Ok(attachments::get(tx, id)?.map(|a| a.status))
                    })
                })
                .await
                .map_err(internal)?;
                att.status = status.unwrap_or(att.status);
                Ok(note(&att, NOTE_FAILED))
            }
            // Final, as in the background stage: the same bytes would hang again.
            Read::Hung => {
                db_task(&self.db, move |db| {
                    db.write(|tx| {
                        attachments::set_status(tx, id, AttachmentStatus::Failed)?;
                        queue::complete(tx, "attachment", id, STAGE_EXTRACT)
                    })
                })
                .await
                .map_err(internal)?;
                att.status = AttachmentStatus::Failed;
                Ok(note(&att, NOTE_FAILED))
            }
        }
    }

    /// Level 2, no undo. Copies the original (from the cache, else from the server, then
    /// cached) into the target folder under a sanitized, unused name and returns the
    /// absolute path. Never overwrites a file.
    pub async fn save(&self, id: i64, grants: &Grants) -> Result<Saved, AttachmentRefusal> {
        let (att, account) = self.load(id, 2, grants).await?;
        // Without a location there is no account to fetch from.
        let account = account.ok_or(AttachmentRefusal::Gone)?;
        if estimated_size(att.size, att.encoding.as_deref()) > SAVE_MAX_BYTES {
            return Err(AttachmentRefusal::TooLarge);
        }
        let bytes = self.original(&att, account, 2, grants).await?;
        let dir = (self.save_dir)();
        let (name, renamed_as_text) = safe_save_name(att.filename.as_deref(), id);
        let needs_mark = !renamed_as_text && needs_mark_of_the_web(&name);
        let marker = self.marker;
        let (path, unmarked) =
            tokio::task::spawn_blocking(move || write_new(&dir, &name, &bytes, marker, needs_mark))
                .await
                .map_err(|_| AttachmentRefusal::SaveFailed)?
                .map_err(|_| AttachmentRefusal::SaveFailed)?;
        Ok(Saved {
            path: std::path::absolute(&path).unwrap_or(path),
            renamed: if renamed_as_text {
                Renamed::UnsafeType
            } else if unmarked {
                Renamed::Unmarked
            } else {
                Renamed::No
            },
        })
    }

    /// The attachment and the account of the location an action would use (inbox first, else
    /// the lowest location id) among the accounts where `grants` give at least `needed`.
    /// `None` when the mail has no location left, which only the app (unrestricted) may see;
    /// for an agent it is `NotFound`. An attachment of a mailbox the agent has no grant for is
    /// `NotFound`, like an unknown id.
    async fn load(
        &self,
        id: i64,
        needed: u8,
        grants: &Grants,
    ) -> Result<(Attachment, Option<i64>), AttachmentRefusal> {
        let grants = grants.clone();
        let found = db_task(&self.db, move |db| {
            db.read(|c| {
                let Some(att) = attachments::get(c, id)? else {
                    return Ok(None);
                };
                let locs = lookup::locations(c, att.message_id)?;
                let account = if locs.is_empty() && grants == Grants::Unrestricted {
                    Ok(None)
                } else {
                    lookup::pick_granted(locs, None, None, needed, &grants)
                        .map(|l| Some(l.account_id))
                };
                Ok(Some((att, account)))
            })
        })
        .await
        .map_err(internal)?;
        let (att, account) = found.ok_or(AttachmentRefusal::NotFound)?;
        match account {
            Ok(account) => Ok((att, account)),
            Err(Denied::Missing) => Err(AttachmentRefusal::NotFound),
            Err(Denied::Level { have }) => Err(AttachmentRefusal::Permission { needed, have }),
        }
    }

    /// The decoded original: from the cache, else fetched from the server and cached.
    async fn original(
        &self,
        att: &Attachment,
        account: i64,
        needed: u8,
        grants: &Grants,
    ) -> Result<Vec<u8>, AttachmentRefusal> {
        if let Some(path) = self.cache.get(att.id) {
            if let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || fs::read(path)).await {
                return Ok(bytes);
            }
        }
        let raw = self.fetch(att, account, needed, grants).await?;
        let bytes = run::decode(att.encoding.clone(), raw)
            .await
            .ok_or(AttachmentRefusal::Failed)?;
        if bytes.len() as u64 > SAVE_MAX_BYTES {
            return Err(AttachmentRefusal::TooLarge);
        }
        // The cache is best effort: a failed write only costs a later download.
        let (cache, id) = (self.cache.clone(), att.id);
        tokio::task::spawn_blocking(move || {
            let _ = cache.put(id, &bytes);
            bytes
        })
        .await
        .map_err(|_| AttachmentRefusal::Failed)
    }

    /// The raw part from the server, over one connection that is always logged out.
    async fn fetch(
        &self,
        att: &Attachment,
        account: i64,
        needed: u8,
        grants: &Grants,
    ) -> Result<Vec<u8>, AttachmentRefusal> {
        let message_id = att.message_id;
        let search = db_task(&self.db, move |db| {
            db.read(|c| {
                let locations = lookup::locations(c, message_id)?
                    .into_iter()
                    .filter(|l| l.account_id == account)
                    .collect();
                let folders = folders::list(c, account)?
                    .into_iter()
                    .filter(|f| folders::folder_syncs_mails(f) && f.uidvalidity.is_some())
                    .collect();
                Ok(Search {
                    locations,
                    message_id_header: lookup::message_id_header(c, message_id)?,
                    folders,
                })
            })
        })
        .await
        .map_err(internal)?;
        let (_, mut conn) = self
            .actions
            .open_for(account, needed, grants)
            .await
            .map_err(from_action)?;
        let r = locate(
            conn.as_mut(),
            &search,
            &att.part,
            att.size,
            wire_limit(att.encoding.as_deref()),
        )
        .await;
        conn.logout().await;
        r.map_err(from_server)
    }
}

#[async_trait::async_trait]
impl AttachmentSource for AttachmentService {
    /// The non-inline attachments in part order, each from the cache, else from the server
    /// (then cached) through `account`'s connection and locations only, at level 1: the
    /// forward already checked its own level. File names are made header-safe with the
    /// attachment id. One failure refuses all; a mail without a location in the account is
    /// `Gone`.
    async fn forward_files(
        &self,
        account: i64,
        message_id: i64,
        lang: Lang,
    ) -> Result<Vec<FileAttachment>, ActionRefusal> {
        let (rows, located) = db_task(&self.db, move |db| {
            db.read(|c| {
                let located = lookup::locations(c, message_id)?
                    .iter()
                    .any(|l| l.account_id == account);
                Ok((attachments::forwardable(c, message_id)?, located))
            })
        })
        .await
        .map_err(|_| ActionRefusal::Internal)?;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        if !located {
            return Err(ActionRefusal::Gone);
        }
        let mut files = Vec::with_capacity(rows.len());
        for att in &rows {
            // The forward checked the caller's level for `account` (3) before asking.
            let data = self
                .original(att, account, 1, &Grants::Unrestricted)
                .await
                .map_err(forward_refusal)?;
            files.push(FileAttachment {
                filename: attachment_file_name(att.filename.as_deref().unwrap_or(""), att.id, lang),
                content_type: att.mime_type.clone(),
                data,
            });
        }
        Ok(files)
    }
}

/// The mail of the attachment and the account an action needing `needed` would use for the
/// caller: among the accounts where `grants` give at least `needed`, inbox first, else the
/// lowest location id (`None` when there is no such location). `None` for an unknown id or an
/// attachment the caller does not see.
pub fn attachment_owner(
    c: &rusqlite::Connection,
    id: i64,
    needed: u8,
    grants: &Grants,
) -> crate::Result<Option<(i64, Option<i64>)>> {
    let Some(att) = attachments::get(c, id)? else {
        return Ok(None);
    };
    let locs = lookup::locations(c, att.message_id)?;
    if grants.account_ids().is_some() && !locs.iter().any(|l| grants.sees(l.account_id)) {
        return Ok(None);
    }
    let account = lookup::pick_granted(locs, None, None, needed, grants)
        .ok()
        .map(|l| l.account_id);
    Ok(Some((att.message_id, account)))
}

/// Whether to try the next location or hit: the mail is not there (any more), its folder
/// was rebuilt, or the mail found there has no such part (a different mail that matched).
fn try_next(r: &Result<Vec<u8>, ActionError>) -> bool {
    match r {
        Err(ActionError::Gone | ActionError::UidValidityChanged) => true,
        Err(ActionError::Rejected(t)) => t == PART_MISSING,
        _ => false,
    }
}

/// Tries every stored location, then the Message-ID search; `Gone` if the part is nowhere.
async fn locate(
    conn: &mut dyn ImapActions,
    search: &Search,
    part: &str,
    size: u32,
    limit: u64,
) -> Result<Vec<u8>, ActionError> {
    for loc in &search.locations {
        let Some(uv) = loc.uidvalidity else { continue };
        let r = conn
            .fetch_part(&loc.path, uv, loc.uid, part, size, limit)
            .await;
        if !try_next(&r) {
            return r;
        }
    }
    let Some(header) = search.message_id_header.as_deref() else {
        return Err(ActionError::Gone);
    };
    for folder in &search.folders {
        let Some(uv) = folder.uidvalidity else {
            continue;
        };
        let hits = match conn.search_message_id(&folder.path, uv, header).await {
            Ok(hits) => hits,
            Err(ActionError::UidValidityChanged) => continue,
            // A header that cannot be searched for (non-ASCII): no fallback.
            Err(ActionError::Core(crate::Error::Invalid(_))) => break,
            Err(e) => return Err(e),
        };
        for uid in hits {
            let r = conn
                .fetch_part(&folder.path, uv, uid, part, size, limit)
                .await;
            if !try_next(&r) {
                return r;
            }
        }
    }
    Err(ActionError::Gone)
}

fn paged(att: &Attachment, text: &str, offset: usize, max_chars: usize) -> AttachmentText {
    let (slice, truncated, total_chars) =
        slice_chars(text, offset, max_chars.clamp(1, MAX_CHARS_CAP));
    AttachmentText {
        attachment: AttachmentInfo::of(att),
        text: Some(slice),
        offset,
        truncated,
        total_chars,
        note: None,
    }
}

/// `(stem, extension with its dot)`; a leading dot is part of the stem.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        // superscript digits are device names too
        "COM\u{b9}" | "COM\u{b2}" | "COM\u{b3}" | "LPT\u{b9}" | "LPT\u{b2}" | "LPT\u{b3}" => true,
        _ => {
            let b = upper.as_bytes();
            b.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && b[3].is_ascii_digit()
        }
    }
}

fn trim_name(s: &str) -> &str {
    s.trim_start().trim_end_matches(['.', ' '])
}

/// A file name that is safe inside the target folder: path separators, `..`, control and
/// Unicode format chars and `<>:"|?*` become `_`, trailing dots and spaces go, Windows device names get a `_`
/// prefix, at most 150 chars keeping the extension; empty → `anhang-{id}`.
pub fn safe_file_name(name: Option<&str>, id: i64) -> String {
    let mapped: String = name
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_control()
                || is_format_char(c)
                || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut s = trim_name(&mapped).to_string();
    while s.contains("..") {
        s = s.replace("..", "_");
    }
    let mut s = trim_name(&s).to_string();
    if s.is_empty() {
        return format!("anhang-{id}");
    }
    if is_reserved(&s) {
        s.insert(0, '_');
    }
    if s.chars().count() > MAX_NAME_CHARS {
        let (stem, ext) = split_ext(&s);
        let ext_len = ext.chars().count();
        s = if ext_len > 1 && ext_len <= MAX_EXT_CHARS {
            let stem: String = stem.chars().take(MAX_NAME_CHARS - ext_len).collect();
            format!("{}{ext}", stem.trim_end_matches(['.', ' ']))
        } else {
            let all: String = s.chars().take(MAX_NAME_CHARS).collect();
            all.trim_end_matches(['.', ' ']).to_string()
        };
        if s.is_empty() {
            return format!("anhang-{id}");
        }
    }
    s
}

/// `safe_file_name`, then `.txt` appended unless the last extension is on `SAFE_EXTENSIONS`
/// (case-insensitive; a name without a real `.` has none). The sanitizing runs first, so
/// trailing dots and spaces, format chars and the length cut cannot change the decision;
/// the whole name stays within `MAX_NAME_CHARS`. The flag tells whether `.txt` was added.
pub fn safe_save_name(name: Option<&str>, id: i64) -> (String, bool) {
    let mut s = safe_file_name(name, id);
    let ext = split_ext(&s).1.trim_start_matches('.').to_ascii_lowercase();
    let mark_ok = cfg!(windows) || !MOTW_REQUIRED_EXTENSIONS.contains(&ext.as_str());
    if mark_ok && SAFE_EXTENSIONS.contains(&ext.as_str()) {
        return (s, false);
    }
    let limit = MAX_NAME_CHARS - TEXT_SUFFIX.len();
    if s.chars().count() > limit {
        // shorten the stem; the extension chain stays visible
        let (stem, ext) = split_ext(&s);
        let keep = limit.saturating_sub(ext.chars().count());
        let stem: String = stem.chars().take(keep).collect();
        let stem = stem.trim_end_matches(['.', ' ']);
        s = if stem.is_empty() {
            let all: String = s.chars().take(limit).collect();
            all.trim_end_matches(['.', ' ']).to_string()
        } else {
            format!("{stem}{ext}")
        };
        if s.is_empty() {
            s = format!("anhang-{id}");
        }
    }
    (format!("{s}{TEXT_SUFFIX}"), true)
}

/// Whether the saved name's type needs the Mark of the Web to be safe.
fn needs_mark_of_the_web(name: &str) -> bool {
    let ext = split_ext(name)
        .1
        .trim_start_matches('.')
        .to_ascii_lowercase();
    MOTW_REQUIRED_EXTENSIONS.contains(&ext.as_str())
}

/// Unicode format characters (category Cf): invisible, and some (bidi overrides) reorder
/// how a name is shown (`rechnung` + U+202E + `fdp.exe` displays as `rechnungexe.pdf`).
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// `name`, then `stem (2).ext`, `stem (3).ext`, …
fn candidate(name: &str, n: u32) -> String {
    if n <= 1 {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    format!("{stem} ({n}){ext}")
}

/// The first of `name`, `stem (2).ext`, … that does not exist in `dir` (the naming that
/// `write_new` follows; checked by the tests).
#[cfg(test)]
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    (1..=MAX_COPIES)
        .map(|n| dir.join(candidate(name, n)))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap_or_else(|| dir.join(candidate(name, MAX_COPIES)))
}

/// Marks a saved file as downloaded from the internet (Mark of the Web, zone 3), so Windows
/// and Office treat it like any other download (Protected View, SmartScreen). Returns
/// whether the mark was written: a file system without alternate data streams keeps the
/// file unmarked.
#[cfg(windows)]
fn mark_from_internet(path: &Path) -> bool {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    fs::write(PathBuf::from(stream), b"[ZoneTransfer]\r\nZoneId=3\r\n").is_ok()
}

#[cfg(not(windows))]
fn mark_from_internet(_path: &Path) -> bool {
    false
}

/// Creates `dir` and writes the bytes under the first unused candidate name. `create_new`
/// makes the check and the creation one step, so an existing file is never overwritten,
/// even when another writer races us. With `needs_mark`, a file whose mark could not be
/// written is renamed to `name` + `.txt` (the same candidate rule, never overwriting); the
/// flag says so.
fn write_new(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    marker: fn(&Path) -> bool,
    needs_mark: bool,
) -> io::Result<(PathBuf, bool)> {
    fs::create_dir_all(dir)?;
    for n in 1..=MAX_COPIES {
        let path = dir.join(candidate(name, n));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        drop(file);
        if marker(&path) || !needs_mark {
            return Ok((path, false));
        }
        return rename_to_text(dir, name, &path, |a, b| fs::hard_link(a, b)).map(|p| (p, true));
    }
    Err(io::Error::other("no free file name"))
}

/// Moves the unmarked `path` to the first unused candidate of `name` + `.txt`, never replacing
/// an existing file (`fs::rename` would on Windows). `link` is `fs::hard_link` outside tests.
fn rename_to_text(
    dir: &Path,
    name: &str,
    path: &Path,
    link: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let text_name = format!("{name}{TEXT_SUFFIX}");
    for n in 1..=MAX_COPIES {
        let target = dir.join(candidate(&text_name, n));
        match move_no_clobber(path, &target, link) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                // never leave the unmarked file under its dangerous-to-open name
                let _ = fs::remove_file(path);
                return Err(e);
            }
        }
    }
    let _ = fs::remove_file(path);
    Err(io::Error::other("no free file name"))
}

/// Moves `src` to `dst`, failing with `AlreadyExists` when `dst` exists. A hard link fails on
/// an existing target in the same step; where the volume has no hard links, `create_new` plus
/// a copy does the same.
fn move_no_clobber(
    src: &Path,
    dst: &Path,
    link: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match link(src, dst) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {
            let mut out = OpenOptions::new().write(true).create_new(true).open(dst)?;
            let copied = fs::File::open(src)
                .and_then(|mut input| io::copy(&mut input, &mut out))
                .and_then(|_| out.sync_all());
            if let Err(e) = copied {
                drop(out);
                let _ = fs::remove_file(dst);
                return Err(e);
            }
        }
    }
    if let Err(e) = fs::remove_file(src) {
        // Not moved after all: drop the copy, the caller removes the original.
        let _ = fs::remove_file(dst);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
