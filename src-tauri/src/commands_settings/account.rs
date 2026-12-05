//! Sender name, the processed keyword and "mark everything processed".

use mailbrain_core::db::accounts;
use mailbrain_core::db::activity;
use mailbrain_core::db::processed;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::i18n::Lang;
use mailbrain_core::util::unix_now;
use mailbrain_core::Db;
use tauri::{AppHandle, Emitter, State};

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};
use crate::events;

const DISPLAY_NAME_MAX: usize = 100;

/// Trimmed; empty clears the name. Control characters would break the From header.
fn apply_display_name(
    db: &Db,
    account_id: i64,
    name: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    if let Some(n) = name {
        if n.chars().any(char::is_control) {
            return Err(UiMessage::new(Code::DisplayNameChars));
        }
        if n.chars().count() > DISPLAY_NAME_MAX {
            return Err(UiMessage::new(Code::DisplayNameLong).with("max", DISPLAY_NAME_MAX));
        }
    }
    db.write(|tx| accounts::set_display_name(tx, account_id, name))
        .map_err(|e| user_error(&e))?;
    account_settings(db, account_id)
}

fn apply_mail_language(
    db: &Db,
    account_id: i64,
    language: Option<Lang>,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| accounts::set_mail_language(tx, account_id, language))
        .map_err(|e| user_error(&e))?;
    account_settings(db, account_id)
}

fn apply_processed_keyword(
    db: &Db,
    account_id: i64,
    enabled: bool,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| accounts::set_processed_keyword(tx, account_id, enabled))
        .map_err(|e| user_error(&e))?;
    account_settings(db, account_id)
}

/// Trimmed; empty clears the keyword. Anything that is no IMAP atom of letters, digits, `-`,
/// `_`, `$` is refused and the stored value stays.
fn apply_agent_keyword(
    db: &Db,
    account_id: i64,
    keyword: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    let keyword = keyword.map(str::trim).filter(|k| !k.is_empty());
    if keyword.is_some_and(|k| !accounts::valid_agent_keyword(k)) {
        return Err(UiMessage::new(Code::AgentKeywordInvalid));
    }
    db.write(|tx| accounts::set_agent_keyword(tx, account_id, keyword))
        .map_err(|e| user_error(&e))?;
    account_settings(db, account_id)
}

/// Marks every mail of the account that has no processed mark yet, in one transaction with
/// its activity row. Local only: no server keyword, even with the opt-in. Returns how many.
fn mark_all_processed_body(db: &Db, account_id: i64, now: i64) -> Result<u32, UiMessage> {
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        let n = processed::mark_all_in_account(tx, account_id, activity::CLIENT_USER, now)?;
        activity::append(
            tx,
            &activity::NewActivity {
                ts: now,
                client_id: None,
                client_name: activity::CLIENT_USER,
                tool: "mark_all_processed",
                kind: activity::Kind::Write,
                account_id: Some(account_id),
                message_id: None,
                params: &serde_json::json!({ "account_id": account_id }),
                ok: true,
                result: &UiMessage::new(Code::ProcessedAll).with("n", n),
                undo: None,
            },
        )?;
        Ok(n)
    })
    .map_err(|e| user_error(&e))
}

#[tauri::command]
pub async fn set_display_name(
    account_id: i64,
    name: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_display_name(&db, account_id, name.as_deref())).await
}

#[tauri::command]
pub async fn set_mail_language(
    account_id: i64,
    language: Option<Lang>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_mail_language(&db, account_id, language)).await
}

#[tauri::command]
pub async fn set_processed_keyword(
    account_id: i64,
    enabled: bool,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_processed_keyword(&db, account_id, enabled)).await
}

#[tauri::command]
pub async fn set_agent_keyword(
    account_id: i64,
    keyword: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_agent_keyword(&db, account_id, keyword.as_deref())).await
}

/// „Bisherige Mails als bearbeitet markieren“: marks the account's existing mails as processed
/// (locally), so a first automation run does not work through the whole history.
#[tauri::command]
pub async fn mark_all_processed(
    account_id: i64,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<u32, UiMessage> {
    let db = state.db.clone();
    let n = blocking_msg(move || mark_all_processed_body(&db, account_id, unix_now())).await?;
    let _ = app.emit(events::ACTIVITY_CHANGED, ());
    Ok(n)
}

#[cfg(test)]
mod tests {
    use mailbrain_core::db::activity::Kind;
    use mailbrain_core::Error;

    use super::super::test_support::*;
    use super::*;

    #[test]
    fn display_name_is_trimmed_checked_and_clearable() {
        let (db, id) = setup();
        let s = apply_display_name(&db, id, Some("  Anna Muster ")).unwrap();
        assert_eq!(s.display_name.as_deref(), Some("Anna Muster"));
        assert_eq!(
            apply_display_name(&db, id, Some("Anna\r\nBcc: x@evil.com")).unwrap_err(),
            UiMessage::new(Code::DisplayNameChars)
        );
        assert_eq!(
            apply_display_name(&db, id, Some(&"x".repeat(101))).unwrap_err(),
            UiMessage::new(Code::DisplayNameLong).with("max", 100)
        );
        assert_eq!(
            apply_display_name(&db, id, Some("  "))
                .unwrap()
                .display_name,
            None
        );
        apply_display_name(&db, id, Some("Anna")).unwrap();
        assert_eq!(
            apply_display_name(&db, id, None).unwrap().display_name,
            None
        );
        assert_eq!(
            apply_display_name(&db, 999, Some("x")).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn mail_language_is_set_and_cleared() {
        let (db, id) = setup();
        assert_eq!(account_settings(&db, id).unwrap().mail_language, None);
        let s = apply_mail_language(&db, id, Some(Lang::En)).unwrap();
        assert_eq!(s.mail_language, Some(Lang::En));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["mail_language"], "en");
        assert_eq!(
            apply_mail_language(&db, id, None).unwrap().mail_language,
            None
        );
        assert_eq!(
            apply_mail_language(&db, 999, Some(Lang::De)).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn processed_keyword_setting() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        assert!(!account_settings(&db, id).unwrap().processed_keyword);
        assert!(
            apply_processed_keyword(&db, id, true)
                .unwrap()
                .processed_keyword
        );
        assert!(!account_settings(&db, other).unwrap().processed_keyword);
        assert!(
            !apply_processed_keyword(&db, id, false)
                .unwrap()
                .processed_keyword
        );
        assert_eq!(
            apply_processed_keyword(&db, 999, true).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn agent_keyword_is_trimmed_checked_and_clearable() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        assert_eq!(account_settings(&db, id).unwrap().agent_keyword, None);
        let s = apply_agent_keyword(&db, id, Some("  Agent_2-x ")).unwrap();
        assert_eq!(s.agent_keyword.as_deref(), Some("Agent_2-x"));
        assert_eq!(
            serde_json::to_value(&s).unwrap()["agent_keyword"],
            "Agent_2-x"
        );
        let s = apply_agent_keyword(&db, id, Some("$label1")).unwrap();
        assert_eq!(s.agent_keyword.as_deref(), Some("$label1"));
        assert_eq!(account_settings(&db, other).unwrap().agent_keyword, None);
        for bad in ["Für mich", "a b", "\\Seen", &"x".repeat(65)] {
            assert_eq!(
                apply_agent_keyword(&db, id, Some(bad)).unwrap_err(),
                UiMessage::new(Code::AgentKeywordInvalid),
                "{bad}"
            );
            assert_eq!(
                account_settings(&db, id).unwrap().agent_keyword.as_deref(),
                Some("$label1")
            );
        }
        let s = apply_agent_keyword(&db, id, Some("   ")).unwrap();
        assert_eq!(s.agent_keyword, None);
        assert!(serde_json::to_value(&s).unwrap()["agent_keyword"].is_null());
        apply_agent_keyword(&db, id, Some("Agent")).unwrap();
        assert_eq!(
            apply_agent_keyword(&db, id, None).unwrap().agent_keyword,
            None
        );
        assert_eq!(
            apply_agent_keyword(&db, 999, Some("Agent")).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn mark_all_processed_marks_the_account_locally_and_logs_one_row() {
        use mailbrain_core::db::messages::NewMessage;
        use mailbrain_core::db::{folders, messages, processed};

        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        apply_processed_keyword(&db, id, true).unwrap();
        let (a, b, foreign) = db
            .write(|tx| {
                let mail = |key: &str, folder: i64, uid: u32| {
                    let new = NewMessage {
                        message_key: key.into(),
                        message_id_header: None,
                        from: None,
                        to: vec![],
                        cc: vec![],
                        subject: None,
                        date: Some(100),
                        in_reply_to: None,
                        references: None,
                    };
                    let (m, _) = messages::upsert_message(tx, &new, 1)?;
                    messages::upsert_location(tx, m, folder, uid, &[], &[])?;
                    Ok::<i64, Error>(m)
                };
                let f = folders::upsert(tx, id, "INBOX", None)?;
                let g = folders::upsert(tx, other, "INBOX", None)?;
                Ok((mail("a", f, 1)?, mail("b", f, 2)?, mail("c", g, 1)?))
            })
            .unwrap();
        db.write(|tx| processed::mark(tx, b, id, Some("Agent"), "Claude", 5))
            .unwrap();

        assert_eq!(mark_all_processed_body(&db, id, NOW).unwrap(), 1);
        let p = db.read(|c| processed::get(c, a, None)).unwrap().unwrap();
        assert_eq!(
            (p.note, p.client_name.as_str(), p.processed_at),
            (None, "", NOW)
        );
        assert_eq!(
            db.read(|c| processed::get(c, b, None))
                .unwrap()
                .unwrap()
                .client_name,
            "Claude"
        );
        assert!(db
            .read(|c| processed::get(c, foreign, None))
            .unwrap()
            .is_none());
        let log = db.read(|c| activity::list(c, None, None, 10, NOW)).unwrap();
        assert_eq!(log.len(), 1);
        let row = &log[0];
        assert_eq!(
            (
                row.client_name.as_str(),
                row.tool.as_str(),
                row.kind,
                row.account_id,
                row.ok,
                &row.result
            ),
            (
                "",
                "mark_all_processed",
                Kind::Write,
                Some(id),
                true,
                &UiMessage::new(Code::ProcessedAll).with("n", 1)
            )
        );
        // again: nothing left, still one row per call
        assert_eq!(mark_all_processed_body(&db, id, NOW).unwrap(), 0);
        assert_eq!(
            db.read(|c| activity::list(c, None, None, 10, NOW))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            mark_all_processed_body(&db, 999, NOW).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        assert_eq!(
            db.read(|c| activity::list(c, None, None, 10, NOW))
                .unwrap()
                .len(),
            2
        );
    }
}
