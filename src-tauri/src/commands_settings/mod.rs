//! Settings and undo commands, one module per topic: `account` (permission level, sender
//! name, processed marks), `smtp`, `signatures`, `signature_import` (Thunderbird and Outlook),
//! `recipients`, `folder_roles`, `instructions`, `language`, `attachment_settings` and `undo`. Errors are
//! `UiMessage`s (a code plus params; `undo` still answers with text). Every settings
//! change answers with the fresh `AccountSettings` of the account, which lives here together with its parts.

pub mod account;
pub mod attachment_settings;
pub mod folder_roles;
pub mod instructions;
pub mod language;
pub mod recipients;
pub mod signature_import;
pub mod signatures;
pub mod smtp;
#[cfg(test)]
mod test_support;
pub mod undo;

use std::ops::Deref;

use mailbrain_core::db::accounts;
use mailbrain_core::db::accounts::SmtpSettings;
use mailbrain_core::db::folders::{self, FolderRole, RoleSource, OVERRIDABLE_ROLES};
use mailbrain_core::db::recipients::AllowedRecipient;
use mailbrain_core::db::signatures::Signature;
use mailbrain_core::i18n::message::UiMessage;
use mailbrain_core::i18n::Lang;
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::State;

use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// What the settings tab shows for one account. Never the password (it is not read here);
/// signatures with text and HTML (the user's own data, shown as source text).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct AccountSettings {
    pub permission_level: u8,
    pub display_name: Option<String>,
    pub smtp: Option<SmtpSettings>,
    pub signatures: Vec<SignatureSetting>,
    pub allowed_recipients: Vec<AllowedRecipient>,
    /// Trash, archive, drafts and sent, in that order: the folder used and why.
    pub folder_roles: Vec<FolderRoleSetting>,
    /// The folders that can be chosen for a role (no INBOX, no junk, no skipped Gmail view), by
    /// path.
    pub folders: Vec<FolderChoice>,
    /// The user's additional instructions for agents on this account.
    pub instructions: Option<String>,
    /// Also set the IMAP keyword `$Bearbeitet` on the server when a mail is marked processed.
    pub processed_keyword: bool,
    /// Drafts stay unread on the server.
    pub draft_unread: bool,
    /// IMAP keyword set on every draft (a tag in Thunderbird); `None`: none.
    pub draft_keyword: Option<String>,
    /// The language of the texts Mailbrain adds to outgoing mail (quote line, forward header);
    /// `None`: like the UI language.
    pub mail_language: Option<Lang>,
}

/// A signature as the settings tab shows it: the stored fields plus the number of inline
/// images (their bytes never leave the database).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SignatureSetting {
    #[serde(flatten)]
    pub signature: Signature,
    pub image_count: i64,
}

impl Deref for SignatureSetting {
    type Target = Signature;
    fn deref(&self) -> &Signature {
        &self.signature
    }
}

/// Where the folder of a role comes from; `None` when no folder was found.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FolderRoleSource {
    Override,
    Server,
    Name,
    None,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct FolderRoleSetting {
    pub role: FolderRole,
    pub folder_id: Option<i64>,
    pub folder_path: Option<String>,
    pub source: FolderRoleSource,
}

/// A folder the user can choose; a trash folder only for the trash role.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct FolderChoice {
    pub id: i64,
    pub path: String,
    pub role: Option<FolderRole>,
}

pub(super) fn account_settings(db: &Db, account_id: i64) -> Result<AccountSettings, UiMessage> {
    db.read(|c| {
        let a = accounts::get(c, account_id)?;
        let draft_marking = accounts::get_draft_marking(c, account_id)?;
        Ok(AccountSettings {
            permission_level: a.permission_level,
            display_name: a.display_name,
            mail_language: accounts::get_mail_language(c, account_id)?,
            smtp: a.smtp,
            signatures: mailbrain_core::db::signatures::list(c, account_id)?
                .into_iter()
                .map(|signature| {
                    Ok(SignatureSetting {
                        image_count: mailbrain_core::db::signatures::image_count(c, signature.id)?,
                        signature,
                    })
                })
                .collect::<Result<_, Error>>()?,
            allowed_recipients: mailbrain_core::db::recipients::list(c, account_id)?,
            folder_roles: OVERRIDABLE_ROLES
                .iter()
                .map(|&role| {
                    let found = folders::role_folder(c, account_id, role)?;
                    Ok(FolderRoleSetting {
                        role,
                        folder_id: found.as_ref().map(|(f, _)| f.id),
                        source: match found.as_ref().map(|(_, s)| *s) {
                            Some(RoleSource::Override) => FolderRoleSource::Override,
                            Some(RoleSource::Server) => FolderRoleSource::Server,
                            Some(RoleSource::Name) => FolderRoleSource::Name,
                            None => FolderRoleSource::None,
                        },
                        folder_path: found.map(|(f, _)| f.path),
                    })
                })
                .collect::<Result<_, Error>>()?,
            instructions: a.instructions,
            processed_keyword: a.processed_keyword,
            draft_unread: draft_marking.unread,
            draft_keyword: draft_marking.keyword,
            folders: folders::list(c, account_id)?
                .into_iter()
                .filter(|f| !f.skip_sync)
                .filter(|f| !matches!(f.role, Some(FolderRole::Inbox | FolderRole::Junk)))
                .map(|f| FolderChoice {
                    id: f.id,
                    path: f.path,
                    role: f.role,
                })
                .collect(),
        })
    })
    .map_err(|e| user_error(&e))
}

#[tauri::command]
pub async fn get_account_settings(
    account_id: i64,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || account_settings(&db, account_id)).await
}

#[cfg(test)]
mod tests {
    use super::signatures::create_signature_body;
    use super::test_support::*;
    use super::*;
    use mailbrain_core::i18n::message::Code;

    #[test]
    fn account_settings_carry_no_password() {
        let (db, id) = setup();
        let secrets = store_with_password(id);
        create_signature_body(&db, id, "S", "Text", Some("<p>Html</p>")).unwrap();
        let json = serde_json::to_string(&account_settings(&db, id).unwrap()).unwrap();
        assert!(!json.contains("geheim"), "{json}");
        assert!(!json.contains("password"), "{json}");
        assert!(json.contains("<p>Html</p>"), "{json}");
        drop(secrets);
        assert_eq!(
            account_settings(&db, 999).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }
}
