//! The additional instructions for agents: app-wide and per account.

use mailbrain_core::db::accounts;
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::State;

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

const INSTRUCTIONS_MAX: u32 = 20_000;

/// The app-wide instructions for agents.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct InstructionsSettings {
    pub general: Option<String>,
}

fn read_instructions_settings(db: &Db) -> Result<InstructionsSettings, UiMessage> {
    db.read(settings::get_general_instructions)
        .map(|general| InstructionsSettings { general })
        .map_err(|e| user_error(&e))
}

fn instructions_error(e: Error) -> UiMessage {
    match e {
        Error::Invalid(_) => UiMessage::new(Code::InstructionsLong).with("max", INSTRUCTIONS_MAX),
        other => user_error(&other),
    }
}

/// Trimmed; `None` or blank clears the text; over 20 000 characters is refused.
fn apply_general_instructions(
    db: &Db,
    text: Option<&str>,
) -> Result<InstructionsSettings, UiMessage> {
    db.write(|tx| settings::set_general_instructions(tx, text))
        .map_err(instructions_error)?;
    read_instructions_settings(db)
}

fn apply_account_instructions(
    db: &Db,
    account_id: i64,
    text: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    db.write(|tx| accounts::set_instructions(tx, account_id, text))
        .map_err(instructions_error)?;
    account_settings(db, account_id)
}

#[tauri::command]
pub async fn get_instructions_settings(
    state: State<'_, AppState>,
) -> Result<InstructionsSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || read_instructions_settings(&db)).await
}

#[tauri::command]
pub async fn set_general_instructions(
    text: Option<String>,
    state: State<'_, AppState>,
) -> Result<InstructionsSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_general_instructions(&db, text.as_deref())).await
}

#[tauri::command]
pub async fn set_account_instructions(
    account_id: i64,
    text: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_account_instructions(&db, account_id, text.as_deref())).await
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn instructions_commands_bounds_and_clearing() {
        let (db, id) = setup();
        let other = account(&db, "b@firma.at");
        assert_eq!(read_instructions_settings(&db).unwrap().general, None);
        let s = apply_general_instructions(
            &db,
            Some(
                "  Rechnungen weiterleiten 
",
            ),
        )
        .unwrap();
        assert_eq!(s.general.as_deref(), Some("Rechnungen weiterleiten"));
        for blank in [
            None,
            Some(
                "  
 ",
            ),
        ] {
            apply_general_instructions(&db, Some("x")).unwrap();
            assert_eq!(
                apply_general_instructions(&db, blank).unwrap().general,
                None
            );
        }
        let max = "ä".repeat(20_000);
        assert!(apply_general_instructions(&db, Some(&max)).is_ok());
        let msg = UiMessage::new(Code::InstructionsLong).with("max", 20_000);
        assert_eq!(
            apply_general_instructions(&db, Some(&"ä".repeat(20_001))).unwrap_err(),
            msg
        );
        assert_eq!(
            read_instructions_settings(&db).unwrap().general.as_deref(),
            Some(max.as_str())
        );

        let s = apply_account_instructions(
            &db,
            id,
            Some(
                " Nur Rechnungen 
",
            ),
        )
        .unwrap();
        assert_eq!(s.instructions.as_deref(), Some("Nur Rechnungen"));
        assert_eq!(account_settings(&db, other).unwrap().instructions, None);
        assert_eq!(
            apply_account_instructions(&db, id, Some("	 "))
                .unwrap()
                .instructions,
            None
        );
        apply_account_instructions(&db, id, Some("x")).unwrap();
        assert_eq!(
            apply_account_instructions(&db, id, None)
                .unwrap()
                .instructions,
            None
        );
        assert_eq!(
            apply_account_instructions(&db, id, Some(&"ä".repeat(20_001))).unwrap_err(),
            msg
        );
        assert_eq!(
            apply_account_instructions(&db, 999, Some("x")).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }
}
