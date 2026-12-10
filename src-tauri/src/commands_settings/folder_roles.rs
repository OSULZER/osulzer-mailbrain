//! The folder the user chooses for trash, archive, drafts, sent or junk.

use mailbrain_core::db::accounts;
use mailbrain_core::db::folders::{self, FolderRole, OVERRIDABLE_ROLES};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::{Db, Error};
use tauri::State;

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// Markers the write closure returns through `Error::Invalid`; mapped to codes below.
const FOLDER_GONE: &str = "folder gone";
const FOLDER_NOT_CHOOSABLE: &str = "folder not choosable";

/// Whether a folder with `folder_role` may serve as the folder for `role`: never INBOX; a
/// trash folder only as the trash, a junk folder only as the junk folder.
fn choosable(role: FolderRole, folder_role: Option<FolderRole>) -> bool {
    match folder_role {
        Some(FolderRole::Inbox) => false,
        Some(FolderRole::Trash) => role == FolderRole::Trash,
        Some(FolderRole::Junk) => role == FolderRole::Junk,
        _ => true,
    }
}

/// Sets the user's folder for a role (`None` returns to automatic detection).
fn apply_folder_role(
    db: &Db,
    account_id: i64,
    role: &str,
    folder_id: Option<i64>,
) -> Result<AccountSettings, UiMessage> {
    let role = role
        .parse::<FolderRole>()
        .ok()
        .filter(|r| OVERRIDABLE_ROLES.contains(r))
        .ok_or_else(|| UiMessage::new(Code::FolderRole))?;
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        let path = match folder_id {
            Some(id) => {
                let f = folders::get(tx, id)?
                    .filter(|f| f.account_id == account_id)
                    .ok_or_else(|| Error::Invalid(FOLDER_GONE.into()))?;
                if f.skip_sync || !choosable(role, f.role) {
                    return Err(Error::Invalid(FOLDER_NOT_CHOOSABLE.into()));
                }
                Some(f.path)
            }
            None => None,
        };
        folders::set_role_override(tx, account_id, role, path.as_deref())
    })
    .map_err(|e| match e {
        Error::Invalid(m) if m == FOLDER_GONE => UiMessage::new(Code::FolderGone),
        Error::Invalid(m) if m == FOLDER_NOT_CHOOSABLE => UiMessage::new(Code::FolderNotChoosable),
        other => user_error(&other),
    })?;
    account_settings(db, account_id)
}

/// Chooses the folder for trash, archive, drafts, sent or junk; `folder_id` `None` returns to
/// automatic detection.
#[tauri::command]
pub async fn set_folder_role(
    account_id: i64,
    role: String,
    folder_id: Option<i64>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_folder_role(&db, account_id, &role, folder_id)).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::test_support::*;
    use super::super::{FolderRoleSetting, FolderRoleSource};
    use super::*;

    /// INBOX, a server Sent, a name Archive, a trash, a junk folder and a plain one.
    fn folders_fixture(db: &Db, id: i64) -> [i64; 6] {
        db.write(|tx| {
            Ok([
                folders::upsert(tx, id, "INBOX", Some(FolderRole::Inbox))?,
                folders::upsert(tx, id, "INBOX.Sent", Some(FolderRole::Sent))?,
                folders::upsert_detected(tx, id, "INBOX.Archiv", Some(FolderRole::Archive), true)?,
                folders::upsert_detected(tx, id, "Trash", Some(FolderRole::Trash), true)?,
                folders::upsert_detected(tx, id, "INBOX.Spam", Some(FolderRole::Junk), true)?,
                folders::upsert(tx, id, "INBOX.Projekte", None)?,
            ])
        })
        .unwrap()
    }

    fn role_row(s: &AccountSettings, role: FolderRole) -> FolderRoleSetting {
        s.folder_roles
            .iter()
            .find(|r| r.role == role)
            .cloned()
            .unwrap()
    }

    #[test]
    fn skipped_folders_are_neither_listed_nor_choosable() {
        let (db, id) = setup();
        let [_, _, _, _, _, _] = folders_fixture(&db, id);
        let flagged = db
            .write(|tx| folders::upsert_full(tx, id, "[Gmail]/Markiert", None, false, true))
            .unwrap();
        let s = account_settings(&db, id).unwrap();
        assert!(s.folders.iter().all(|f| f.path != "[Gmail]/Markiert"));
        assert_eq!(s.folders.len(), 5);
        assert_eq!(
            apply_folder_role(&db, id, "archive", Some(flagged)).unwrap_err(),
            UiMessage::new(Code::FolderNotChoosable)
        );
    }

    #[test]
    fn settings_show_folder_roles_and_choosable_folders() {
        let (db, id) = setup();
        let s = account_settings(&db, id).unwrap();
        assert!(s.folders.is_empty());
        let roles: Vec<_> = s.folder_roles.iter().map(|r| (r.role, r.source)).collect();
        assert_eq!(
            roles,
            [
                (FolderRole::Trash, FolderRoleSource::None),
                (FolderRole::Archive, FolderRoleSource::None),
                (FolderRole::Drafts, FolderRoleSource::None),
                (FolderRole::Sent, FolderRoleSource::None),
                (FolderRole::Junk, FolderRoleSource::None),
            ]
        );

        let [_, sent, archive, trash, junk, _] = folders_fixture(&db, id);
        let s = account_settings(&db, id).unwrap();
        // No INBOX.
        let paths: Vec<_> = s.folders.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "INBOX.Archiv",
                "INBOX.Projekte",
                "INBOX.Sent",
                "INBOX.Spam",
                "Trash"
            ]
        );
        assert_eq!(
            role_row(&s, FolderRole::Sent),
            FolderRoleSetting {
                role: FolderRole::Sent,
                folder_id: Some(sent),
                folder_path: Some("INBOX.Sent".into()),
                source: FolderRoleSource::Server,
            }
        );
        assert_eq!(
            role_row(&s, FolderRole::Archive).source,
            FolderRoleSource::Name
        );
        assert_eq!(role_row(&s, FolderRole::Archive).folder_id, Some(archive));
        assert_eq!(role_row(&s, FolderRole::Trash).folder_id, Some(trash));
        assert_eq!(role_row(&s, FolderRole::Drafts).folder_id, None);
        assert_eq!(role_row(&s, FolderRole::Junk).folder_id, Some(junk));
        assert_eq!(
            role_row(&s, FolderRole::Junk).source,
            FolderRoleSource::Name
        );
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["folder_roles"][0]["role"], json!("trash"));
        assert_eq!(json["folder_roles"][0]["source"], json!("name"));
        assert_eq!(json["folder_roles"][2]["source"], json!("none"));
    }

    #[test]
    fn set_folder_role_overrides_clears_and_validates() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        let [inbox, sent, _, trash, junk, projekte] = folders_fixture(&db, id);
        let foreign = db
            .write(|tx| folders::upsert(tx, other, "Fremd", None))
            .unwrap();

        let s = apply_folder_role(&db, id, "drafts", Some(projekte)).unwrap();
        let row = role_row(&s, FolderRole::Drafts);
        assert_eq!(
            (row.folder_id, row.source),
            (Some(projekte), FolderRoleSource::Override)
        );
        let s = apply_folder_role(&db, id, "sent", Some(projekte)).unwrap();
        assert_eq!(
            role_row(&s, FolderRole::Sent).source,
            FolderRoleSource::Override
        );
        let s = apply_folder_role(&db, id, "sent", None).unwrap();
        assert_eq!(
            role_row(&s, FolderRole::Sent),
            FolderRoleSetting {
                role: FolderRole::Sent,
                folder_id: Some(sent),
                folder_path: Some("INBOX.Sent".into()),
                source: FolderRoleSource::Server,
            }
        );
        // The trash folder is fine as trash, a junk folder as junk.
        apply_folder_role(&db, id, "trash", Some(trash)).unwrap();
        let s = apply_folder_role(&db, id, "junk", Some(junk)).unwrap();
        assert_eq!(
            role_row(&s, FolderRole::Junk).source,
            FolderRoleSource::Override
        );
        let s = apply_folder_role(&db, id, "junk", Some(projekte)).unwrap();
        assert_eq!(role_row(&s, FolderRole::Junk).folder_id, Some(projekte));

        let refused = UiMessage::new(Code::FolderNotChoosable);
        for (role, folder) in [
            ("archive", inbox),
            ("trash", junk),
            ("archive", trash),
            ("sent", trash),
            ("sent", junk),
            ("junk", inbox),
            ("junk", trash),
        ] {
            assert_eq!(
                apply_folder_role(&db, id, role, Some(folder)).unwrap_err(),
                refused,
                "{role} {folder}"
            );
        }
        for folder in [foreign, 9999] {
            assert_eq!(
                apply_folder_role(&db, id, "archive", Some(folder)).unwrap_err(),
                UiMessage::new(Code::FolderGone)
            );
        }
        for role in ["inbox", "x", ""] {
            assert_eq!(
                apply_folder_role(&db, id, role, Some(projekte)).unwrap_err(),
                UiMessage::new(Code::FolderRole),
                "{role}"
            );
        }
        assert_eq!(
            apply_folder_role(&db, 999, "archive", None).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        // Nothing of the refused calls was stored.
        let s = account_settings(&db, id).unwrap();
        assert_eq!(
            role_row(&s, FolderRole::Archive).source,
            FolderRoleSource::Name
        );
    }
}
