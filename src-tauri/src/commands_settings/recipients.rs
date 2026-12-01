//! The allowed recipients of an account.

use mailbrain_core::db::accounts;
use mailbrain_core::db::recipients;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use tauri::State;

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// The longest valid mail address (RFC 5321 path limit).
const RECIPIENT_MAX: usize = 254;

fn add_recipient_body(db: &Db, account_id: i64, entry: &str) -> Result<AccountSettings, UiMessage> {
    if entry.trim().chars().count() > RECIPIENT_MAX {
        return Err(UiMessage::new(Code::Recipient));
    }
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        recipients::add(tx, account_id, entry, unix_now())
    })
    .map_err(|e| match e {
        Error::Invalid(_) => UiMessage::new(Code::Recipient),
        other => user_error(&other),
    })?;
    account_settings(db, account_id)
}

fn remove_recipient_body(
    db: &Db,
    account_id: i64,
    recipient_id: i64,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| {
        let own = recipients::list(tx, account_id)?
            .iter()
            .any(|r| r.id == recipient_id);
        if !own {
            return Err(Error::NotFound);
        }
        recipients::remove(tx, recipient_id)
    })
    .map_err(|e| match e {
        Error::NotFound => UiMessage::new(Code::RecipientGone),
        other => user_error(&other),
    })?;
    account_settings(db, account_id)
}

#[tauri::command]
pub async fn add_allowed_recipient(
    account_id: i64,
    entry: String,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || add_recipient_body(&db, account_id, &entry)).await
}

#[tauri::command]
pub async fn remove_allowed_recipient(
    account_id: i64,
    recipient_id: i64,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || remove_recipient_body(&db, account_id, recipient_id)).await
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn allowed_recipient_commands() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        let s = add_recipient_body(&db, id, " Buchhaltung@Firma.at ").unwrap();
        assert_eq!(s.allowed_recipients[0].entry, "buchhaltung@firma.at");
        let s = add_recipient_body(&db, id, "@partner.de").unwrap();
        assert_eq!(s.allowed_recipients.len(), 2);
        let msg = UiMessage::new(Code::Recipient);
        for bad in ["", "x", "a b@c.de", "<a@b.de>", "a@b.de, c@d.de"] {
            assert_eq!(
                add_recipient_body(&db, id, bad).unwrap_err(),
                msg,
                "{bad:?}"
            );
        }
        let long = format!("{}@firma.at", "a".repeat(300));
        assert_eq!(add_recipient_body(&db, id, &long).unwrap_err(), msg);
        assert_eq!(
            add_recipient_body(&db, 999, "x@y.de").unwrap_err(),
            UiMessage::new(Code::NotFound)
        );

        let first = s.allowed_recipients[0].id;
        assert_eq!(
            remove_recipient_body(&db, other, first).unwrap_err(),
            UiMessage::new(Code::RecipientGone)
        );
        let s = remove_recipient_body(&db, id, first).unwrap();
        assert_eq!(s.allowed_recipients.len(), 1);
        assert_eq!(
            remove_recipient_body(&db, id, first).unwrap_err(),
            UiMessage::new(Code::RecipientGone)
        );
    }
}
