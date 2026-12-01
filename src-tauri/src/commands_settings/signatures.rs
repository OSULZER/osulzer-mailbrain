//! The signatures of an account: create, update, delete and choose the default.

use mailbrain_core::db::accounts;
use mailbrain_core::db::signatures::{self, Signature};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use tauri::State;

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// Same bound as the MCP client names.
pub(super) const SIGNATURE_NAME_MAX: usize = 60;
const SIGNATURE_TEXT_MAX: usize = 10_000;
const SIGNATURE_HTML_MAX: usize = 50_000;

/// The checked signature: trimmed name, text as given, HTML as given or `None` when blank.
pub(super) fn check_signature(
    name: &str,
    text: &str,
    html: Option<&str>,
) -> Result<(String, Option<String>), UiMessage> {
    let name = name.trim();
    if name.is_empty() {
        return Err(UiMessage::new(Code::NoName));
    }
    if name.chars().count() > SIGNATURE_NAME_MAX {
        return Err(UiMessage::new(Code::NameTooLong));
    }
    if text.trim().is_empty() {
        return Err(UiMessage::new(Code::SignatureText));
    }
    if text.chars().count() > SIGNATURE_TEXT_MAX {
        return Err(UiMessage::new(Code::SignatureTextLong).with("max", SIGNATURE_TEXT_MAX));
    }
    let html = html.filter(|h| !h.trim().is_empty());
    if html.is_some_and(|h| h.chars().count() > SIGNATURE_HTML_MAX) {
        return Err(UiMessage::new(Code::SignatureHtmlLong).with("max", SIGNATURE_HTML_MAX));
    }
    Ok((name.to_string(), html.map(str::to_string)))
}

/// `NotFound` unless the looked-up signature belongs to the account.
fn own_signature(found: Result<Signature, Error>, account_id: i64) -> Result<(), Error> {
    match found {
        Ok(s) if s.account_id == account_id => Ok(()),
        Ok(_) => Err(Error::NotFound),
        Err(e) => Err(e),
    }
}

fn signature_error(e: &Error) -> UiMessage {
    match e {
        Error::NotFound => UiMessage::new(Code::SignatureGone),
        other => user_error(other),
    }
}

pub(super) fn create_signature_body(
    db: &Db,
    account_id: i64,
    name: &str,
    text: &str,
    html: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    let (name, html) = check_signature(name, text, html)?;
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        signatures::create(tx, account_id, &name, text, html.as_deref(), unix_now())
    })
    .map_err(|e| user_error(&e))?;
    account_settings(db, account_id)
}

fn update_signature_body(
    db: &Db,
    account_id: i64,
    signature_id: i64,
    name: &str,
    text: &str,
    html: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    let (name, html) = check_signature(name, text, html)?;
    db.write(|tx| {
        own_signature(signatures::get(tx, signature_id), account_id)?;
        signatures::update(tx, signature_id, &name, text, html.as_deref())
    })
    .map_err(|e| signature_error(&e))?;
    account_settings(db, account_id)
}

fn delete_signature_body(
    db: &Db,
    account_id: i64,
    signature_id: i64,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| {
        own_signature(signatures::get(tx, signature_id), account_id)?;
        signatures::delete(tx, signature_id)
    })
    .map_err(|e| signature_error(&e))?;
    account_settings(db, account_id)
}

fn set_default_signature_body(
    db: &Db,
    account_id: i64,
    signature_id: i64,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| signatures::set_default(tx, account_id, signature_id))
        .map_err(|e| signature_error(&e))?;
    account_settings(db, account_id)
}

#[tauri::command]
pub async fn create_signature(
    account_id: i64,
    name: String,
    text: String,
    html: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || create_signature_body(&db, account_id, &name, &text, html.as_deref()))
        .await
}

#[tauri::command]
pub async fn update_signature(
    account_id: i64,
    signature_id: i64,
    name: String,
    text: String,
    html: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || {
        update_signature_body(&db, account_id, signature_id, &name, &text, html.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn delete_signature(
    account_id: i64,
    signature_id: i64,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || delete_signature_body(&db, account_id, signature_id)).await
}

#[tauri::command]
pub async fn set_default_signature(
    account_id: i64,
    signature_id: i64,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || set_default_signature_body(&db, account_id, signature_id)).await
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn signature_commands() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        let s = create_signature_body(&db, id, " Kurz ", "Grüße\n", Some("<b>x</b>")).unwrap();
        assert_eq!(s.signatures.len(), 1);
        let sig = &s.signatures[0];
        assert_eq!(
            (
                sig.name.as_str(),
                sig.text.as_str(),
                sig.html.as_deref(),
                sig.is_default
            ),
            ("Kurz", "Grüße\n", Some("<b>x</b>"), true)
        );
        let first = sig.id;

        let s =
            create_signature_body(&db, id, "Lang", "Mit freundlichen Grüßen", Some("  ")).unwrap();
        let second = s.signatures[1].id;
        assert_eq!(s.signatures[1].html, None);

        let s = set_default_signature_body(&db, id, second).unwrap();
        assert!(s.signatures[1].is_default && !s.signatures[0].is_default);

        let s = update_signature_body(&db, id, first, "Neu", "Text", None).unwrap();
        assert_eq!(
            (s.signatures[0].name.as_str(), s.signatures[0].html.clone()),
            ("Neu", None)
        );

        let s = delete_signature_body(&db, id, second).unwrap();
        assert_eq!(s.signatures.len(), 1);
        assert!(s.signatures[0].is_default);

        // Another account's signature counts as not found.
        let gone = UiMessage::new(Code::SignatureGone);
        assert_eq!(
            update_signature_body(&db, other, first, "x", "y", None).unwrap_err(),
            gone
        );
        assert_eq!(delete_signature_body(&db, other, first).unwrap_err(), gone);
        assert_eq!(
            set_default_signature_body(&db, other, first).unwrap_err(),
            gone
        );
        assert_eq!(delete_signature_body(&db, id, 999).unwrap_err(), gone);
        assert_eq!(account_settings(&db, id).unwrap().signatures.len(), 1);
        assert_eq!(
            create_signature_body(&db, 999, "x", "y", None).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn signature_input_is_checked() {
        let (db, id) = setup();
        let cases: [(&str, &str, Option<String>, UiMessage); 5] = [
            ("  ", "t", None, UiMessage::new(Code::NoName)),
            (
                &"n".repeat(61),
                "t",
                None,
                UiMessage::new(Code::NameTooLong),
            ),
            ("n", " \n ", None, UiMessage::new(Code::SignatureText)),
            (
                "n",
                &"t".repeat(10_001),
                None,
                UiMessage::new(Code::SignatureTextLong).with("max", 10_000),
            ),
            (
                "n",
                "t",
                Some("h".repeat(50_001)),
                UiMessage::new(Code::SignatureHtmlLong).with("max", 50_000),
            ),
        ];
        for (name, text, html, msg) in &cases {
            let e = create_signature_body(&db, id, name, text, html.as_deref()).unwrap_err();
            assert_eq!(&e, msg);
        }
        assert!(account_settings(&db, id).unwrap().signatures.is_empty());
        // The limits themselves are allowed.
        create_signature_body(
            &db,
            id,
            &"n".repeat(60),
            &"t".repeat(10_000),
            Some(&"h".repeat(50_000)),
        )
        .unwrap();
        let sig = account_settings(&db, id).unwrap().signatures[0].id;
        assert_eq!(
            update_signature_body(&db, id, sig, "n", "", None).unwrap_err(),
            UiMessage::new(Code::SignatureText)
        );
    }

    #[test]
    fn image_count_shows_in_the_settings() {
        let (db, id) = setup();
        let s = create_signature_body(&db, id, "Plain", "t", None).unwrap();
        assert_eq!(s.signatures[0].image_count, 0);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["signatures"][0]["image_count"], 0);
        assert_eq!(json["signatures"][0]["name"], "Plain");
    }
}
