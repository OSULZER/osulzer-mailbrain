//! The UI language: read and set it; setting it relabels the tray (the window title is the
//! product name in both languages).

use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::UiMessage;
use mailbrain_core::i18n::{system_lang, Lang, UiLanguage};
use mailbrain_core::Db;
use serde::Serialize;
use tauri::{AppHandle, State};

use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// The stored setting, the language it resolves to, and the system language.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageInfo {
    pub setting: UiLanguage,
    pub effective: Lang,
    pub system: Lang,
}

fn language_info(db: &Db, system: Lang) -> Result<LanguageInfo, UiMessage> {
    let setting = db
        .read(settings::get_ui_language)
        .map_err(|e| user_error(&e))?;
    Ok(LanguageInfo {
        setting,
        effective: setting.effective(system),
        system,
    })
}

fn apply_language(db: &Db, setting: UiLanguage, system: Lang) -> Result<LanguageInfo, UiMessage> {
    db.write(|tx| settings::set_ui_language(tx, setting))
        .map_err(|e| user_error(&e))?;
    language_info(db, system)
}

#[tauri::command]
pub async fn get_language(state: State<'_, AppState>) -> Result<LanguageInfo, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || language_info(&db, system_lang())).await
}

#[tauri::command]
pub async fn set_ui_language(
    setting: UiLanguage,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LanguageInfo, UiMessage> {
    let db = state.db.clone();
    let info = blocking_msg(move || apply_language(&db, setting, system_lang())).await?;
    crate::tray::set_language(&app, info.effective);
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_info_resolves_system() {
        let db = Db::open_in_memory().unwrap();
        let info = language_info(&db, Lang::De).unwrap();
        assert_eq!(
            info,
            LanguageInfo {
                setting: UiLanguage::System,
                effective: Lang::De,
                system: Lang::De
            }
        );
        let info = apply_language(&db, UiLanguage::En, Lang::De).unwrap();
        assert_eq!(info.setting, UiLanguage::En);
        assert_eq!(info.effective, Lang::En);
        assert_eq!(info.system, Lang::De);
        assert_eq!(
            language_info(&db, Lang::En).unwrap().setting,
            UiLanguage::En
        );
    }

    #[test]
    fn language_info_serializes_lowercase() {
        let json = serde_json::to_string(&LanguageInfo {
            setting: UiLanguage::System,
            effective: Lang::En,
            system: Lang::En,
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"setting":"system","effective":"en","system":"en"}"#
        );
    }
}
