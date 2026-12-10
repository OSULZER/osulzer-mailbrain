//! IMAP folders and their sync state.

use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
}

impl FolderRole {
    pub fn as_str(self) -> &'static str {
        match self {
            FolderRole::Inbox => "inbox",
            FolderRole::Sent => "sent",
            FolderRole::Drafts => "drafts",
            FolderRole::Trash => "trash",
            FolderRole::Junk => "junk",
            FolderRole::Archive => "archive",
        }
    }
}

impl std::str::FromStr for FolderRole {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "inbox" => Ok(FolderRole::Inbox),
            "sent" => Ok(FolderRole::Sent),
            "drafts" => Ok(FolderRole::Drafts),
            "trash" => Ok(FolderRole::Trash),
            "junk" => Ok(FolderRole::Junk),
            "archive" => Ok(FolderRole::Archive),
            other => Err(Error::Invalid(format!("folder role: {other}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    pub path: String,
    pub role: Option<FolderRole>,
    pub uidvalidity: Option<u32>,
    pub highestmodseq: Option<u64>,
    pub total: u32,
    /// UIDNEXT up to which new mails are stored (of the current UIDVALIDITY).
    pub synced_uidnext: Option<u32>,
    /// The walk below the lowest local UID is complete (for the current UIDVALIDITY).
    pub backfill_done: bool,
    /// `role` was derived from the folder name, not announced by the server.
    pub role_by_name: bool,
    /// The sync stores no mails of this folder (Gmail's virtual views): its mails are all
    /// in other folders too.
    pub skip_sync: bool,
}

/// Where the folder used for a role comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleSource {
    /// The user chose it in the settings.
    Override,
    /// A special-use flag of the server.
    Server,
    /// Derived from the folder name.
    Name,
}

/// The roles the user can assign a folder to.
pub const OVERRIDABLE_ROLES: [FolderRole; 5] = [
    FolderRole::Trash,
    FolderRole::Archive,
    FolderRole::Drafts,
    FolderRole::Sent,
    FolderRole::Junk,
];

/// Whether the sync stores the mails of a folder with this role: not for junk and trash
/// (their rows exist, with UIDVALIDITY and mail count, but no locations).
pub fn syncs_mails(role: Option<FolderRole>) -> bool {
    !matches!(role, Some(FolderRole::Junk | FolderRole::Trash))
}

/// Whether the sync stores the mails of this folder: its role allows it and it is not
/// skipped.
pub fn folder_syncs_mails(f: &Folder) -> bool {
    syncs_mails(f.role) && !f.skip_sync
}

const COLUMNS: &str = "id, account_id, path, role, uidvalidity, highestmodseq, total, \
                       synced_uidnext, backfill_done, role_by_name, skip_sync";

fn from_row(r: &Row) -> Result<Folder> {
    let role: Option<String> = r.get(3)?;
    let modseq: Option<i64> = r.get(5)?;
    Ok(Folder {
        id: r.get(0)?,
        account_id: r.get(1)?,
        path: r.get(2)?,
        role: role.as_deref().map(FolderRole::from_str).transpose()?,
        uidvalidity: r.get(4)?,
        highestmodseq: modseq.map(|m| m as u64),
        total: r.get(6)?,
        synced_uidnext: r.get(7)?,
        backfill_done: r.get(8)?,
        role_by_name: r.get(9)?,
        skip_sync: r.get(10)?,
    })
}

/// Inserts the folder or updates its role (as announced by the server); stored sync state
/// is kept.
pub fn upsert(
    c: &Connection,
    account_id: i64,
    path: &str,
    role: Option<FolderRole>,
) -> Result<i64> {
    upsert_detected(c, account_id, path, role, false)
}

/// Like `upsert`; `by_name` records that the role was derived from the folder name.
pub fn upsert_detected(
    c: &Connection,
    account_id: i64,
    path: &str,
    role: Option<FolderRole>,
    by_name: bool,
) -> Result<i64> {
    upsert_full(c, account_id, path, role, by_name, false)
}

/// Like `upsert_detected`; `skip_sync` marks a folder whose mails are not stored.
pub fn upsert_full(
    c: &Connection,
    account_id: i64,
    path: &str,
    role: Option<FolderRole>,
    by_name: bool,
    skip_sync: bool,
) -> Result<i64> {
    let id = c.query_row(
        "INSERT INTO folders (account_id, path, role, role_by_name, skip_sync)
           VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (account_id, path)
           DO UPDATE SET role = excluded.role, role_by_name = excluded.role_by_name,
                         skip_sync = excluded.skip_sync
         RETURNING id",
        params![
            account_id,
            path,
            role.map(FolderRole::as_str),
            by_name && role.is_some(),
            skip_sync
        ],
        |r| r.get(0),
    )?;
    Ok(id)
}

/// Sets (`Some(path)`) or clears (`None`) the user's folder for a role. Only the roles in
/// `OVERRIDABLE_ROLES` can be set.
pub fn set_role_override(
    c: &Connection,
    account_id: i64,
    role: FolderRole,
    path: Option<&str>,
) -> Result<()> {
    if !OVERRIDABLE_ROLES.contains(&role) {
        return Err(Error::Invalid(format!(
            "folder role {} cannot be chosen",
            role.as_str()
        )));
    }
    match path {
        Some(p) => c.execute(
            "INSERT INTO folder_role_overrides (account_id, role, folder_path) VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id, role) DO UPDATE SET folder_path = excluded.folder_path",
            params![account_id, role.as_str(), p],
        )?,
        None => c.execute(
            "DELETE FROM folder_role_overrides WHERE account_id = ?1 AND role = ?2",
            params![account_id, role.as_str()],
        )?,
    };
    Ok(())
}

/// The path the user chose for the role, if any (the folder may no longer exist).
pub fn role_override(c: &Connection, account_id: i64, role: FolderRole) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT folder_path FROM folder_role_overrides WHERE account_id = ?1 AND role = ?2",
        params![account_id, role.as_str()],
        |r| r.get(0),
    )
    .optional()?)
}

/// The account's folder used for a role: the user's choice if that folder still exists,
/// else the folder the server flagged, else the one found by name (the first by path if
/// several carry the role).
pub fn role_folder(
    c: &Connection,
    account_id: i64,
    role: FolderRole,
) -> Result<Option<(Folder, RoleSource)>> {
    let all = list(c, account_id)?;
    if let Some(path) = role_override(c, account_id, role)? {
        if let Some(f) = all.iter().find(|f| f.path == path) {
            return Ok(Some((f.clone(), RoleSource::Override)));
        }
    }
    let with_role = |by_name: bool| {
        all.iter()
            .find(|f| f.role == Some(role) && f.role_by_name == by_name)
            .cloned()
    };
    Ok(with_role(false)
        .map(|f| (f, RoleSource::Server))
        .or_else(|| with_role(true).map(|f| (f, RoleSource::Name))))
}

pub fn list(c: &Connection, account_id: i64) -> Result<Vec<Folder>> {
    let sql = format!("SELECT {COLUMNS} FROM folders WHERE account_id = ?1 ORDER BY path");
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map([account_id], |r| Ok(from_row(r)))?;
    rows.map(|r| r?).collect()
}

/// The folder, or `None` if it was deleted meanwhile.
pub fn get(c: &Connection, id: i64) -> Result<Option<Folder>> {
    let sql = format!("SELECT {COLUMNS} FROM folders WHERE id = ?1");
    c.query_row(&sql, [id], |r| Ok(from_row(r)))
        .optional()?
        .transpose()
}

/// Stored UIDVALIDITY; `None` if unknown or the folder is gone.
pub fn uidvalidity(c: &Connection, id: i64) -> Result<Option<u32>> {
    Ok(
        c.query_row("SELECT uidvalidity FROM folders WHERE id = ?1", [id], |r| {
            r.get::<_, Option<u32>>(0)
        })
        .optional()?
        .flatten(),
    )
}

/// Records the UIDNEXT up to which new mails are stored. No-op for a deleted folder.
pub fn set_synced_uidnext(c: &Connection, id: i64, uidnext: u32) -> Result<()> {
    c.execute(
        "UPDATE folders SET synced_uidnext = ?1 WHERE id = ?2",
        params![uidnext, id],
    )?;
    Ok(())
}

/// Marks the older range as complete. No-op for a deleted folder.
pub fn set_backfill_done(c: &Connection, id: i64) -> Result<()> {
    c.execute("UPDATE folders SET backfill_done = 1 WHERE id = ?1", [id])?;
    Ok(())
}

pub fn set_state(
    c: &Connection,
    id: i64,
    uidvalidity: u32,
    highestmodseq: Option<u64>,
    total: u32,
) -> Result<()> {
    let n = c.execute(
        "UPDATE folders SET uidvalidity = ?1, highestmodseq = ?2, total = ?3 WHERE id = ?4",
        params![uidvalidity, highestmodseq.map(|m| m as i64), total, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Records the HIGHESTMODSEQ whose flag reconcile finished (`None`: a reconcile is due).
/// No-op for a deleted folder.
pub fn set_highestmodseq(c: &Connection, id: i64, v: Option<u64>) -> Result<()> {
    c.execute(
        "UPDATE folders SET highestmodseq = ?1 WHERE id = ?2",
        params![v.map(|m| m as i64), id],
    )?;
    Ok(())
}

/// Deletes the account's folders whose path is not in `keep_paths`
/// (their locations cascade). Returns the number of deleted folders.
pub fn delete_missing(c: &Connection, account_id: i64, keep_paths: &[String]) -> Result<usize> {
    let mut deleted = 0;
    for f in list(c, account_id)? {
        if !keep_paths.contains(&f.path) {
            deleted += c.execute("DELETE FROM folders WHERE id = ?1", [f.id])?;
        }
    }
    Ok(deleted)
}

pub fn clear_locations(c: &Connection, folder_id: i64) -> Result<()> {
    c.execute(
        "DELETE FROM message_locations WHERE folder_id = ?1",
        [folder_id],
    )?;
    Ok(())
}

/// UIDVALIDITY changed: the stored UIDs and both sync markers are meaningless now.
/// Call inside the transaction that stores the new UIDVALIDITY.
pub fn reset_for_new_uidvalidity(c: &Connection, folder_id: i64) -> Result<()> {
    clear_locations(c, folder_id)?;
    c.execute(
        "UPDATE folders SET synced_uidnext = NULL, backfill_done = 0, structure_from = NULL,
                            highestmodseq = NULL
         WHERE id = ?1",
        [folder_id],
    )?;
    Ok(())
}

/// Next local UID whose structure (attachment parts) is still missing; `None` = nothing to do.
pub fn structure_from(c: &Connection, folder_id: i64) -> Result<Option<u32>> {
    Ok(c.query_row(
        "SELECT structure_from FROM folders WHERE id = ?1",
        [folder_id],
        |r| r.get(0),
    )
    .optional()?
    .flatten())
}

/// No-op for a deleted folder.
pub fn set_structure_from(c: &Connection, folder_id: i64, from: Option<u32>) -> Result<()> {
    c.execute(
        "UPDATE folders SET structure_from = ?2 WHERE id = ?1",
        params![folder_id, from],
    )?;
    Ok(())
}

pub fn max_uid(c: &Connection, folder_id: i64) -> Result<Option<u32>> {
    Ok(c.query_row(
        "SELECT MAX(uid) FROM message_locations WHERE folder_id = ?1",
        [folder_id],
        |r| r.get(0),
    )?)
}

/// Lowest local UID `>= from`.
pub fn next_uid_from(c: &Connection, folder_id: i64, from: u32) -> Result<Option<u32>> {
    Ok(c.query_row(
        "SELECT MIN(uid) FROM message_locations WHERE folder_id = ?1 AND uid >= ?2",
        params![folder_id, from],
        |r| r.get(0),
    )?)
}

pub fn min_uid(c: &Connection, folder_id: i64) -> Result<Option<u32>> {
    Ok(c.query_row(
        "SELECT MIN(uid) FROM message_locations WHERE folder_id = ?1",
        [folder_id],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::accounts;
    use crate::db::testutil::{add_msg, new_account};
    use crate::Db;

    fn setup() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let a = db
            .read(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        (db, a)
    }

    #[test]
    fn upsert_is_idempotent_and_updates_role() {
        let (db, a) = setup();
        let id1 = db.read(|c| upsert(c, a, "INBOX", None)).unwrap();
        let id2 = db
            .read(|c| upsert(c, a, "INBOX", Some(FolderRole::Inbox)))
            .unwrap();
        assert_eq!(id1, id2);
        let l = db.read(|c| list(c, a)).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].role, Some(FolderRole::Inbox));
        assert_eq!(l[0].uidvalidity, None);
        db.read(|c| set_state(c, id1, 42, Some(7), 3)).unwrap();
        let l = db.read(|c| list(c, a)).unwrap();
        assert_eq!(
            (l[0].uidvalidity, l[0].highestmodseq, l[0].total),
            (Some(42), Some(7), 3)
        );
        // a later upsert keeps the stored sync state
        db.read(|c| upsert(c, a, "INBOX", Some(FolderRole::Inbox)))
            .unwrap();
        assert_eq!(db.read(|c| list(c, a)).unwrap()[0].uidvalidity, Some(42));
    }

    #[test]
    fn markers_are_stored_reset_and_ignored_for_deleted_folders() {
        let (db, a) = setup();
        db.write(|c| {
            let f = upsert(c, a, "INBOX", None)?;
            let fresh = get(c, f)?.unwrap();
            assert_eq!((fresh.synced_uidnext, fresh.backfill_done), (None, false));
            set_synced_uidnext(c, f, 51)?;
            set_backfill_done(c, f)?;
            let set = get(c, f)?.unwrap();
            assert_eq!((set.synced_uidnext, set.backfill_done), (Some(51), true));
            add_msg(c, "k1", 1, f, 3);
            assert_eq!(structure_from(c, f)?, None); // new folders have nothing to backfill
            set_structure_from(c, f, Some(9))?;
            assert_eq!(structure_from(c, f)?, Some(9));
            set_highestmodseq(c, f, Some(7))?;
            assert_eq!(get(c, f)?.unwrap().highestmodseq, Some(7));
            reset_for_new_uidvalidity(c, f)?;
            assert_eq!(structure_from(c, f)?, None);
            let reset = get(c, f)?.unwrap();
            assert_eq!((reset.synced_uidnext, reset.backfill_done), (None, false));
            assert_eq!(reset.highestmodseq, None);
            assert_eq!(max_uid(c, f)?, None);
            // A late write for a deleted folder changes nothing and creates nothing.
            delete_missing(c, a, &[])?;
            set_synced_uidnext(c, f, 99)?;
            set_backfill_done(c, f)?;
            set_highestmodseq(c, f, Some(8))?;
            assert!(get(c, f)?.is_none());
            assert_eq!(uidvalidity(c, f)?, None);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM folders", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn delete_missing_cascades_locations() {
        let (db, a) = setup();
        db.write(|c| {
            let keep = upsert(c, a, "INBOX", None)?;
            let gone = upsert(c, a, "Old", None)?;
            add_msg(c, "k1", 1, keep, 1);
            add_msg(c, "k2", 2, gone, 1);
            let n = delete_missing(c, a, &["INBOX".to_string()])?;
            assert_eq!(n, 1);
            let l = list(c, a)?;
            assert_eq!(l.len(), 1);
            assert_eq!(l[0].path, "INBOX");
            let locs: i64 =
                c.query_row("SELECT COUNT(*) FROM message_locations", [], |r| r.get(0))?;
            assert_eq!(locs, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn role_folder_prefers_override_then_server_then_name() {
        let (db, a) = setup();
        db.write(|c| {
            assert!(role_folder(c, a, FolderRole::Archive)?.is_none());
            let by_name = upsert_detected(c, a, "INBOX.Archiv", Some(FolderRole::Archive), true)?;
            let (f, src) = role_folder(c, a, FolderRole::Archive)?.unwrap();
            assert_eq!(
                (f.id, src, f.role_by_name),
                (by_name, RoleSource::Name, true)
            );

            let sent = upsert(c, a, "INBOX.Sent", Some(FolderRole::Sent))?;
            let (f, src) = role_folder(c, a, FolderRole::Sent)?.unwrap();
            assert_eq!((f.id, src), (sent, RoleSource::Server));

            // The override beats the server role.
            let mine = upsert(c, a, "INBOX.Gesendet-alt", None)?;
            set_role_override(c, a, FolderRole::Sent, Some("INBOX.Gesendet-alt"))?;
            assert_eq!(
                role_override(c, a, FolderRole::Sent)?.as_deref(),
                Some("INBOX.Gesendet-alt")
            );
            let (f, src) = role_folder(c, a, FolderRole::Sent)?.unwrap();
            assert_eq!((f.id, src), (mine, RoleSource::Override));

            // Replacing and clearing.
            set_role_override(c, a, FolderRole::Sent, Some("INBOX.Sent"))?;
            assert_eq!(role_folder(c, a, FolderRole::Sent)?.unwrap().0.id, sent);
            set_role_override(c, a, FolderRole::Sent, None)?;
            assert_eq!(role_override(c, a, FolderRole::Sent)?, None);
            assert_eq!(
                role_folder(c, a, FolderRole::Sent)?.unwrap().1,
                RoleSource::Server
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn override_to_a_deleted_folder_is_ignored_and_survives() {
        let (db, a) = setup();
        db.write(|c| {
            upsert(c, a, "INBOX", Some(FolderRole::Inbox))?;
            upsert(c, a, "Alt", None)?;
            set_role_override(c, a, FolderRole::Trash, Some("Alt"))?;
            delete_missing(c, a, &["INBOX".to_string()])?;
            assert!(role_folder(c, a, FolderRole::Trash)?.is_none());
            // The choice is kept and applies again once the folder is back.
            assert_eq!(
                role_override(c, a, FolderRole::Trash)?.as_deref(),
                Some("Alt")
            );
            let back = upsert(c, a, "Alt", None)?;
            assert_eq!(
                role_folder(c, a, FolderRole::Trash)?.unwrap(),
                (get(c, back)?.unwrap(), RoleSource::Override)
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn skipped_folders_do_not_sync_and_the_flag_is_updated_by_upsert() {
        let (db, a) = setup();
        db.write(|c| {
            let id = upsert_full(c, a, "[Gmail]/Markiert", None, false, true)?;
            let f = get(c, id)?.unwrap();
            assert!(f.skip_sync && !folder_syncs_mails(&f));
            // plain upsert paths do not set it; a later full upsert clears it again
            let same = upsert_full(c, a, "[Gmail]/Markiert", None, false, false)?;
            assert_eq!(same, id);
            let f = get(c, id)?.unwrap();
            assert!(!f.skip_sync && folder_syncs_mails(&f));
            let junk = upsert(c, a, "Spam", Some(FolderRole::Junk))?;
            assert!(!folder_syncs_mails(&get(c, junk)?.unwrap()));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn only_five_roles_can_be_overridden() {
        let (db, a) = setup();
        db.write(|c| {
            assert_eq!(OVERRIDABLE_ROLES.len(), 5);
            set_role_override(c, a, FolderRole::Junk, Some("Spam"))?;
            assert_eq!(
                role_override(c, a, FolderRole::Junk)?.as_deref(),
                Some("Spam")
            );
            assert!(matches!(
                set_role_override(c, a, FolderRole::Inbox, Some("X")),
                Err(Error::Invalid(_))
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn max_and_min_uid() {
        let (db, a) = setup();
        db.write(|c| {
            let f = upsert(c, a, "INBOX", None)?;
            assert_eq!((max_uid(c, f)?, min_uid(c, f)?), (None, None));
            add_msg(c, "k3", 1, f, 3);
            add_msg(c, "k7", 1, f, 7);
            add_msg(c, "k5", 1, f, 5);
            assert_eq!((max_uid(c, f)?, min_uid(c, f)?), (Some(7), Some(3)));
            assert_eq!(next_uid_from(c, f, 4)?, Some(5));
            assert_eq!(next_uid_from(c, f, 5)?, Some(5));
            assert_eq!(next_uid_from(c, f, 8)?, None);
            clear_locations(c, f)?;
            assert_eq!(max_uid(c, f)?, None);
            Ok(())
        })
        .unwrap();
    }
}
