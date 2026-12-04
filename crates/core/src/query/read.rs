//! Read queries for the tools: accounts, folders, mail lists, single mails, threads, index state.

use std::collections::BTreeSet;
use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::accounts::{self, SyncState};
use crate::db::attachments::{self, AttachmentCounts, AttachmentInfo};
use crate::db::folders::{self, syncs_mails, FolderRole, RoleSource, OVERRIDABLE_ROLES};
use crate::db::processed;
use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_EMBED, STAGE_INDEX, STAGE_TEXT};
use crate::mail::clean::{clean_text, is_forward_subject};
use crate::mail::model::Address;
use crate::{Error, Result};

pub const LIST_DEFAULT_LIMIT: u32 = 25;
pub const LIST_MAX_LIMIT: u32 = 100;
pub const DEFAULT_MAX_CHARS: usize = 20_000;
pub const MAX_CHARS_CAP: usize = 100_000;
pub const THREAD_MAX_MESSAGES: u32 = 50;
pub const THREAD_TEXT_CHARS: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountInfo {
    pub id: i64,
    pub address: String,
    pub permission_level: u8,
    pub sync_state: SyncState,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FolderInfo {
    pub id: i64,
    pub path: String,
    /// The role write actions use: the user's choice, else the detected role.
    pub role: Option<FolderRole>,
    pub total: u32,
    pub unread: u32,
    /// Whether the sync stores this folder's mails (by the detected role: not junk/trash).
    pub mails_synced: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListRequest {
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    pub since: Option<i64>,
    #[serde(default)]
    pub unread_only: bool,
    /// Only mails without a processed mark. Like every list it pages with a keyset cursor, so
    /// marking mails between two calls neither shifts nor skips the rest; unlike the plain
    /// list it refuses a decimal offset cursor.
    #[serde(default)]
    pub unprocessed_only: bool,
    /// Only mails whose sender name or address contains this text (ASCII case ignored).
    /// Without a folder it lists every synced folder instead of only the inbox folders.
    pub sender: Option<String>,
    /// Only mails dated at or after this unix time.
    pub date_from: Option<i64>,
    /// Only mails dated before this unix time.
    pub date_to: Option<i64>,
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page: a keyset `k:<date>:<id>`, or for the plain list
    /// also a decimal offset (the form earlier versions handed out).
    pub cursor: Option<String>,
    /// Only mails with a location in one of these accounts (`None`: all). Set by the caller
    /// from the agent's grants, never by the request itself. Locations of other accounts do
    /// not count for the unread state either.
    #[serde(skip)]
    pub visible_accounts: Option<Vec<i64>>,
}

/// `visible` as the JSON array the queries take via `json_each`; `None` stays SQL NULL (all).
pub(crate) fn visible_json(visible: Option<&[i64]>) -> Result<Option<String>> {
    visible
        .map(|v| serde_json::to_string(v).map_err(|e| Error::Internal(e.to_string())))
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmailSummary {
    pub message_id: i64,
    pub thread_id: Option<i64>,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_addr: Option<String>,
    pub date: Option<i64>,
    pub unread: bool,
    pub has_attachments: bool,
    pub processed: bool,
}

/// Who marked a mail as processed, when and with which note (agent text).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcessedInfo {
    pub note: Option<String>,
    pub client_name: String,
    pub processed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmailPage {
    pub items: Vec<EmailSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmailFolder {
    pub folder_id: i64,
    pub account_id: i64,
    pub path: String,
    pub role: Option<FolderRole>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextState {
    Ready,
    Pending,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmailDetail {
    pub message_id: i64,
    pub thread_id: Option<i64>,
    pub message_id_header: Option<String>,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_addr: Option<String>,
    pub date: Option<i64>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub folders: Vec<EmailFolder>,
    /// Union of the flags of all locations, sorted.
    pub flags: Vec<String>,
    pub text: String,
    /// Char offset of `text` within the whole text.
    pub offset: usize,
    pub truncated: bool,
    pub total_chars: usize,
    pub text_state: TextState,
    pub attachments: Vec<AttachmentInfo>,
    pub processed: Option<ProcessedInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadMessage {
    pub message_id: i64,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_addr: Option<String>,
    pub date: Option<i64>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadDetail {
    pub thread_id: i64,
    /// Messages in the thread; `messages` holds at most `THREAD_MAX_MESSAGES` of them.
    pub total_messages: u32,
    pub messages: Vec<ThreadMessage>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexStatus {
    pub messages: u32,
    pub indexed: u32,
    pub pending_index: u32,
    pub failed_index: u32,
    pub pending_embed: u32,
    pub failed_embed: u32,
    /// Over all mails; `skipped_type` ones are not counted.
    pub attachments: AttachmentCounts,
}

/// The account's folders by path with their unread count (`l.seen = 0`: the location lacks
/// the `\Seen` flag, by the generated column `seen`), which is a range search on
/// `message_locations_folder_seen`.
pub(crate) const FOLDERS_SQL: &str = "SELECT f.id, f.path, f.role, f.total, f.skip_sync,
        (SELECT COUNT(*) FROM message_locations l WHERE l.folder_id = f.id AND l.seen = 0)
 FROM folders f WHERE f.account_id = ?1 ORDER BY f.path";

/// Decimal offset cursor; `None` is the start. Bounded to `u32`, so `offset + limit`
/// never overflows.
pub(crate) fn parse_cursor(cursor: Option<&str>) -> Result<usize> {
    cursor.map_or(Ok(0), |s| {
        s.parse::<u32>()
            .map(|n| n as usize)
            .map_err(|_| Error::Invalid("cursor must be a decimal offset".into()))
    })
}

const KEYSET_PREFIX: &str = "k:";

/// Keyset cursor `k:<date>:<id>` (a missing date counts as `i64::MIN`): the position after
/// which the next page of `list_emails` continues.
fn parse_keyset(cursor: &str) -> Result<(i64, i64)> {
    let bad = || Error::Invalid("cursor is not valid for this list".into());
    let rest = cursor.strip_prefix(KEYSET_PREFIX).ok_or_else(bad)?;
    let (date, id) = rest.rsplit_once(':').ok_or_else(bad)?;
    Ok((
        date.parse().map_err(|_| bad())?,
        id.parse().map_err(|_| bad())?,
    ))
}

/// Up to `max` chars of `text` from char `offset`: `(slice, truncated, total_chars)`.
pub(crate) fn slice_chars(text: &str, offset: usize, max: usize) -> (String, bool, usize) {
    let total = text.chars().count();
    let slice = text.chars().skip(offset).take(max).collect();
    (slice, offset.saturating_add(max) < total, total)
}

fn role(r: Option<String>) -> Result<Option<FolderRole>> {
    r.as_deref().map(FolderRole::from_str).transpose()
}

fn addresses(json: &str) -> Result<Vec<Address>> {
    serde_json::from_str(json).map_err(|e| Error::Invalid(format!("address list: {e}")))
}

pub fn list_accounts(c: &Connection) -> Result<Vec<AccountInfo>> {
    Ok(accounts::list(c)?
        .into_iter()
        .map(|a| AccountInfo {
            id: a.id,
            address: a.address,
            permission_level: a.permission_level,
            sync_state: a.sync_state,
        })
        .collect())
}

/// The account's folders by path; empty for an unknown account. Each carries its effective
/// role: a folder the user chose for a role has that role, a folder detected for a role the
/// user moved elsewhere has none.
pub fn list_folders(c: &Connection, account_id: i64) -> Result<Vec<FolderInfo>> {
    // (role, folder id) of every user choice whose folder exists
    let mut chosen = Vec::new();
    for r in OVERRIDABLE_ROLES {
        if let Some((f, RoleSource::Override)) = folders::role_folder(c, account_id, r)? {
            chosen.push((r, f.id));
        }
    }
    let mut stmt = c.prepare(FOLDERS_SQL)?;
    let rows = stmt.query_map([account_id], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(5)?,
            r.get(4)?,
        ))
    })?;
    rows.map(|row| {
        let (id, path, r, total, unread, skip_sync): (_, _, _, _, _, bool) = row?;
        let detected = role(r)?;
        let effective = match chosen.iter().find(|(_, f)| *f == id) {
            Some((r, _)) => Some(*r),
            None if chosen.iter().any(|(r, _)| Some(*r) == detected) => None,
            None => detected,
        };
        Ok(FolderInfo {
            id,
            path,
            role: effective,
            total,
            unread,
            mails_synced: syncs_mails(detected) && !skip_sync,
        })
    })
    .collect()
}

/// The mail list: one row per message with a selected location (the folder; else, with a
/// sender filter, every synced folder; else the inbox folders), newest first, a missing date
/// last, ties by id. `unread`: some selected location lacks `\Seen` (`l.seen = 0`).
/// Parameters: ?1 account, ?2 folder, ?3 since, ?4 unread_only, ?5 limit, ?6 offset,
/// ?7 unprocessed_only, ?8/?9 keyset (date or `i64::MIN`, id; `i64::MAX` for the start),
/// ?10 sender pattern, ?11 date_from, ?12 date_to, ?13 visible accounts (JSON array, NULL: all).
/// The sort key is spelled as in the index `messages_list_order`, and the keyset bound is
/// always present, so the list walks that index from the cursor and stops after one page.
/// SQLite does not seek the index by the row value alone; the implied bound on the date
/// (`<= ?8`) is what makes it start at the cursor instead of at the newest mail.
pub(crate) const LIST_EMAILS_SQL: &str = r"SELECT m.id, m.thread_id, m.subject, m.from_name, m.from_addr, m.date,
       EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
               WHERE l.message_id = m.id AND l.seen = 0
                 AND (?1 IS NULL OR f.account_id = ?1)
                 AND (?13 IS NULL OR f.account_id IN (SELECT value FROM json_each(?13)))
                 AND CASE WHEN ?2 IS NOT NULL THEN l.folder_id = ?2
                          WHEN ?10 IS NOT NULL THEN 1
                          ELSE f.role = 'inbox' END),
       EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id AND a.inline = 0),
       EXISTS (SELECT 1 FROM processed p WHERE p.message_id = m.id)
FROM messages m
WHERE EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
              WHERE l.message_id = m.id
                AND (?1 IS NULL OR f.account_id = ?1)
                AND (?13 IS NULL OR f.account_id IN (SELECT value FROM json_each(?13)))
                AND CASE WHEN ?2 IS NOT NULL THEN l.folder_id = ?2
                         WHEN ?10 IS NOT NULL THEN 1
                         ELSE f.role = 'inbox' END
                AND (NOT ?4 OR l.seen = 0))
  AND (?3 IS NULL OR m.created_at > ?3)
  AND (NOT ?7 OR NOT EXISTS (SELECT 1 FROM processed p WHERE p.message_id = m.id))
  AND COALESCE(m.date, -9223372036854775808) <= ?8
  AND (COALESCE(m.date, -9223372036854775808), m.id) < (?8, ?9)
  AND (?10 IS NULL OR m.from_addr LIKE ?10 ESCAPE '\' OR m.from_name LIKE ?10 ESCAPE '\')
  AND (?11 IS NULL OR m.date >= ?11)
  AND (?12 IS NULL OR m.date < ?12)
ORDER BY COALESCE(m.date, -9223372036854775808) DESC, m.id DESC
LIMIT ?5 OFFSET ?6";

/// The list statement before `messages_list_order` (grouped join, offset paging; ?8/?9 NULL
/// for no keyset), kept only to check that `LIST_EMAILS_SQL` returns the same rows.
#[cfg(test)]
const LEGACY_LIST_EMAILS_SQL: &str = r"SELECT m.id, m.thread_id, m.subject, m.from_name, m.from_addr, m.date,
        MAX(l.seen = 0) AS unread,
        EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id AND a.inline = 0),
        EXISTS (SELECT 1 FROM processed p WHERE p.message_id = m.id)
 FROM messages m
 JOIN message_locations l ON l.message_id = m.id
 JOIN folders f ON f.id = l.folder_id
 WHERE (?1 IS NULL OR f.account_id = ?1)
   AND CASE WHEN ?2 IS NOT NULL THEN l.folder_id = ?2
            WHEN ?10 IS NOT NULL THEN 1
            ELSE f.role = 'inbox' END
   AND (?3 IS NULL OR m.created_at > ?3)
   AND (NOT ?7 OR NOT EXISTS (SELECT 1 FROM processed p WHERE p.message_id = m.id))
   AND (?8 IS NULL OR (COALESCE(m.date, -9223372036854775808), m.id) < (?8, ?9))
   AND (?10 IS NULL OR m.from_addr LIKE ?10 ESCAPE '\' OR m.from_name LIKE ?10 ESCAPE '\')
   AND (?11 IS NULL OR m.date >= ?11)
   AND (?12 IS NULL OR m.date < ?12)
 GROUP BY m.id
 HAVING NOT ?4 OR unread
 ORDER BY m.date DESC, m.id DESC
 LIMIT ?5 OFFSET ?6";

/// A row of the list statement.
fn summary_row(r: &rusqlite::Row) -> rusqlite::Result<EmailSummary> {
    Ok(EmailSummary {
        message_id: r.get(0)?,
        thread_id: r.get(1)?,
        subject: r.get(2)?,
        from_name: r.get(3)?,
        from_addr: r.get(4)?,
        date: r.get(5)?,
        unread: r.get(6)?,
        has_attachments: r.get(7)?,
        processed: r.get(8)?,
    })
}

/// One entry per message among the selected locations (the folder; else, with a sender
/// filter, every synced folder; else the inbox folders), newest first. `next_cursor` is the
/// keyset `k:<date>:<id>` of the last item, `None` on the last page.
pub fn list_emails(c: &Connection, req: &ListRequest) -> Result<EmailPage> {
    let limit = req
        .limit
        .unwrap_or(LIST_DEFAULT_LIMIT)
        .clamp(1, LIST_MAX_LIMIT) as usize;
    // Every list continues after the last seen (date, id), so mail that arrives or is marked
    // processed between two calls neither shifts nor skips the rest. A decimal offset cursor
    // (handed out by earlier versions) is still accepted for the plain list.
    let start = (i64::MAX, i64::MAX);
    let (offset, keyset) = match req.cursor.as_deref() {
        None => (0, start),
        Some(cur) if req.unprocessed_only || cur.starts_with(KEYSET_PREFIX) => {
            (0, parse_keyset(cur)?)
        }
        cur => (parse_cursor(cur)?, start),
    };
    let sender = req
        .sender
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", super::search::escape_like(s)));
    let visible = visible_json(req.visible_accounts.as_deref())?;
    let mut stmt = c.prepare_cached(LIST_EMAILS_SQL)?;
    let mut items: Vec<EmailSummary> = stmt
        .query_map(
            params![
                req.account_id,
                req.folder_id,
                req.since,
                req.unread_only,
                // one more than asked tells whether a next page exists
                (limit + 1) as i64,
                offset as i64,
                req.unprocessed_only,
                keyset.0,
                keyset.1,
                sender,
                req.date_from,
                req.date_to,
                visible
            ],
            summary_row,
        )?
        .collect::<std::result::Result<_, _>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = items.last().filter(|_| more).map(|last| {
        format!(
            "{KEYSET_PREFIX}{}:{}",
            last.date.unwrap_or(i64::MIN),
            last.message_id
        )
    });
    Ok(EmailPage { items, next_cursor })
}

type Head = (
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    String,
    Option<String>,
    Option<String>,
);

/// `raw`: the decoded text as fetched; otherwise the cleaned text (computed on the fly,
/// without storing it, while the mail is not indexed yet).
/// `offset` and `max_chars` count chars; `max_chars` is capped at `MAX_CHARS_CAP`.
///
/// `visible`: only locations in these accounts are listed and give flags; a mail with none of
/// them is `None` like an unknown one. `None` shows every location.
pub fn get_email(
    c: &Connection,
    id: i64,
    raw: bool,
    offset: usize,
    max_chars: usize,
    visible: Option<&[i64]>,
) -> Result<Option<EmailDetail>> {
    let head: Option<Head> = c
        .query_row(
            "SELECT thread_id, message_id_header, subject, from_name, from_addr, date,
                    to_json, cc_json, body_text, clean_text
             FROM messages WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?;
    let Some((thread_id, header, subject, from_name, from_addr, date, to, cc, body, clean)) = head
    else {
        return Ok(None);
    };
    let text_state = if body.is_some() {
        TextState::Ready
    } else {
        let attempts: Option<u32> = c
            .query_row(
                "SELECT attempts FROM index_queue
                 WHERE object_type = 'message' AND object_id = ?1 AND stage = ?2",
                params![id, STAGE_TEXT],
                |r| r.get(0),
            )
            .optional()?;
        match attempts {
            Some(a) if a >= MAX_ATTEMPTS => TextState::Failed,
            Some(_) => TextState::Pending,
            // never had text parts: nothing to wait for
            None => TextState::Ready,
        }
    };
    let mut stmt = c.prepare(
        "SELECT l.folder_id, f.account_id, f.path, f.role, l.flags
         FROM message_locations l JOIN folders f ON f.id = l.folder_id
         WHERE l.message_id = ?1 ORDER BY l.id",
    )?;
    let mut folders = Vec::new();
    let mut flags = BTreeSet::new();
    let rows = stmt.query_map([id], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (folder_id, account_id, path, r, location_flags) = row?;
        if visible.is_some_and(|v| !v.contains(&account_id)) {
            continue;
        }
        let parsed: Vec<String> = serde_json::from_str(&location_flags)
            .map_err(|e| Error::Invalid(format!("flags: {e}")))?;
        flags.extend(parsed);
        folders.push(EmailFolder {
            folder_id,
            account_id,
            path,
            role: role(r)?,
        });
    }
    if visible.is_some() && folders.is_empty() {
        return Ok(None);
    }
    let full = match (raw, clean, body) {
        (true, _, body) => body.unwrap_or_default(),
        (false, Some(clean), _) => clean,
        // not indexed yet: clean on the fly, as the index stage will (nothing is stored)
        (false, None, body) => clean_text(
            body.as_deref().unwrap_or(""),
            subject.as_deref().is_some_and(is_forward_subject),
        ),
    };
    let (text, truncated, total_chars) =
        slice_chars(&full, offset, max_chars.clamp(1, MAX_CHARS_CAP));
    Ok(Some(EmailDetail {
        message_id: id,
        thread_id,
        message_id_header: header,
        subject,
        from_name,
        from_addr,
        date,
        to: addresses(&to)?,
        cc: addresses(&cc)?,
        folders,
        flags: flags.into_iter().collect(),
        text,
        offset,
        truncated,
        total_chars,
        text_state,
        attachments: attachments::for_message(c, id)?
            .iter()
            .map(AttachmentInfo::of)
            .collect(),
        processed: processed::get(c, id)?.map(|p| ProcessedInfo {
            note: p.note,
            client_name: p.client_name,
            processed_at: p.processed_at,
        }),
    }))
}

/// `messages.id` has a location in one of the accounts of the JSON array `?3` (NULL: all).
const VISIBLE_MESSAGE_SQL: &str = "(?3 IS NULL OR EXISTS (
    SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
    WHERE l.message_id = messages.id AND f.account_id IN (SELECT value FROM json_each(?3))))";

/// The newest `THREAD_MAX_MESSAGES` messages, ordered oldest first, each with its cleaned
/// text capped at `THREAD_TEXT_CHARS`.
///
/// `visible`: only messages with a location in one of these accounts count (threads span
/// mailboxes); the count and the messages cover only those, and a thread with none of them
/// is `None` like an unknown one. `None` shows every message.
pub fn get_thread(
    c: &Connection,
    thread_id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<ThreadDetail>> {
    let exists: Option<i64> = c
        .query_row("SELECT id FROM threads WHERE id = ?1", [thread_id], |r| {
            r.get(0)
        })
        .optional()?;
    if exists.is_none() {
        return Ok(None);
    }
    let visible = visible_json(visible)?;
    let total_messages: u32 = c.query_row(
        // ?2 is unused here (it is the page size below)
        &format!("SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND {VISIBLE_MESSAGE_SQL}"),
        params![thread_id, THREAD_MAX_MESSAGES, visible],
        |r| r.get(0),
    )?;
    if visible.is_some() && total_messages == 0 {
        return Ok(None);
    }
    let mut stmt = c.prepare(&format!(
        "SELECT id, subject, from_name, from_addr, date, clean_text FROM
           (SELECT * FROM messages WHERE thread_id = ?1 AND {VISIBLE_MESSAGE_SQL}
            ORDER BY date DESC, id DESC LIMIT ?2)
         ORDER BY date ASC, id ASC"
    ))?;
    let messages = stmt
        .query_map(params![thread_id, THREAD_MAX_MESSAGES, visible], |r| {
            let clean: Option<String> = r.get(5)?;
            let (text, truncated, _) =
                slice_chars(clean.as_deref().unwrap_or(""), 0, THREAD_TEXT_CHARS);
            Ok(ThreadMessage {
                message_id: r.get(0)?,
                subject: r.get(1)?,
                from_name: r.get(2)?,
                from_addr: r.get(3)?,
                date: r.get(4)?,
                text,
                truncated,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(Some(ThreadDetail {
        thread_id,
        total_messages,
        messages,
    }))
}

/// Every account the message lies in (a mail can sit in several mailboxes), distinct, in the
/// order of their first location (lowest location id first); empty for an unknown message or
/// one without a location.
pub fn message_accounts(c: &Connection, message_id: i64) -> Result<Vec<i64>> {
    let mut stmt = c.prepare_cached(
        "SELECT f.account_id FROM message_locations l JOIN folders f ON f.id = l.folder_id
         WHERE l.message_id = ?1 GROUP BY f.account_id ORDER BY MIN(l.id)",
    )?;
    let rows = stmt.query_map([message_id], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The first of `accounts` that is visible (`visible` `None`: the first of all).
fn first_visible(accounts: Vec<i64>, visible: Option<&[i64]>) -> Option<i64> {
    accounts
        .into_iter()
        .find(|a| visible.is_none_or(|v| v.contains(a)))
}

/// The message's first visible account (see `message_accounts`): the message is visible if
/// any of its locations is in a visible account. `None` for an unknown message, one without a
/// location, or one in no visible account, which callers answer like an unknown one. A caller
/// that needs one account (a write) takes the one returned.
pub fn message_account(
    c: &Connection,
    message_id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<i64>> {
    Ok(first_visible(message_accounts(c, message_id)?, visible))
}

/// Every account the attachment's message lies in (see `message_accounts`); empty if unknown.
pub fn attachment_accounts(c: &Connection, attachment_id: i64) -> Result<Vec<i64>> {
    let message: Option<i64> = c
        .query_row(
            "SELECT message_id FROM attachments WHERE id = ?1",
            [attachment_id],
            |r| r.get(0),
        )
        .optional()?;
    match message {
        Some(m) => message_accounts(c, m),
        None => Ok(Vec::new()),
    }
}

/// The first visible account of the attachment's message (see `message_account`); `None` if
/// unknown or in no visible account.
pub fn attachment_account(
    c: &Connection,
    attachment_id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<i64>> {
    Ok(first_visible(
        attachment_accounts(c, attachment_id)?,
        visible,
    ))
}

/// The folder's account; `None` for an unknown folder.
pub fn folder_account(c: &Connection, folder_id: i64) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT account_id FROM folders WHERE id = ?1",
        [folder_id],
        |r| r.get(0),
    )
    .optional()?)
}

// Exactly the expression of the index `messages_clean_state`, so each count is an index range
// search instead of a pass over the table.
/// Indexed and not yet indexed mails in one statement, so both counts come from one snapshot;
/// each subquery is an index search on `messages_clean_state`.
const MESSAGE_COUNTS_SQL: &str =
    "SELECT (SELECT COUNT(*) FROM messages WHERE (clean_text IS NOT NULL) = 1),
            (SELECT COUNT(*) FROM messages WHERE (clean_text IS NOT NULL) = 0)";

/// The same counts over the mails with a location in one of the accounts of the JSON array
/// `?1`.
const VISIBLE_MESSAGE_COUNTS_SQL: &str = "SELECT COALESCE(SUM(m.clean_text IS NOT NULL), 0),
            COALESCE(SUM(m.clean_text IS NULL), 0)
     FROM messages m
     WHERE EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
                   WHERE l.message_id = m.id
                     AND f.account_id IN (SELECT value FROM json_each(?1)))";

/// Index progress; `visible`: counted over the mails (and their attachments and queue entries)
/// in these accounts only. `None` counts everything.
pub fn index_status(c: &Connection, visible: Option<&[i64]>) -> Result<IndexStatus> {
    let visible = visible_json(visible)?;
    let (indexed, unindexed): (u32, u32) = match &visible {
        None => c.query_row(MESSAGE_COUNTS_SQL, [], |r| Ok((r.get(0)?, r.get(1)?)))?,
        Some(v) => c.query_row(VISIBLE_MESSAGE_COUNTS_SQL, [v], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?,
    };
    let messages = indexed + unindexed;
    let count = |stage| match &visible {
        None => queue::count(c, stage),
        Some(v) => queue::count_in(c, stage, v),
    };
    let (pending_index, failed_index) = count(STAGE_INDEX)?;
    let (pending_embed, failed_embed) = count(STAGE_EMBED)?;
    Ok(IndexStatus {
        messages,
        indexed,
        pending_index,
        failed_index,
        pending_embed,
        failed_embed,
        attachments: match &visible {
            None => attachments::counts_total(c)?,
            Some(v) => attachments::counts_in(c, v)?,
        },
    })
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::db::accounts;
    use crate::db::attachments::AttachmentStatus;
    use crate::db::folders;
    use crate::db::messages::{self, NewMessage};
    use crate::db::processed;
    use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_EMBED, STAGE_INDEX, STAGE_TEXT};
    use crate::db::testutil::{add_msg, new_account, new_message};
    use crate::index::service::index_message;
    use crate::{Db, Error};

    struct Fx {
        db: Db,
        acc: i64,
        inbox: i64,
        archive: i64,
        inbox2: i64,
    }

    fn fx() -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (acc, inbox, archive, inbox2) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let b = accounts::insert(c, &new_account("b@x.de"), 1)?;
                Ok((
                    a,
                    folders::upsert(c, a, "INBOX", Some(FolderRole::Inbox))?,
                    folders::upsert(c, a, "Archiv", Some(FolderRole::Archive))?,
                    folders::upsert(c, b, "INBOX", Some(FolderRole::Inbox))?,
                ))
            })
            .unwrap();
        Fx {
            db,
            acc,
            inbox,
            archive,
            inbox2,
        }
    }

    impl Fx {
        fn add(&self, key: &str, date: i64, folder: i64, uid: u32) -> i64 {
            self.db
                .write(|c| Ok(add_msg(c, key, date, folder, uid)))
                .unwrap()
        }

        fn exec(&self, sql: &str, p: impl rusqlite::Params) {
            self.db
                .write(|c| {
                    c.execute(sql, p)?;
                    Ok(())
                })
                .unwrap();
        }

        fn list(&self, req: ListRequest) -> EmailPage {
            self.db.read(|c| list_emails(c, &req)).unwrap()
        }

        fn email(&self, id: i64, raw: bool, offset: usize, max: usize) -> EmailDetail {
            self.db
                .read(|c| get_email(c, id, raw, offset, max, None))
                .unwrap()
                .unwrap()
        }
    }

    fn item_ids(p: &EmailPage) -> Vec<i64> {
        p.items.iter().map(|i| i.message_id).collect()
    }

    #[test]
    fn list_emails_defaults_to_inbox_newest_first() {
        let fx = fx();
        let a = fx.add("a", 10, fx.inbox, 1);
        let b = fx.add("b", 30, fx.inbox, 2);
        let c = fx.add("c", 20, fx.inbox2, 1);
        fx.add("d", 40, fx.archive, 1);
        // same date: higher id first
        let e = fx.add("e", 10, fx.inbox, 3);
        // also in the archive: listed once
        fx.db
            .write(|c| messages::upsert_location(c, b, fx.archive, 2, &[], &[]))
            .unwrap();
        let p = fx.list(ListRequest::default());
        assert_eq!(item_ids(&p), vec![b, c, e, a]);
        assert_eq!(p.next_cursor, None);
        let p = fx.list(ListRequest {
            account_id: Some(fx.acc),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![b, e, a]);
        let p = fx.list(ListRequest {
            folder_id: Some(fx.archive),
            ..Default::default()
        });
        assert_eq!(p.items.len(), 2);
        assert_eq!(p.items[1].message_id, b);
    }

    #[test]
    fn since_uses_first_seen_time() {
        let fx = fx();
        let old_seen = fx.add("a", 900, fx.inbox, 1);
        let new_seen = fx.add("b", 10, fx.inbox, 2);
        fx.exec(
            "UPDATE messages SET created_at = ?1 WHERE id = ?2",
            params![50, old_seen],
        );
        fx.exec(
            "UPDATE messages SET created_at = ?1 WHERE id = ?2",
            params![500, new_seen],
        );
        let p = fx.list(ListRequest {
            since: Some(100),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![new_seen]);
        let p = fx.list(ListRequest {
            since: Some(500),
            ..Default::default()
        });
        assert!(p.items.is_empty());
    }

    #[test]
    fn unread_only() {
        let fx = fx();
        let seen = fx.add("a", 10, fx.inbox, 1);
        let unread = fx.add("b", 20, fx.inbox, 2);
        fx.db
            .write(|c| {
                messages::set_flags(c, fx.inbox, 1, &["\\Seen".into(), "\\Flagged".into()])?;
                messages::set_flags(c, fx.inbox, 2, &["\\Flagged".into()])?;
                Ok(())
            })
            .unwrap();
        let all = fx.list(ListRequest::default());
        assert_eq!(item_ids(&all), vec![unread, seen]);
        assert_eq!(
            all.items.iter().map(|i| i.unread).collect::<Vec<_>>(),
            vec![true, false]
        );
        let p = fx.list(ListRequest {
            unread_only: true,
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![unread]);
    }

    #[test]
    fn sender_lists_every_folder_and_dates_bound_the_mail_date() {
        let fx = fx();
        let set_from = |id: i64, name: &str, addr: &str| {
            fx.exec(
                "UPDATE messages SET from_name = ?1, from_addr = ?2 WHERE id = ?3",
                params![name, addr, id],
            )
        };
        let inbox = fx.add("a", 100, fx.inbox, 1);
        let archived = fx.add("b", 200, fx.archive, 1);
        let other_account = fx.add("c", 300, fx.inbox2, 1);
        let old = fx.add("d", 50, fx.inbox, 2);
        let someone_else = fx.add("e", 150, fx.inbox, 3);
        let literal = fx.add("f", 160, fx.inbox, 4);
        for id in [inbox, archived, other_account, old] {
            set_from(id, "Martin Berger", "martin.berger@bau.example");
        }
        set_from(someone_else, "Christine Berger", "christine@bau.example");
        set_from(literal, "100% Rabatt", "promo_x@shop.at");

        // the sender filter (name or address, case-insensitive) spans all synced folders
        let p = fx.list(ListRequest {
            sender: Some(" MARTIN.berger ".into()),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![other_account, archived, inbox, old]);
        let p = fx.list(ListRequest {
            sender: Some("berger".into()),
            account_id: Some(fx.acc),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![archived, someone_else, inbox, old]);
        // with a folder it stays in that folder
        let p = fx.list(ListRequest {
            sender: Some("martin".into()),
            folder_id: Some(fx.inbox),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![inbox, old]);
        // wildcards match literally
        let p = fx.list(ListRequest {
            sender: Some("0% r".into()),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![literal]);
        let p = fx.list(ListRequest {
            sender: Some("o_x".into()),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![literal]);
        // a blank sender is no filter: back to the inbox default
        let p = fx.list(ListRequest {
            sender: Some("  ".into()),
            account_id: Some(fx.acc),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![literal, someone_else, inbox, old]);

        // date_from is inclusive, date_to exclusive; both use the mail's own date
        let p = fx.list(ListRequest {
            sender: Some("martin".into()),
            date_from: Some(100),
            date_to: Some(300),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![archived, inbox]);
        // dates alone keep the inbox default
        let p = fx.list(ListRequest {
            date_from: Some(100),
            account_id: Some(fx.acc),
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![literal, someone_else, inbox]);
    }

    fn mark(fx: &Fx, id: i64, note: Option<&str>) {
        fx.db
            .write(|c| processed::mark(c, id, note, "agent", 5))
            .unwrap();
    }

    #[test]
    fn unprocessed_only_filters_and_summaries_say_processed() {
        let fx = fx();
        let a = fx.add("a", 10, fx.inbox, 1);
        let b = fx.add("b", 20, fx.inbox, 2);
        let c = fx.add("c", 30, fx.inbox, 3);
        mark(&fx, b, Some("fertig"));
        let all = fx.list(ListRequest::default());
        assert_eq!(item_ids(&all), vec![c, b, a]);
        assert_eq!(
            all.items.iter().map(|i| i.processed).collect::<Vec<_>>(),
            vec![false, true, false]
        );
        let p = fx.list(ListRequest {
            unprocessed_only: true,
            ..Default::default()
        });
        assert_eq!(item_ids(&p), vec![c, a]);
        assert!(p.items.iter().all(|i| !i.processed));
        assert_eq!(p.next_cursor, None);
    }

    #[test]
    fn unprocessed_paging_survives_marks_between_pages() {
        let fx = fx();
        // ids ascend with the date, so the list runs 6, 5, 4, 3, 2, 1
        let ids: Vec<i64> = (1..=6)
            .map(|i| fx.add(&format!("k{i}"), i * 10, fx.inbox, i as u32))
            .collect();
        let req = |cursor: Option<String>| ListRequest {
            unprocessed_only: true,
            limit: Some(2),
            cursor,
            ..Default::default()
        };
        let p1 = fx.list(req(None));
        assert_eq!(item_ids(&p1), vec![ids[5], ids[4]]);
        // the agent marks what it just read (this would shift an offset cursor) and also a
        // mail from page 2
        mark(&fx, ids[5], None);
        mark(&fx, ids[4], None);
        mark(&fx, ids[2], None);
        let p2 = fx.list(req(p1.next_cursor));
        assert_eq!(item_ids(&p2), vec![ids[3], ids[1]]);
        let p3 = fx.list(req(p2.next_cursor));
        assert_eq!(item_ids(&p3), vec![ids[0]]);
        assert_eq!(p3.next_cursor, None);
    }

    #[test]
    fn unprocessed_paging_handles_equal_and_missing_dates() {
        let fx = fx();
        let a = fx.add("a", 10, fx.inbox, 1);
        let b = fx.add("b", 10, fx.inbox, 2);
        let c = fx.add("c", 10, fx.inbox, 3);
        fx.exec("UPDATE messages SET date = NULL WHERE id = ?1", [a]);
        let req = |cursor: Option<String>| ListRequest {
            unprocessed_only: true,
            limit: Some(1),
            cursor,
            ..Default::default()
        };
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let p = fx.list(req(cursor));
            seen.extend(item_ids(&p));
            cursor = p.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen, vec![c, b, a]);
        // an offset cursor is not valid for an unprocessed list
        let err = fx
            .db
            .read(|co| {
                list_emails(
                    co,
                    &ListRequest {
                        unprocessed_only: true,
                        cursor: Some("5".into()),
                        ..Default::default()
                    },
                )
            })
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
    }

    #[test]
    fn get_email_shows_the_processed_note() {
        let fx = fx();
        let id = fx.add("a", 10, fx.inbox, 1);
        assert_eq!(fx.email(id, false, 0, 100).processed, None);
        mark(&fx, id, Some("Rechnung bezahlt"));
        let p = fx.email(id, false, 0, 100).processed.unwrap();
        assert_eq!(
            (p.note.as_deref(), p.client_name.as_str(), p.processed_at),
            (Some("Rechnung bezahlt"), "agent", 5)
        );
    }

    #[test]
    fn list_emails_pagination() {
        let fx = fx();
        for i in 0..130 {
            fx.add(&format!("k{i}"), i, fx.inbox, i as u32 + 1);
        }
        let mut seen = Vec::new();
        let mut cursor = None;
        for want in [25, 25, 25, 25, 25, 5] {
            let p = fx.list(ListRequest {
                cursor,
                ..Default::default()
            });
            assert_eq!(p.items.len(), want);
            seen.extend(item_ids(&p));
            cursor = p.next_cursor;
        }
        assert_eq!(cursor, None);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 130);
        let p = fx.list(ListRequest {
            limit: Some(1000),
            ..Default::default()
        });
        let last = p.items.last().unwrap();
        let want = format!("k:{}:{}", last.date.unwrap(), last.message_id);
        assert_eq!(
            (p.items.len(), p.next_cursor.as_deref()),
            (100, Some(want.as_str()))
        );
        let p = fx.list(ListRequest {
            limit: Some(0),
            ..Default::default()
        });
        assert_eq!(p.items.len(), 1);
        for bad in ["x", "-1", "99999999999999999999"] {
            let err = fx
                .db
                .read(|c| {
                    list_emails(
                        c,
                        &ListRequest {
                            cursor: Some(bad.into()),
                            ..Default::default()
                        },
                    )
                })
                .unwrap_err();
            assert!(matches!(err, Error::Invalid(_)), "{bad}: {err}");
        }
        // beyond the end: empty, no next page
        let p = fx.list(ListRequest {
            cursor: Some(u32::MAX.to_string()),
            ..Default::default()
        });
        assert_eq!((p.items.len(), p.next_cursor), (0, None));
    }

    #[test]
    fn list_emails_walks_the_order_index_without_sorting() {
        let fx = fx();
        let plan = fx
            .db
            .read(|c| {
                Ok(crate::db::testutil::plan(
                    c,
                    LIST_EMAILS_SQL,
                    params![
                        None::<i64>,
                        None::<i64>,
                        None::<i64>,
                        false,
                        26,
                        0,
                        false,
                        i64::MAX,
                        i64::MAX,
                        None::<String>,
                        None::<i64>,
                        None::<i64>,
                        None::<String>
                    ],
                ))
            })
            .unwrap();
        let text = plan.join("\n");
        assert!(
            plan.iter().any(|l| l.contains("messages_list_order")),
            "{text}"
        );
        assert!(!plan.iter().any(|l| l.contains("TEMP B-TREE")), "{text}");
        // a range search from the cursor, not a scan from the newest mail
        assert!(
            plan.iter()
                .any(|l| l.starts_with("SEARCH m USING INDEX messages_list_order (<expr><?)")),
            "{text}"
        );
    }

    #[test]
    fn plain_list_pages_by_keyset_and_new_mail_shifts_nothing() {
        let fx = fx();
        let ids: Vec<i64> = (1..=5)
            .map(|i| fx.add(&format!("k{i}"), i * 10, fx.inbox, i as u32))
            .collect();
        let req = |cursor: Option<String>| ListRequest {
            limit: Some(2),
            cursor,
            ..Default::default()
        };
        let p1 = fx.list(req(None));
        assert_eq!(item_ids(&p1), vec![ids[4], ids[3]]);
        assert!(p1.next_cursor.as_deref().unwrap().starts_with("k:"));
        fx.add("newer", 1000, fx.inbox, 99); // arrives between two pages
        let p2 = fx.list(req(p1.next_cursor));
        assert_eq!(item_ids(&p2), vec![ids[2], ids[1]]);
        // a legacy offset cursor still works on the plain list
        assert_eq!(
            item_ids(&fx.list(req(Some("4".into())))),
            vec![ids[1], ids[0]]
        );
    }

    /// Every page of `LEGACY_LIST_EMAILS_SQL` for `req`, paged by offset, concatenated.
    fn legacy_list_all(fx: &Fx, req: &ListRequest) -> Vec<EmailSummary> {
        let limit = req.limit.unwrap() as i64;
        let sender = req
            .sender
            .as_deref()
            .map(|s| format!("%{}%", crate::query::search::escape_like(s)));
        let mut all = Vec::new();
        let mut offset = 0;
        loop {
            let page: Vec<EmailSummary> = fx
                .db
                .read(|c| {
                    let mut stmt = c.prepare(LEGACY_LIST_EMAILS_SQL)?;
                    let rows = stmt.query_map(
                        params![
                            req.account_id,
                            req.folder_id,
                            req.since,
                            req.unread_only,
                            limit + 1,
                            offset,
                            req.unprocessed_only,
                            None::<i64>,
                            None::<i64>,
                            sender,
                            req.date_from,
                            req.date_to
                        ],
                        summary_row,
                    )?;
                    Ok(rows.collect::<std::result::Result<_, _>>()?)
                })
                .unwrap();
            let more = page.len() as i64 > limit;
            all.extend(page.into_iter().take(limit as usize));
            if !more {
                return all;
            }
            offset += limit;
        }
    }

    /// Every page of `list_emails` for `req`, following `next_cursor`, concatenated.
    fn list_all(fx: &Fx, req: &ListRequest) -> Vec<EmailSummary> {
        let mut all = Vec::new();
        let mut cursor = None;
        loop {
            let p = fx.list(ListRequest {
                cursor,
                ..req.clone()
            });
            assert!(p.items.len() <= req.limit.unwrap() as usize);
            all.extend(p.items);
            cursor = p.next_cursor;
            if cursor.is_none() {
                return all;
            }
        }
    }

    #[test]
    fn list_sql_matches_the_legacy_query_on_a_grid() {
        let fx = fx();
        let seen = || vec!["\\Seen".to_string()];
        // (message, folder, uid, seen) locations and the message's sender and created_at
        let mail = |key: &str,
                    date: Option<i64>,
                    created: i64,
                    from: (&str, &str),
                    locs: &[(i64, u32, bool)]| {
            fx.db
                .write(|c| {
                    let (id, _) = messages::upsert_message(c, &new_message(key, 0), 1)?;
                    for &(folder, uid, is_seen) in locs {
                        let flags = if is_seen { seen() } else { vec![] };
                        messages::upsert_location(c, id, folder, uid, &flags, &[])?;
                    }
                    c.execute(
                        "UPDATE messages SET date = ?1, created_at = ?2, from_name = ?3,
                                from_addr = ?4 WHERE id = ?5",
                        params![date, created, from.0, from.1, id],
                    )?;
                    Ok(id)
                })
                .unwrap()
        };
        let (inbox, archive, inbox2) = (fx.inbox, fx.archive, fx.inbox2);
        let nobody = ("Anna", "anna@x.de");
        // in two folders of one account: unread in the inbox, read in the archive; the
        // sender matches by name only
        mail(
            "two_folders",
            Some(40),
            10,
            ("Martin Berger", "martin@bau.example"),
            &[(inbox, 1, false), (archive, 1, true)],
        );
        // same date, higher id; in two accounts (read in a, unread in b); matches by address
        mail(
            "two_accounts",
            Some(40),
            20,
            ("Eva", "eva.berger@x.at"),
            &[(inbox, 2, true), (inbox2, 1, false)],
        );
        // only in the archive
        mail("archive_only", Some(20), 30, nobody, &[(archive, 2, false)]);
        // no date: last
        mail("no_date", None, 60, nobody, &[(inbox, 3, false)]);
        // a second undated inbox mail: the default list holds two undated mails, so a keyset
        // cursor at an undated mail is handed out with a row still to come
        mail("no_date_inbox", None, 65, nobody, &[(inbox, 9, true)]);
        mail(
            "no_date_archive",
            None,
            5,
            ("berger", "s@x.de"),
            &[(archive, 6, false)],
        );
        // processed, with attachments
        let processed = mail("processed", Some(30), 70, nobody, &[(inbox, 4, true)]);
        mark(&fx, processed, None);
        add_attachments(&fx, processed);
        mail(
            "other_account",
            Some(10),
            80,
            ("Berger GmbH", "office@gmbh.at"),
            &[(inbox2, 2, true)],
        );
        // equal newest dates
        mail("newest", Some(50), 90, nobody, &[(inbox, 5, false)]);
        mail(
            "newest_tie",
            Some(50),
            40,
            nobody,
            &[(inbox, 6, true), (archive, 3, false)],
        );
        // on the date bounds 15 (inclusive) and 45 (exclusive)
        mail(
            "edge_15",
            Some(15),
            55,
            ("X", "x@berger.at"),
            &[(inbox, 7, false)],
        );
        mail(
            "edge_45",
            Some(45),
            100,
            nobody,
            &[(archive, 4, true), (inbox2, 3, false)],
        );
        mail(
            "read_everywhere",
            Some(25),
            45,
            nobody,
            &[(inbox, 8, true), (archive, 5, true)],
        );

        let mut combos = 0;
        let mut rows = 0;
        for account_id in [None, Some(fx.acc)] {
            for folder_id in [None, Some(inbox), Some(archive), Some(inbox2)] {
                for unread_only in [false, true] {
                    for unprocessed_only in [false, true] {
                        for sender in [None, Some("berger")] {
                            for since in [None, Some(50)] {
                                for (date_from, date_to) in [(None, None), (Some(15), Some(45))] {
                                    for limit in [2, 3] {
                                        let req = ListRequest {
                                            account_id,
                                            folder_id,
                                            since,
                                            unread_only,
                                            unprocessed_only,
                                            sender: sender.map(Into::into),
                                            date_from,
                                            date_to,
                                            limit: Some(limit),
                                            cursor: None,
                                            visible_accounts: None,
                                        };
                                        let want = legacy_list_all(&fx, &req);
                                        assert_eq!(list_all(&fx, &req), want, "{req:?}");
                                        combos += 1;
                                        rows += want.len();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(combos, 512);
        // the default list holds every inbox mail of both accounts
        let all = legacy_list_all(
            &fx,
            &ListRequest {
                limit: Some(100),
                ..Default::default()
            },
        );
        assert_eq!(all.len(), 11);
        assert!(rows > 500, "{rows}");
    }

    #[test]
    fn paging_continues_past_a_cursor_at_an_undated_mail() {
        let fx = fx();
        let dated = fx.add("dated", 10, fx.inbox, 1);
        let u1 = fx.add("undated1", 0, fx.inbox, 2);
        let u2 = fx.add("undated2", 0, fx.inbox, 3);
        fx.exec(
            "UPDATE messages SET date = NULL WHERE id IN (?1, ?2)",
            params![u1, u2],
        );
        let req = |cursor: Option<String>| ListRequest {
            limit: Some(1),
            cursor,
            ..Default::default()
        };
        let p1 = fx.list(req(None));
        assert_eq!(item_ids(&p1), vec![dated]);
        // the first undated mail (higher id first), with another undated mail still to come
        let p2 = fx.list(req(p1.next_cursor));
        assert_eq!(item_ids(&p2), vec![u2]);
        let cursor = p2.next_cursor.unwrap();
        assert!(cursor.starts_with("k:-9223372036854775808:"), "{cursor}");
        let p3 = fx.list(req(Some(cursor)));
        assert_eq!(item_ids(&p3), vec![u1]);
        assert_eq!(p3.next_cursor, None);
    }

    /// One page (limit + 1 lookahead) of `LEGACY_LIST_EMAILS_SQL` at `offset`.
    fn legacy_page(c: &Connection, req: &ListRequest, offset: i64) -> Result<Vec<EmailSummary>> {
        let sender = req
            .sender
            .as_deref()
            .map(|s| format!("%{}%", crate::query::search::escape_like(s)));
        let mut stmt = c.prepare_cached(LEGACY_LIST_EMAILS_SQL)?;
        let rows = stmt.query_map(
            params![
                req.account_id,
                req.folder_id,
                req.since,
                req.unread_only,
                req.limit.unwrap() as i64 + 1,
                offset,
                req.unprocessed_only,
                None::<i64>,
                None::<i64>,
                sender,
                req.date_from,
                req.date_to
            ],
            summary_row,
        )?;
        let mut page: Vec<EmailSummary> = rows.collect::<std::result::Result<_, _>>()?;
        page.truncate(req.limit.unwrap() as usize);
        Ok(page)
    }

    /// Median wall time of 20 warm runs of `f`, in ms.
    fn median_ms(mut f: impl FnMut()) -> f64 {
        f(); // warm the cache
        let mut t: Vec<f64> = (0..20)
            .map(|_| {
                let start = std::time::Instant::now();
                f();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        t.sort_by(f64::total_cmp);
        (t[9] + t[10]) / 2.0
    }

    /// Legacy against new query on a mailbox of realistic size. Ignored: it builds 100 000
    /// mails. Run with `cargo test -p mailbrain-core list_emails_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn list_emails_timing_on_a_large_mailbox() {
        const N: i64 = 100_000;
        const BASE: i64 = 1_600_000_000;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mail.sqlite");
        // message i (1..=N): date BASE + 60 i, distinct and ascending with the id
        let archive_of = |i: i64| i % 25 == 0; // 4 000
        let inbox2_of = |i: i64| i % 100 == 1; // 1 000
        let inbox_of = |i: i64| !archive_of(i) && !inbox2_of(i); // 95 000
        let next_inbox = |mut i: i64| {
            while !inbox_of(i) {
                i += 1;
            }
            i
        };
        // 30 unread inbox mails over the whole range, 3 among the oldest thousand
        let mut unread: Vec<i64> = (0..30).map(|k| next_inbox(17 + k * 3_331)).collect();
        unread.extend([next_inbox(150), next_inbox(480), next_inbox(910)]);
        // the tiny folder: 5 old inbox mails (oldest tenth), also in the inbox
        let tiny_mails: Vec<i64> = [1_002, 3_002, 5_002, 7_002, 9_002]
            .into_iter()
            .map(next_inbox)
            .collect();
        let rare = "selten.absender@kanzlei-beispiel.at";
        let rare_mails = [12_345, 37_001, 61_111, 88_888];

        let (acc1, acc2, inbox, archive, tiny, inbox2) = {
            let db = Db::open(&path).unwrap();
            let ids = db
                .write(|c| {
                    let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                    let b = accounts::insert(c, &new_account("b@x.de"), 1)?;
                    let inbox = folders::upsert(c, a, "INBOX", Some(FolderRole::Inbox))?;
                    let archive = folders::upsert(c, a, "Archiv", Some(FolderRole::Archive))?;
                    let tiny = folders::upsert(c, a, "Projekte/Alt", None)?;
                    let inbox2 = folders::upsert(c, b, "INBOX", Some(FolderRole::Inbox))?;
                    let mut msg = c.prepare(
                        "INSERT INTO messages (id, message_key, message_id_header, from_addr,
                             from_name, subject, date, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    )?;
                    let mut loc = c.prepare(
                        "INSERT INTO message_locations (message_id, folder_id, uid, flags)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?;
                    for i in 1..=N {
                        let (addr, name) = if rare_mails.contains(&i) {
                            (rare.to_string(), "Dr. Selten Absender".to_string())
                        } else {
                            (
                                format!("vorname.nachname{}@firma{}.example.at", i % 700, i % 53),
                                format!("Vorname Nachname {}", i % 700),
                            )
                        };
                        msg.execute(params![
                            i,
                            format!("<{i}.{}@mail.firma{}.example.at>", i * 7919, i % 53),
                            format!("<{i}@mail.example.at>"),
                            addr,
                            name,
                            format!(
                                "AW: Angebot Nr. {} zur Wohnung Musterstraße {}, Termin am Montag",
                                i,
                                i % 120
                            ),
                            BASE + 60 * i
                        ])?;
                        let folder = if archive_of(i) {
                            archive
                        } else if inbox2_of(i) {
                            inbox2
                        } else {
                            inbox
                        };
                        let flags = if unread.contains(&i) {
                            "[]"
                        } else {
                            r#"["\\Seen"]"#
                        };
                        loc.execute(params![i, folder, i, flags])?;
                        if tiny_mails.contains(&i) {
                            loc.execute(params![i, tiny, i, r#"["\\Seen"]"#])?;
                        }
                    }
                    c.execute_batch("ANALYZE")?;
                    Ok((a, b, inbox, archive, tiny, inbox2))
                })
                .unwrap();
            ids
        };
        // reopen as the app does (readers, `PRAGMA optimize` at open)
        let db = Db::open(&path).unwrap();
        let stat: i64 = db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM sqlite_stat1", [], |r| r.get(0))?))
            .unwrap();
        assert!(stat > 0);
        let in_folder = |f: i64| -> i64 {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM message_locations WHERE folder_id = ?1",
                    [f],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        assert_eq!(
            (
                in_folder(inbox),
                in_folder(archive),
                in_folder(tiny),
                in_folder(inbox2)
            ),
            (95_000, 4_000, 5, 1_000)
        );

        let req = |f: &dyn Fn(&mut ListRequest)| {
            let mut r = ListRequest {
                limit: Some(25),
                ..Default::default()
            };
            f(&mut r);
            r
        };
        let default1 = req(&|r| r.account_id = Some(acc1));
        // the keyset position of the 50 000th mail of the default list of account 1
        let middle = db
            .read(|c| {
                legacy_page(
                    c,
                    &ListRequest {
                        limit: Some(1),
                        ..default1.clone()
                    },
                    49_999,
                )
            })
            .unwrap()
            .remove(0);
        let middle_cursor = format!("k:{}:{}", middle.date.unwrap(), middle.message_id);
        let cases: Vec<(&str, ListRequest, i64, Option<String>)> = vec![
            ("(a) default, account 1", default1.clone(), 0, None),
            (
                "(b) tiny folder",
                req(&|r| r.folder_id = Some(tiny)),
                0,
                None,
            ),
            (
                "(c) unread_only, account 1",
                req(&|r| {
                    r.account_id = Some(acc1);
                    r.unread_only = true
                }),
                0,
                None,
            ),
            (
                "(d) rare sender",
                req(&|r| r.sender = Some(rare.into())),
                0,
                None,
            ),
            (
                "(e) archive folder",
                req(&|r| r.folder_id = Some(archive)),
                0,
                None,
            ),
            (
                "(f) default, deep page",
                default1.clone(),
                50_000,
                Some(middle_cursor),
            ),
            (
                "(g) account 2 inbox",
                req(&|r| r.account_id = Some(acc2)),
                0,
                None,
            ),
        ];
        println!("case | legacy ms | new ms | rows");
        for (name, r, offset, cursor) in &cases {
            let new_req = ListRequest {
                cursor: cursor.clone(),
                ..r.clone()
            };
            let old = db.read(|c| legacy_page(c, r, *offset)).unwrap();
            let new = db.read(|c| list_emails(c, &new_req)).unwrap().items;
            assert_eq!(new, old, "{name}");
            let legacy_ms = median_ms(|| {
                db.read(|c| legacy_page(c, r, *offset)).unwrap();
            });
            let new_ms = median_ms(|| {
                db.read(|c| list_emails(c, &new_req)).unwrap();
            });
            println!("{name} | {legacy_ms:.2} | {new_ms:.2} | {}", new.len());
        }
        for (name, folder, account, unread) in [
            ("(b)", Some(tiny), None, false),
            ("(c)", None, Some(acc1), true),
        ] {
            let plan = db
                .read(|c| {
                    Ok(crate::db::testutil::plan(
                        c,
                        LIST_EMAILS_SQL,
                        params![
                            account,
                            folder,
                            None::<i64>,
                            unread,
                            26,
                            0,
                            false,
                            i64::MAX,
                            i64::MAX,
                            None::<String>,
                            None::<i64>,
                            None::<i64>,
                            None::<String>
                        ],
                    ))
                })
                .unwrap();
            println!("PLAN new {name}:\n{}", plan.join("\n"));
        }
    }

    #[test]
    fn get_email_returns_clean_text_and_raw_on_request() {
        let fx = fx();
        let id = fx
            .db
            .write(|c| {
                let m = NewMessage {
                    message_id_header: Some("<1@x.de>".into()),
                    from: Some(Address {
                        name: Some("Eva".into()),
                        addr: "eva@x.de".into(),
                    }),
                    to: vec![Address {
                        name: None,
                        addr: "a@x.de".into(),
                    }],
                    cc: vec![Address {
                        name: Some("Max".into()),
                        addr: "max@x.de".into(),
                    }],
                    subject: Some("Termin".into()),
                    ..new_message("k", 100)
                };
                let (id, _) = messages::upsert_message(c, &m, 1)?;
                messages::upsert_location(c, id, fx.inbox, 1, &["\\Seen".into()], &[])?;
                messages::upsert_location(c, id, fx.archive, 7, &["\\Flagged".into()], &[])?;
                messages::set_body_text(c, id, "Passt.\n\n> alt")?;
                index_message(c, id)?;
                Ok(id)
            })
            .unwrap();
        let e = fx.email(id, false, 0, DEFAULT_MAX_CHARS);
        assert_eq!(e.text, "Passt.");
        assert_eq!((e.truncated, e.total_chars, e.offset), (false, 6, 0));
        assert_eq!(e.text_state, TextState::Ready);
        assert_eq!(e.subject.as_deref(), Some("Termin"));
        assert_eq!(e.message_id_header.as_deref(), Some("<1@x.de>"));
        assert_eq!(
            (e.from_name.as_deref(), e.from_addr.as_deref()),
            (Some("Eva"), Some("eva@x.de"))
        );
        assert_eq!(e.to[0].addr, "a@x.de");
        assert_eq!(e.cc[0].name.as_deref(), Some("Max"));
        assert_eq!(e.flags, vec!["\\Flagged".to_string(), "\\Seen".to_string()]);
        assert_eq!(
            e.folders,
            vec![
                EmailFolder {
                    folder_id: fx.inbox,
                    account_id: fx.acc,
                    path: "INBOX".into(),
                    role: Some(FolderRole::Inbox),
                },
                EmailFolder {
                    folder_id: fx.archive,
                    account_id: fx.acc,
                    path: "Archiv".into(),
                    role: Some(FolderRole::Archive),
                },
            ]
        );
        assert!(e.thread_id.is_some());
        let raw = fx.email(id, true, 0, DEFAULT_MAX_CHARS);
        assert_eq!(raw.text, "Passt.\n\n> alt");
        // not yet indexed: cleaned on the fly
        fx.exec("UPDATE messages SET clean_text = NULL WHERE id = ?1", [id]);
        assert_eq!(fx.email(id, false, 0, DEFAULT_MAX_CHARS).text, "Passt.");
    }

    #[test]
    fn a_forward_keeps_the_forwarded_text_indexed_and_on_the_fly() {
        let fx = fx();
        let body = "FYI\n\nVon: Lieferant <l@x.de>\nGesendet: Montag\nAn: Tom\n\nAngebot 4711.";
        let id = fx
            .db
            .write(|c| {
                let m = NewMessage {
                    subject: Some("WG: Angebot".into()),
                    ..new_message("k", 100)
                };
                let (id, _) = messages::upsert_message(c, &m, 1)?;
                messages::upsert_location(c, id, fx.inbox, 1, &[], &[])?;
                messages::set_body_text(c, id, body)?;
                Ok(id)
            })
            .unwrap();
        // not indexed yet: cleaned on the fly
        assert_eq!(
            fx.email(id, false, 0, DEFAULT_MAX_CHARS).text,
            "FYI\n\nAngebot 4711."
        );
        fx.db.write(|c| index_message(c, id)).unwrap();
        let stored: String = fx
            .db
            .read(|c| {
                Ok(
                    c.query_row("SELECT clean_text FROM messages WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(stored, "FYI\n\nAngebot 4711.");
    }

    #[test]
    fn get_email_cleans_on_the_fly_when_not_indexed() {
        let fx = fx();
        let id = fx.add("k", 1, fx.inbox, 1);
        fx.db
            .write(|c| messages::set_body_text(c, id, "Passt.\n\n> alt"))
            .unwrap();
        let e = fx.email(id, false, 0, DEFAULT_MAX_CHARS);
        assert_eq!(e.text, "Passt.");
        assert_eq!((e.truncated, e.total_chars, e.offset), (false, 6, 0));
        assert_eq!(e.text_state, TextState::Ready);
        // offsets count in the cleaned text
        let p = fx.email(id, false, 2, 3);
        assert_eq!(
            (p.text.as_str(), p.truncated, p.total_chars),
            ("sst", true, 6)
        );
        // raw: the body unchanged
        assert_eq!(
            fx.email(id, true, 0, DEFAULT_MAX_CHARS).text,
            "Passt.\n\n> alt"
        );
        // a read function writes nothing
        let stored: Option<String> = fx
            .db
            .read(|c| {
                Ok(
                    c.query_row("SELECT clean_text FROM messages WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(stored, None);
    }

    #[test]
    fn get_email_truncates_on_char_boundaries() {
        let fx = fx();
        let id = fx.add("k", 1, fx.inbox, 1);
        let text = "ä".repeat(30_000);
        fx.db
            .write(|c| {
                messages::set_body_text(c, id, &text)?;
                messages::set_clean(c, id, &text, None)
            })
            .unwrap();
        let first = fx.email(id, false, 0, 20_000);
        assert_eq!(first.text.chars().count(), 20_000);
        assert!(first.truncated);
        assert_eq!(first.total_chars, 30_000);
        let rest = fx.email(id, false, 20_000, 20_000);
        assert_eq!(rest.text.chars().count(), 10_000);
        assert_eq!(rest.offset, 20_000);
        assert!(!rest.truncated);
        assert_eq!(first.text + &rest.text, text);
        let beyond = fx.email(id, true, 40_000, 20_000);
        assert_eq!((beyond.text.as_str(), beyond.truncated), ("", false));
        // max_chars is capped
        let big = "b".repeat(150_000);
        fx.db
            .write(|c| messages::set_clean(c, id, &big, None))
            .unwrap();
        let e = fx.email(id, false, 0, 1_000_000);
        assert_eq!((e.text.len(), e.truncated), (MAX_CHARS_CAP, true));
    }

    #[test]
    fn get_email_text_state() {
        let fx = fx();
        let id = fx.add("k", 1, fx.inbox, 1);
        let no_parts = fx.add("n", 1, fx.inbox, 2);
        fx.db
            .write(|c| queue::enqueue(c, "message", id, STAGE_TEXT))
            .unwrap();
        assert_eq!(fx.email(id, false, 0, 100).text_state, TextState::Pending);
        fx.db
            .write(|c| {
                for _ in 0..MAX_ATTEMPTS {
                    queue::fail(c, "message", id, STAGE_TEXT, "e", 0)?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(fx.email(id, false, 0, 100).text_state, TextState::Failed);
        fx.db
            .write(|c| {
                messages::set_body_text(c, id, "Hallo")?;
                queue::complete(c, "message", id, STAGE_TEXT)
            })
            .unwrap();
        let e = fx.email(id, true, 0, 100);
        assert_eq!((e.text_state, e.text.as_str()), (TextState::Ready, "Hallo"));
        // never had text parts: nothing to wait for
        let e = fx.email(no_parts, false, 0, 100);
        assert_eq!((e.text_state, e.text.as_str()), (TextState::Ready, ""));
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["text_state"], "ready");
    }

    #[test]
    fn unknown_ids_are_none() {
        let fx = fx();
        assert!(fx
            .db
            .read(|c| get_email(c, 999, false, 0, 100, None))
            .unwrap()
            .is_none());
        assert!(fx.db.read(|c| get_thread(c, 999, None)).unwrap().is_none());
        assert!(fx.db.read(|c| list_folders(c, 999)).unwrap().is_empty());
    }

    #[test]
    fn get_thread_orders_by_date_and_caps_text() {
        let fx = fx();
        let ids: Vec<i64> = [30, 10, 20]
            .iter()
            .enumerate()
            .map(|(i, d)| fx.add(&format!("k{i}"), *d, fx.inbox, i as u32 + 1))
            .collect();
        fx.exec(
            "INSERT INTO threads (id, subject_norm) VALUES (7, 'termin')",
            [],
        );
        for id in &ids {
            fx.exec(
                "UPDATE messages SET thread_id = 7, clean_text = 'kurz' WHERE id = ?1",
                [id],
            );
        }
        let long = "ö".repeat(6_000);
        fx.exec(
            "UPDATE messages SET clean_text = ?1 WHERE id = ?2",
            params![long, ids[1]],
        );
        fx.exec(
            "UPDATE messages SET clean_text = NULL WHERE id = ?1",
            [ids[2]],
        );
        let t = fx.db.read(|c| get_thread(c, 7, None)).unwrap().unwrap();
        assert_eq!(t.thread_id, 7);
        assert_eq!(t.total_messages, 3);
        assert_eq!(
            t.messages.iter().map(|m| m.message_id).collect::<Vec<_>>(),
            vec![ids[1], ids[2], ids[0]]
        );
        assert_eq!(t.messages[0].text.chars().count(), THREAD_TEXT_CHARS);
        assert!(t.messages[0].truncated);
        assert_eq!(
            (t.messages[1].text.as_str(), t.messages[1].truncated),
            ("", false)
        );
        assert_eq!(
            (t.messages[2].text.as_str(), t.messages[2].truncated),
            ("kurz", false)
        );

        // at most 50 messages: the newest, still oldest first
        fx.exec(
            "INSERT INTO threads (id, subject_norm) VALUES (8, 'lang')",
            [],
        );
        for i in 0..60 {
            let id = fx.add(&format!("t{i}"), 1000 + i, fx.archive, i as u32 + 1);
            fx.exec("UPDATE messages SET thread_id = 8 WHERE id = ?1", [id]);
        }
        let t = fx.db.read(|c| get_thread(c, 8, None)).unwrap().unwrap();
        assert_eq!((t.total_messages, t.messages.len()), (60, 50));
        // the 11th oldest comes first
        let dates: Vec<i64> = t.messages.iter().filter_map(|m| m.date).collect();
        assert_eq!(dates, (1010..1060).collect::<Vec<i64>>());
    }

    /// The role an agent sees is the one write actions use: the user's choice beats the
    /// detected role; whether mails are synced still follows the detected role.
    #[test]
    fn list_folders_reports_the_effective_role() {
        let fx = fx();
        let (trash, alt) = fx
            .db
            .write(|c| {
                let trash = folders::upsert(c, fx.acc, "Trash", Some(FolderRole::Trash))?;
                let alt = folders::upsert(c, fx.acc, "Alt", None)?;
                folders::set_role_override(c, fx.acc, FolderRole::Trash, Some("Alt"))?;
                // An override to a folder that does not exist changes nothing.
                folders::set_role_override(c, fx.acc, FolderRole::Archive, Some("Gone"))?;
                Ok((trash, alt))
            })
            .unwrap();
        let f = fx.db.read(|c| list_folders(c, fx.acc)).unwrap();
        let roles: Vec<_> = f.iter().map(|f| (f.id, f.role, f.mails_synced)).collect();
        assert_eq!(
            roles,
            [
                (alt, Some(FolderRole::Trash), true),
                (fx.archive, Some(FolderRole::Archive), true),
                (fx.inbox, Some(FolderRole::Inbox), true),
                (trash, None, false),
            ]
        );
    }

    /// Gmail's skipped views are listed, but their mails are not synced.
    #[test]
    fn list_folders_reports_a_skipped_folder_as_not_synced() {
        let fx = fx();
        let view = fx
            .db
            .write(|c| folders::upsert_full(c, fx.acc, "[Gmail]/Wichtig", None, false, true))
            .unwrap();
        let f = fx.db.read(|c| list_folders(c, fx.acc)).unwrap();
        let synced: Vec<_> = f.iter().map(|f| (f.id, f.mails_synced)).collect();
        assert_eq!(
            synced,
            [(fx.archive, true), (fx.inbox, true), (view, false)]
        );
    }

    #[test]
    fn folder_unread_count_searches_the_seen_index() {
        let fx = fx();
        let plan = fx
            .db
            .read(|c| Ok(crate::db::testutil::plan(c, FOLDERS_SQL, [fx.acc])))
            .unwrap();
        let text = plan.join("\n");
        assert!(
            plan.iter()
                .any(|l| l.starts_with("SEARCH l") && l.contains("message_locations_folder_seen")),
            "{text}"
        );
        assert!(!plan.iter().any(|l| l.starts_with("SCAN l")), "{text}");
    }

    #[test]
    fn list_folders_counts_unread() {
        let fx = fx();
        for uid in 1..=3 {
            fx.add(&format!("k{uid}"), 1, fx.inbox, uid);
        }
        fx.db
            .write(|c| {
                messages::set_flags(c, fx.inbox, 1, &["\\Seen".into()])?;
                folders::set_state(c, fx.inbox, 1, None, 3)
            })
            .unwrap();
        let f = fx.db.read(|c| list_folders(c, fx.acc)).unwrap();
        assert_eq!(
            f,
            vec![
                FolderInfo {
                    id: fx.archive,
                    path: "Archiv".into(),
                    role: Some(FolderRole::Archive),
                    total: 0,
                    unread: 0,
                    mails_synced: true,
                },
                FolderInfo {
                    id: fx.inbox,
                    path: "INBOX".into(),
                    role: Some(FolderRole::Inbox),
                    total: 3,
                    unread: 2,
                    mails_synced: true,
                },
            ]
        );
        let a = fx.db.read(list_accounts).unwrap();
        assert_eq!(
            a[0],
            AccountInfo {
                id: fx.acc,
                address: "a@x.de".into(),
                permission_level: 1,
                sync_state: SyncState::Idle,
            }
        );
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn index_status_counts_use_the_expression_index() {
        let fx = fx();
        let plan = fx
            .db
            .read(|c| Ok(crate::db::testutil::plan(c, MESSAGE_COUNTS_SQL, [])))
            .unwrap();
        let text = plan.join(
            "
",
        );
        // both subqueries search the expression index; nothing scans the table
        let searches = plan
            .iter()
            .filter(|l| l.starts_with("SEARCH") && l.contains("messages_clean_state"))
            .count();
        assert_eq!(searches, 2, "{text}");
        assert!(
            !plan.iter().any(|l| l.starts_with("SCAN messages")),
            "{text}"
        );
    }

    #[test]
    fn index_status_counts() {
        let fx = fx();
        let ids: Vec<i64> = (1..=5)
            .map(|i| fx.add(&format!("k{i}"), i, fx.inbox, i as u32))
            .collect();
        fx.db
            .write(|c| {
                messages::set_clean(c, ids[0], "x", None)?;
                messages::set_clean(c, ids[1], "y", None)?;
                queue::enqueue(c, "message", ids[2], STAGE_INDEX)?;
                queue::enqueue(c, "message", ids[3], STAGE_INDEX)?;
                queue::enqueue(c, "message", ids[0], STAGE_EMBED)?;
                queue::enqueue(c, "message", ids[1], STAGE_EMBED)?;
                queue::enqueue(c, "message", ids[4], STAGE_TEXT)?;
                for _ in 0..MAX_ATTEMPTS {
                    queue::fail(c, "message", ids[3], STAGE_INDEX, "e", 0)?;
                    queue::fail(c, "message", ids[1], STAGE_EMBED, "e", 0)?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(
            fx.db.read(|c| index_status(c, None)).unwrap(),
            IndexStatus {
                messages: 5,
                indexed: 2,
                pending_index: 1,
                failed_index: 1,
                pending_embed: 1,
                failed_embed: 1,
                attachments: AttachmentCounts::default(),
            }
        );
    }

    fn add_attachments(fx: &Fx, id: i64) {
        use crate::mail::model::PartInfo;
        let part = |p: &str, name: &str, mime: &str| PartInfo {
            part: p.into(),
            mime_type: mime.into(),
            charset: None,
            encoding: None,
            size: 10,
            filename: Some(name.into()),
            is_attachment: true,
            disposition: None,
        };
        fx.db
            .write(|c| {
                attachments::sync_for_message(
                    c,
                    id,
                    &[
                        part("2", "a.pdf", "application/pdf"),
                        part("3", "b.png", "image/png"),
                    ],
                    Some(1),
                    1_000_000,
                    |m, _| m == "application/pdf",
                )
            })
            .unwrap();
    }

    #[test]
    fn list_and_detail_report_attachments() {
        let fx = fx();
        let with = fx.add("w", 200, fx.inbox, 1);
        let without = fx.add("n", 100, fx.inbox, 2);
        add_attachments(&fx, with);
        let page = fx.list(ListRequest::default());
        let flags: Vec<(i64, bool)> = page
            .items
            .iter()
            .map(|i| (i.message_id, i.has_attachments))
            .collect();
        assert_eq!(flags, vec![(with, true), (without, false)]);
        let d = fx.email(with, false, 0, 100);
        let got: Vec<(Option<&str>, &str, AttachmentStatus)> = d
            .attachments
            .iter()
            .map(|a| (a.filename.as_deref(), a.mime_type.as_str(), a.status))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some("a.pdf"), "application/pdf", AttachmentStatus::Pending),
                (Some("b.png"), "image/png", AttachmentStatus::SkippedType),
            ]
        );
        assert!(fx.email(without, false, 0, 100).attachments.is_empty());
    }

    #[test]
    fn inline_images_are_listed_as_inline_and_not_flagged() {
        use crate::mail::model::PartInfo;
        let fx = fx();
        let m = fx.add("w", 200, fx.inbox, 1);
        fx.db
            .write(|c| {
                attachments::sync_for_message(
                    c,
                    m,
                    &[PartInfo {
                        part: "2".into(),
                        mime_type: "image/png".into(),
                        charset: None,
                        encoding: None,
                        size: 10,
                        filename: Some("image001.png".into()),
                        is_attachment: true,
                        disposition: Some("inline".into()),
                    }],
                    Some(1),
                    1_000_000,
                    |_, _| false,
                )
            })
            .unwrap();
        let page = fx.list(ListRequest::default());
        assert!(!page.items[0].has_attachments);
        let d = fx.email(m, false, 0, 100);
        assert_eq!(d.attachments.len(), 1);
        assert!(d.attachments[0].inline);
        let s = fx.db.read(|c| index_status(c, None)).unwrap();
        assert_eq!(s.attachments, AttachmentCounts::default());
    }

    #[test]
    fn index_status_counts_attachments() {
        let fx = fx();
        let m = fx.add("w", 200, fx.inbox, 1);
        add_attachments(&fx, m);
        let s = fx.db.read(|c| index_status(c, None)).unwrap();
        assert_eq!(
            s.attachments,
            AttachmentCounts {
                total: 1,
                ..Default::default()
            }
        );
    }

    fn account_of(fx: &Fx, folder: i64) -> i64 {
        fx.db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT account_id FROM folders WHERE id = ?1",
                    [folder],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    #[test]
    fn index_status_counts_only_visible_accounts() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        let a1 = fx.add("a1", 10, fx.inbox, 1);
        fx.add("a2", 20, fx.inbox, 2);
        let b1 = fx.add("b1", 30, fx.inbox2, 1);
        fx.db
            .write(|c| {
                messages::set_clean(c, b1, "x", None)?;
                queue::enqueue(c, "message", a1, STAGE_INDEX)?;
                queue::enqueue(c, "message", b1, STAGE_EMBED)
            })
            .unwrap();
        let status = |v: Option<&[i64]>| fx.db.read(|c| index_status(c, v)).unwrap();
        let a = status(Some(&[fx.acc]));
        assert_eq!(
            (a.messages, a.indexed, a.pending_index, a.pending_embed),
            (2, 0, 1, 0)
        );
        let other = status(Some(&[b]));
        assert_eq!(
            (
                other.messages,
                other.indexed,
                other.pending_index,
                other.pending_embed
            ),
            (1, 1, 0, 1)
        );
        let none = status(Some(&[]));
        assert_eq!((none.messages, none.pending_index), (0, 0));
        let all = status(None);
        assert_eq!((all.messages, all.indexed), (3, 1));
    }

    #[test]
    fn get_email_shows_only_visible_locations() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        let id = fx.add("m", 10, fx.inbox, 1);
        fx.db
            .write(|c| messages::upsert_location(c, id, fx.inbox2, 7, &["\\Flagged".into()], &[]))
            .unwrap();
        let get = |v: Option<&[i64]>| fx.db.read(|c| get_email(c, id, false, 0, 100, v)).unwrap();
        let all = get(None).unwrap();
        assert_eq!(all.folders.len(), 2);
        assert_eq!(all.flags, vec!["\\Flagged".to_string()]);
        let mine = get(Some(&[fx.acc])).unwrap();
        let folders: Vec<i64> = mine.folders.iter().map(|f| f.folder_id).collect();
        assert_eq!(folders, vec![fx.inbox]);
        assert!(mine.flags.is_empty(), "{:?}", mine.flags);
        assert_eq!(get(Some(&[b])).unwrap().folders.len(), 1);
        assert!(get(Some(&[])).is_none());
    }

    #[test]
    fn list_emails_skips_invisible_accounts() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        let a1 = fx.add("a1", 10, fx.inbox, 1);
        let a2 = fx.add("a2", 30, fx.inbox, 2);
        let b1 = fx.add("b1", 20, fx.inbox2, 1);
        let b2 = fx.add("b2", 40, fx.inbox2, 2);
        // in both accounts: read in a, unread in b
        let both = fx.add("both", 50, fx.inbox, 3);
        fx.exec(
            "UPDATE message_locations SET flags = '[\"\\\\Seen\"]' WHERE message_id = ?1",
            [both],
        );
        fx.db
            .write(|c| messages::upsert_location(c, both, fx.inbox2, 3, &[], &[]))
            .unwrap();
        let list = |visible: Option<Vec<i64>>, account_id: Option<i64>| {
            fx.list(ListRequest {
                visible_accounts: visible,
                account_id,
                ..Default::default()
            })
        };
        assert_eq!(item_ids(&list(None, None)), vec![both, b2, a2, b1, a1]);
        let only_a = list(Some(vec![fx.acc]), None);
        assert_eq!(item_ids(&only_a), vec![both, a2, a1]);
        // the unread state of the invisible location does not show
        assert!(!only_a.items[0].unread, "{only_a:?}");
        assert!(list(Some(vec![b]), None).items[0].unread);
        assert_eq!(item_ids(&list(Some(vec![b]), None)), vec![both, b2, b1]);
        assert!(list(Some(vec![]), None).items.is_empty());
        // an explicit account outside the set lists nothing
        assert!(list(Some(vec![fx.acc]), Some(b)).items.is_empty());
        assert_eq!(
            item_ids(&list(Some(vec![fx.acc, b]), Some(b))),
            vec![both, b2, b1]
        );
        // paging walks only the visible mails, each once
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let p = fx.list(ListRequest {
                visible_accounts: Some(vec![fx.acc]),
                limit: Some(1),
                cursor,
                ..Default::default()
            });
            seen.extend(item_ids(&p));
            cursor = p.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen, vec![both, a2, a1]);
    }

    /// Thread 7 with two messages in account a (Eva, Max) and one in account b (Bob).
    fn spanning_thread(fx: &Fx) -> (i64, i64, i64) {
        fx.exec(
            "INSERT INTO threads (id, subject_norm) VALUES (7, 'termin')",
            [],
        );
        let a1 = fx.add("t1", 10, fx.inbox, 1);
        let a2 = fx.add("t2", 30, fx.archive, 1);
        let b1 = fx.add("t3", 20, fx.inbox2, 1);
        for (id, name, addr) in [
            (a1, "Eva", "eva@example.com"),
            (a2, "Max", "max@example.com"),
            (b1, "Bob", "bob@example.org"),
        ] {
            fx.exec(
                "UPDATE messages SET thread_id = 7, from_name = ?1, from_addr = ?2 WHERE id = ?3",
                params![name, addr, id],
            );
        }
        (a1, a2, b1)
    }

    #[test]
    fn thread_spanning_two_accounts_shows_only_visible_messages() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        let (a1, a2, b1) = spanning_thread(&fx);
        let thread = |visible: Option<Vec<i64>>| {
            fx.db
                .read(|c| get_thread(c, 7, visible.as_deref()))
                .unwrap()
                .unwrap()
        };
        let ids = |t: &ThreadDetail| t.messages.iter().map(|m| m.message_id).collect::<Vec<_>>();
        let senders = |t: &ThreadDetail| {
            t.messages
                .iter()
                .filter_map(|m| m.from_addr.clone())
                .collect::<BTreeSet<_>>()
        };
        let all = thread(None);
        assert_eq!((all.total_messages, ids(&all)), (3, vec![a1, b1, a2]));
        let a = thread(Some(vec![fx.acc]));
        assert_eq!((a.total_messages, ids(&a)), (2, vec![a1, a2]));
        assert_eq!(
            senders(&a),
            BTreeSet::from(["eva@example.com".to_string(), "max@example.com".to_string()])
        );
        let only_b = thread(Some(vec![b]));
        assert_eq!((only_b.total_messages, ids(&only_b)), (1, vec![b1]));
        assert_eq!(
            senders(&only_b),
            BTreeSet::from(["bob@example.org".to_string()])
        );
        // a message in both accounts is visible under either
        fx.db
            .write(|c| messages::upsert_location(c, a2, fx.inbox2, 9, &[], &[]))
            .unwrap();
        let only_b = thread(Some(vec![b]));
        assert_eq!((only_b.total_messages, ids(&only_b)), (2, vec![b1, a2]));
    }

    #[test]
    fn thread_with_no_visible_message_is_none() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        fx.exec(
            "INSERT INTO threads (id, subject_norm) VALUES (8, 'nur a')",
            [],
        );
        let id = fx.add("only_a", 10, fx.inbox, 1);
        fx.exec("UPDATE messages SET thread_id = 8 WHERE id = ?1", [id]);
        let thread = |visible: Option<&[i64]>| fx.db.read(|c| get_thread(c, 8, visible)).unwrap();
        assert!(thread(None).is_some());
        assert!(thread(Some(&[fx.acc])).is_some());
        assert!(thread(Some(&[b])).is_none());
        assert!(thread(Some(&[])).is_none());
        // an unknown thread stays none with any set
        assert!(fx
            .db
            .read(|c| get_thread(c, 999, Some(&[fx.acc])))
            .unwrap()
            .is_none());
    }

    #[test]
    fn message_and_attachment_account_lookup() {
        let fx = fx();
        let b = account_of(&fx, fx.inbox2);
        let in_a = fx.add("in_a", 10, fx.inbox, 1);
        let in_b = fx.add("in_b", 20, fx.inbox2, 1);
        add_attachments(&fx, in_b);
        let att = fx.db.read(|c| attachments::for_message(c, in_b)).unwrap()[0].id;
        fx.db
            .read(|c| {
                assert_eq!(message_accounts(c, in_a)?, vec![fx.acc]);
                assert_eq!(message_account(c, in_a, None)?, Some(fx.acc));
                assert_eq!(message_account(c, in_b, None)?, Some(b));
                assert_eq!(message_account(c, in_b, Some(&[b]))?, Some(b));
                assert_eq!(message_account(c, in_b, Some(&[fx.acc]))?, None);
                assert_eq!(message_account(c, 999, None)?, None);
                assert!(message_accounts(c, 999)?.is_empty());
                assert_eq!(attachment_accounts(c, att)?, vec![b]);
                assert_eq!(attachment_account(c, att, None)?, Some(b));
                assert_eq!(attachment_account(c, att, Some(&[fx.acc]))?, None);
                assert_eq!(attachment_account(c, 999, None)?, None);
                assert_eq!(folder_account(c, fx.archive)?, Some(fx.acc));
                assert_eq!(folder_account(c, fx.inbox2)?, Some(b));
                assert_eq!(folder_account(c, 999)?, None);
                Ok(())
            })
            .unwrap();
        // a mail without any location belongs to no account
        let orphan = fx.add("orphan", 30, fx.inbox, 2);
        fx.exec(
            "DELETE FROM message_locations WHERE message_id = ?1",
            [orphan],
        );
        assert_eq!(
            fx.db.read(|c| message_account(c, orphan, None)).unwrap(),
            None
        );
        assert!(fx
            .db
            .read(|c| message_accounts(c, orphan))
            .unwrap()
            .is_empty());
    }

    /// A mail with an attachment in account a's archive (first) and account b's inbox (second),
    /// plus a third account.
    fn mail_in_two_mailboxes(fx: &Fx) -> (i64, i64, i64, i64) {
        let b = account_of(fx, fx.inbox2);
        let third = fx
            .db
            .write(|c| accounts::insert(c, &new_account("c@example.com"), 1))
            .unwrap();
        let m = fx.add("two", 10, fx.archive, 1);
        fx.db
            .write(|c| messages::upsert_location(c, m, fx.inbox2, 5, &[], &[]))
            .unwrap();
        add_attachments(fx, m);
        let att = fx.db.read(|c| attachments::for_message(c, m)).unwrap()[0].id;
        (m, att, b, third)
    }

    #[test]
    fn mail_in_two_mailboxes_is_visible_when_only_the_second_is_granted() {
        let fx = fx();
        let (m, att, b, _) = mail_in_two_mailboxes(&fx);
        fx.db
            .read(|c| {
                assert_eq!(message_accounts(c, m)?, vec![fx.acc, b]);
                assert_eq!(attachment_accounts(c, att)?, vec![fx.acc, b]);
                // the first visible account, not the first location's
                assert_eq!(message_account(c, m, Some(&[b]))?, Some(b));
                assert_eq!(attachment_account(c, att, Some(&[b]))?, Some(b));
                assert_eq!(message_account(c, m, None)?, Some(fx.acc));
                assert_eq!(message_account(c, m, Some(&[b, fx.acc]))?, Some(fx.acc));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn mail_in_two_mailboxes_is_not_found_when_neither_is_granted() {
        let fx = fx();
        let (m, att, _, third) = mail_in_two_mailboxes(&fx);
        fx.db
            .read(|c| {
                assert_eq!(message_account(c, m, Some(&[third]))?, None);
                assert_eq!(attachment_account(c, att, Some(&[third]))?, None);
                assert_eq!(message_account(c, m, Some(&[]))?, None);
                assert_eq!(attachment_account(c, att, Some(&[]))?, None);
                Ok(())
            })
            .unwrap();
    }
}
