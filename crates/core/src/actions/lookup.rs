//! Database reads and small location writes for the action service.

use rusqlite::{params, Connection, OptionalExtension};

use crate::access::Grants;
use crate::db::folders::{self, Folder, FolderRole};
use crate::mail::model::{Address, PartInfo};
use crate::{Error, Result};

/// One location of a message, with what an action on it needs.
#[derive(Debug, Clone)]
pub(crate) struct Location {
    pub folder_id: i64,
    pub path: String,
    pub uidvalidity: Option<u32>,
    pub role: Option<FolderRole>,
    pub account_id: i64,
    pub uid: u32,
    pub flags: Vec<String>,
    pub text_parts: Vec<PartInfo>,
}

fn json<T: serde::de::DeserializeOwned>(s: &str, what: &str) -> Result<T> {
    serde_json::from_str(s).map_err(|e| Error::Invalid(format!("{what}: {e}")))
}

/// All locations of the message, lowest location id first.
pub(crate) fn locations(c: &Connection, message_id: i64) -> Result<Vec<Location>> {
    let mut st = c.prepare(
        "SELECT l.folder_id, f.path, f.uidvalidity, f.role, f.account_id, l.uid, l.flags,
                l.text_parts
         FROM message_locations l JOIN folders f ON f.id = l.folder_id
         WHERE l.message_id = ?1 ORDER BY l.id",
    )?;
    let rows = st.query_map([message_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<u32>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, u32>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (folder_id, path, uidvalidity, role, account_id, uid, flags, parts) = row?;
        out.push(Location {
            folder_id,
            path,
            uidvalidity,
            role: role.as_deref().map(str::parse).transpose()?,
            account_id,
            uid,
            flags: json(&flags, "flags")?,
            text_parts: json(&parts, "text_parts")?,
        });
    }
    Ok(out)
}

/// The location an action acts on: the one in `folder_id` if given, else the one in an
/// inbox-role folder, else the lowest location id; only of `account` if given.
pub(crate) fn pick(
    locs: Vec<Location>,
    folder_id: Option<i64>,
    account: Option<i64>,
) -> Option<Location> {
    let mut locs: Vec<Location> = locs
        .into_iter()
        .filter(|l| account.is_none_or(|a| l.account_id == a))
        .collect();
    let i = match folder_id {
        Some(f) => locs.iter().position(|l| l.folder_id == f)?,
        None => locs
            .iter()
            .position(|l| l.role == Some(FolderRole::Inbox))
            .or((!locs.is_empty()).then_some(0))?,
    };
    Some(locs.swap_remove(i))
}

/// Why a caller may not act on a message or account: it does not see it (`Missing`, answered
/// exactly like an unknown id) or sees it with a lower level than the action needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Denied {
    Missing,
    Level { have: u8 },
}

/// Level 0 is `Missing`; a level below `needed` is `Level`.
pub(crate) fn require(
    grants: &Grants,
    account_id: i64,
    needed: u8,
) -> std::result::Result<(), Denied> {
    match grants.level(account_id) {
        0 => Err(Denied::Missing),
        have if have < needed => Err(Denied::Level { have }),
        _ => Ok(()),
    }
}

/// Like `pick`, but only among locations in accounts where `grants` give at least `needed`
/// (a message can live in several mailboxes). With none, the highest level among the visible
/// accounts is `Level`; no visible account at all is `Missing`.
pub(crate) fn pick_granted(
    locs: Vec<Location>,
    folder_id: Option<i64>,
    account: Option<i64>,
    needed: u8,
    grants: &Grants,
) -> std::result::Result<Location, Denied> {
    let locs: Vec<Location> = locs
        .into_iter()
        .filter(|l| folder_id.is_none_or(|f| l.folder_id == f))
        .filter(|l| account.is_none_or(|a| l.account_id == a))
        .collect();
    let best = locs.iter().map(|l| grants.level(l.account_id)).max();
    let allowed: Vec<Location> = locs
        .into_iter()
        .filter(|l| grants.level(l.account_id) >= needed)
        .collect();
    match (pick(allowed, None, None), best) {
        (Some(l), _) => Ok(l),
        (None, Some(have)) if have >= 1 => Err(Denied::Level { have }),
        (None, _) => Err(Denied::Missing),
    }
}

/// The account's folder used for this role: the user's choice, else the server's
/// special-use flag, else the name match (see `folders::role_folder`).
pub(crate) fn role_folder(
    c: &Connection,
    account_id: i64,
    role: FolderRole,
) -> Result<Option<Folder>> {
    Ok(folders::role_folder(c, account_id, role)?.map(|(f, _)| f))
}

/// The folder if it exists and belongs to the account.
pub(crate) fn own_folder(c: &Connection, account_id: i64, id: i64) -> Result<Option<Folder>> {
    Ok(folders::get(c, id)?.filter(|f| f.account_id == account_id))
}

/// The account is on Gmail (capability or host, as the sync decides it).
pub(crate) fn is_gmail(caps_gmail: bool, imap_host: &str) -> bool {
    caps_gmail || crate::sync::imap_source::is_gmail_host(imap_host)
}

/// After a confirmed move from `from` to `to`, the mail is still in `from`: Gmail keeps every
/// mail in "All Mail" (its server-announced archive) unless it goes to the trash or spam, so
/// a move out of All Mail only adds a label. Everywhere else the source location is gone.
pub(crate) fn source_stays(gmail: bool, from: &Folder, to: &Folder) -> bool {
    gmail
        && from.role == Some(FolderRole::Archive)
        && !from.role_by_name
        && !matches!(to.role, Some(FolderRole::Trash | FolderRole::Junk))
}

/// What a reply needs from the original mail.
#[derive(Debug, Clone)]
pub(crate) struct Original {
    pub message_id_header: Option<String>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: Option<String>,
    pub date: Option<i64>,
    pub body_text: Option<String>,
    /// The original's `In-Reply-To` as stored (`mail::refs::stored_ids`); `None` when unknown.
    pub in_reply_to_header: Option<String>,
    /// The original's `References` as stored (`mail::refs::stored_ids`); `None` when unknown.
    pub references_header: Option<String>,
}

pub(crate) fn original(c: &Connection, message_id: i64) -> Result<Option<Original>> {
    let row = c
        .query_row(
            "SELECT message_id_header, from_addr, from_name, to_json, cc_json, subject, date,
                    body_text, in_reply_to_header, references_header
             FROM messages WHERE id = ?1",
            [message_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(header, from_addr, from_name, to, cc, subject, date, body, irt, refs)| {
            Ok(Original {
                message_id_header: header,
                from: from_addr.map(|addr| Address {
                    name: from_name,
                    addr,
                }),
                to: json(&to, "to")?,
                cc: json(&cc, "cc")?,
                subject,
                date,
                body_text: body,
                in_reply_to_header: irt,
                references_header: refs,
            })
        },
    )
    .transpose()
}

pub(crate) fn message_id_header(c: &Connection, message_id: i64) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT message_id_header FROM messages WHERE id = ?1",
        [message_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten())
}

/// A stored location row.
#[derive(Debug, Clone)]
pub(crate) struct StoredLocation {
    pub message_id: i64,
    pub flags: Vec<String>,
    pub text_parts: Vec<PartInfo>,
}

/// The location at the folder's UID, if one is stored.
pub(crate) fn location_at(
    c: &Connection,
    folder_id: i64,
    uid: u32,
) -> Result<Option<StoredLocation>> {
    let row = c
        .query_row(
            "SELECT message_id, flags, text_parts FROM message_locations
             WHERE folder_id = ?1 AND uid = ?2",
            params![folder_id, uid],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    row.map(|(message_id, flags, parts)| {
        Ok(StoredLocation {
            message_id,
            flags: json(&flags, "flags")?,
            text_parts: json(&parts, "text_parts")?,
        })
    })
    .transpose()
}

pub(crate) fn delete_location(c: &Connection, folder_id: i64, uid: u32) -> Result<()> {
    c.execute(
        "DELETE FROM message_locations WHERE folder_id = ?1 AND uid = ?2",
        params![folder_id, uid],
    )?;
    Ok(())
}

/// `flags` without `remove`, plus `add` (appended when missing).
pub(crate) fn apply_flags(flags: &[String], add: &[&str], remove: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = flags
        .iter()
        .filter(|f| !remove.contains(&f.as_str()))
        .cloned()
        .collect();
    for a in add {
        if !out.iter().any(|f| f == a) {
            out.push(a.to_string());
        }
    }
    out
}

/// UIDs stored for the message in the folder.
pub(crate) fn uids_of(c: &Connection, message_id: i64, folder_id: i64) -> Result<Vec<u32>> {
    let mut st = c.prepare(
        "SELECT uid FROM message_locations WHERE message_id = ?1 AND folder_id = ?2 ORDER BY uid",
    )?;
    let rows = st.query_map(params![message_id, folder_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
