//! User settings kept in `meta`.

use rusqlite::{Connection, OptionalExtension};

use crate::i18n::UiLanguage;
use crate::{Error, Result};

const EMBED_THREADS: &str = "embed_threads";

/// The chosen embedding thread count; `None` when unset or unreadable.
pub fn get_embed_threads(c: &Connection) -> Result<Option<u32>> {
    let value: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [EMBED_THREADS],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value.and_then(|v| v.parse().ok()))
}

pub fn set_embed_threads(c: &Connection, n: u32) -> Result<()> {
    c.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        rusqlite::params![EMBED_THREADS, n.to_string()],
    )?;
    Ok(())
}

const UI_LANGUAGE: &str = "ui_language";

/// The UI language setting; `System` when unset or unknown.
pub fn get_ui_language(c: &Connection) -> Result<UiLanguage> {
    Ok(get_meta(c, UI_LANGUAGE)?
        .and_then(|v| UiLanguage::parse(&v))
        .unwrap_or(UiLanguage::System))
}

pub fn set_ui_language(c: &Connection, l: UiLanguage) -> Result<()> {
    set_meta(c, UI_LANGUAGE, l.as_str())
}

const UPDATE_CHECK: &str = "update_check";
const UPDATE_DISMISSED: &str = "update_dismissed";

/// Whether the app looks for updates on its own; on unless set to `"off"`.
pub fn get_update_check(c: &Connection) -> Result<bool> {
    Ok(get_meta(c, UPDATE_CHECK)?.as_deref() != Some("off"))
}

pub fn set_update_check(c: &Connection, on: bool) -> Result<()> {
    set_meta(c, UPDATE_CHECK, if on { "on" } else { "off" })
}

const SPAM_SOUND: &str = "spam.sound";

/// Whether a sound plays when the spam filter moves mails; off unless set.
pub fn get_spam_sound(c: &Connection) -> Result<bool> {
    Ok(get_meta(c, SPAM_SOUND)?.as_deref() == Some("on"))
}

pub fn set_spam_sound(c: &Connection, on: bool) -> Result<()> {
    set_meta(c, SPAM_SOUND, if on { "on" } else { "off" })
}

const AUTOSTART_INITIALIZED: &str = "autostart_initialized";

/// Whether the first start of a release build already switched on the start at login (or tried
/// to); false until set, so only that first start does it.
pub fn get_autostart_initialized(c: &Connection) -> Result<bool> {
    Ok(get_meta(c, AUTOSTART_INITIALIZED)?.as_deref() == Some("yes"))
}

pub fn set_autostart_initialized(c: &Connection, done: bool) -> Result<()> {
    set_meta(c, AUTOSTART_INITIALIZED, if done { "yes" } else { "no" })
}

/// The version whose update notice the user dismissed, if any.
pub fn get_update_dismissed(c: &Connection) -> Result<Option<String>> {
    get_meta(c, UPDATE_DISMISSED)
}

pub fn set_update_dismissed(c: &Connection, version: &str) -> Result<()> {
    set_meta(c, UPDATE_DISMISSED, version)
}

const ACTIVITY_SEEN_ID: &str = "activity_seen_id";

/// The newest activity id the user has seen; `None` until the Activity page was opened.
pub fn get_activity_seen(c: &Connection) -> Result<Option<i64>> {
    Ok(get_meta(c, ACTIVITY_SEEN_ID)?.and_then(|v| v.parse().ok()))
}

/// Moves the marker forward; a smaller (stale) id is ignored.
pub fn set_activity_seen(c: &Connection, id: i64) -> Result<()> {
    if get_activity_seen(c)?.is_some_and(|seen| seen >= id) {
        return Ok(());
    }
    set_meta(c, ACTIVITY_SEEN_ID, &id.to_string())
}

const ATTACHMENT_MAX_MB: &str = "attachment_max_mb";
const ATTACHMENT_SAVE_DIR: &str = "attachment_save_dir";
const ATTACHMENT_CACHE_MB: &str = "attachment_cache_mb";
pub const DEFAULT_ATTACHMENT_MAX_MB: u32 = 25;
pub const DEFAULT_ATTACHMENT_CACHE_MB: u32 = 500;

fn get_meta(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?,
    )
}

fn set_meta(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        rusqlite::params![key, value],
    )?;
    Ok(())
}

/// Size limit (MB) for background extraction; 25 unless set to a valid value.
pub fn get_attachment_max_mb(c: &Connection) -> Result<u32> {
    Ok(get_meta(c, ATTACHMENT_MAX_MB)?
        .and_then(|v| v.parse().ok())
        .filter(|mb| (1..=200).contains(mb))
        .unwrap_or(DEFAULT_ATTACHMENT_MAX_MB))
}

/// The size limit in bytes (the setting is decimal MB).
pub fn attachment_max_bytes(c: &Connection) -> Result<u64> {
    Ok(u64::from(get_attachment_max_mb(c)?) * 1_000_000)
}

pub fn set_attachment_max_mb(c: &Connection, mb: u32) -> Result<()> {
    if !(1..=200).contains(&mb) {
        return Err(Error::Invalid(
            "attachment size limit must be 1 to 200 MB".into(),
        ));
    }
    set_meta(c, ATTACHMENT_MAX_MB, &mb.to_string())
}

/// Target folder of `save_attachment`; `None` = the default (Downloads\Mailbrain).
pub fn get_attachment_save_dir(c: &Connection) -> Result<Option<String>> {
    Ok(get_meta(c, ATTACHMENT_SAVE_DIR)?.filter(|v| !v.is_empty()))
}

/// `None` (or an empty string) resets to the default; anything else must be an absolute path.
pub fn set_attachment_save_dir(c: &Connection, dir: Option<&str>) -> Result<()> {
    match dir.map(str::trim).filter(|d| !d.is_empty()) {
        None => {
            c.execute("DELETE FROM meta WHERE key = ?1", [ATTACHMENT_SAVE_DIR])?;
            Ok(())
        }
        Some(d) => {
            if !std::path::Path::new(d).is_absolute() {
                return Err(Error::Invalid(
                    "save folder must be an absolute path".into(),
                ));
            }
            set_meta(c, ATTACHMENT_SAVE_DIR, d)
        }
    }
}

/// Size limit (MB) of the attachment file cache; 500 unless set.
pub fn get_attachment_cache_mb(c: &Connection) -> Result<u32> {
    Ok(get_meta(c, ATTACHMENT_CACHE_MB)?
        .and_then(|v| v.parse().ok())
        .filter(|mb| *mb >= 1)
        .unwrap_or(DEFAULT_ATTACHMENT_CACHE_MB))
}

/// Longest instruction text (general or per account), in characters.
pub const INSTRUCTIONS_MAX_CHARS: usize = 20_000;
const INSTRUCTIONS_GENERAL: &str = "instructions_general";

/// Trims; empty becomes `None`; a text over the limit is refused.
pub(crate) fn normalize_instructions(text: Option<&str>) -> Result<Option<String>> {
    let t = text.map(str::trim).filter(|t| !t.is_empty());
    if t.is_some_and(|t| t.chars().count() > INSTRUCTIONS_MAX_CHARS) {
        return Err(Error::Invalid(format!(
            "instructions are longer than {INSTRUCTIONS_MAX_CHARS} characters"
        )));
    }
    Ok(t.map(str::to_owned))
}

/// The user's instructions for all accounts; `None` when unset.
pub fn get_general_instructions(c: &Connection) -> Result<Option<String>> {
    Ok(get_meta(c, INSTRUCTIONS_GENERAL)?.filter(|v| !v.is_empty()))
}

pub fn set_general_instructions(c: &Connection, text: Option<&str>) -> Result<()> {
    match normalize_instructions(text)? {
        Some(t) => set_meta(c, INSTRUCTIONS_GENERAL, &t),
        None => {
            c.execute("DELETE FROM meta WHERE key = ?1", [INSTRUCTIONS_GENERAL])?;
            Ok(())
        }
    }
}

/// Which backend writes the style guides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Generator {
    Agent,
    Endpoint,
}

const LLM_BASE_URL: &str = "llm.base_url";
const LLM_MODEL: &str = "llm.model";
const LLM_NO_THINKING: &str = "llm.no_thinking";
const STYLE_CHAR_BUDGET: &str = "style.char_budget";
pub const DEFAULT_STYLE_CHAR_BUDGET: u32 = 30_000;
pub const STYLE_CHAR_BUDGET_RANGE: std::ops::RangeInclusive<u32> = 5_000..=200_000;

/// Key of the per-account generator choice; `accounts::delete` removes it.
pub(crate) fn style_generator_key(account_id: i64) -> String {
    format!("style.generator.{account_id}")
}

/// The generator of the account; `Endpoint` unless set.
pub fn get_style_generator(c: &Connection, account_id: i64) -> Result<Generator> {
    Ok(
        match get_meta(c, &style_generator_key(account_id))?.as_deref() {
            Some("agent") => Generator::Agent,
            _ => Generator::Endpoint,
        },
    )
}

pub fn set_style_generator(c: &Connection, account_id: i64, g: Generator) -> Result<()> {
    let v = match g {
        Generator::Agent => "agent",
        Generator::Endpoint => "endpoint",
    };
    set_meta(c, &style_generator_key(account_id), v)
}

fn set_optional(c: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => set_meta(c, key, v),
        None => {
            c.execute("DELETE FROM meta WHERE key = ?1", [key])?;
            Ok(())
        }
    }
}

pub fn get_llm_base_url(c: &Connection) -> Result<Option<String>> {
    Ok(get_meta(c, LLM_BASE_URL)?.filter(|v| !v.is_empty()))
}

/// `None` or an empty string clears the setting.
pub fn set_llm_base_url(c: &Connection, url: Option<&str>) -> Result<()> {
    set_optional(c, LLM_BASE_URL, url)
}

pub fn get_llm_model(c: &Connection) -> Result<Option<String>> {
    Ok(get_meta(c, LLM_MODEL)?.filter(|v| !v.is_empty()))
}

/// `None` or an empty string clears the setting.
pub fn set_llm_model(c: &Connection, model: Option<&str>) -> Result<()> {
    set_optional(c, LLM_MODEL, model)
}

/// Whether requests ask the model not to think first; off unless set.
pub fn get_llm_no_thinking(c: &Connection) -> Result<bool> {
    Ok(get_meta(c, LLM_NO_THINKING)?.as_deref() == Some("1"))
}

pub fn set_llm_no_thinking(c: &Connection, on: bool) -> Result<()> {
    set_optional(c, LLM_NO_THINKING, on.then_some("1"))
}

/// Character budget for the mails shown to the style generator; 30 000 unless set.
pub fn get_style_char_budget(c: &Connection) -> Result<u32> {
    Ok(get_meta(c, STYLE_CHAR_BUDGET)?
        .and_then(|v| v.parse().ok())
        .filter(|n| STYLE_CHAR_BUDGET_RANGE.contains(n))
        .unwrap_or(DEFAULT_STYLE_CHAR_BUDGET))
}

pub fn set_style_char_budget(c: &Connection, n: u32) -> Result<()> {
    if !STYLE_CHAR_BUDGET_RANGE.contains(&n) {
        return Err(Error::Invalid(
            "style character budget must be 5000 to 200000".into(),
        ));
    }
    set_meta(c, STYLE_CHAR_BUDGET, &n.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[test]
    fn ui_language_defaults_to_system_and_round_trips() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_ui_language).unwrap(), UiLanguage::System);
        db.write(|tx| set_ui_language(tx, UiLanguage::En)).unwrap();
        assert_eq!(db.read(get_ui_language).unwrap(), UiLanguage::En);
        db.write(|tx| {
            tx.execute("UPDATE meta SET value = 'xx' WHERE key = 'ui_language'", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.read(get_ui_language).unwrap(), UiLanguage::System);
    }

    #[test]
    fn spam_sound_defaults_off_and_round_trips() {
        let db = Db::open_in_memory().unwrap();
        assert!(!db.read(get_spam_sound).unwrap());
        db.write(|tx| set_spam_sound(tx, true)).unwrap();
        assert!(db.read(get_spam_sound).unwrap());
        db.write(|tx| set_spam_sound(tx, false)).unwrap();
        assert!(!db.read(get_spam_sound).unwrap());
    }

    #[test]
    fn update_check_defaults_on() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.read(get_update_check).unwrap());
        db.write(|tx| set_update_check(tx, false)).unwrap();
        assert!(!db.read(get_update_check).unwrap());
        db.write(|tx| set_update_check(tx, true)).unwrap();
        assert!(db.read(get_update_check).unwrap());
        // Only "off" switches it off; anything unreadable keeps the default.
        db.write(|tx| {
            tx.execute(
                "UPDATE meta SET value = 'xx' WHERE key = 'update_check'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(db.read(get_update_check).unwrap());
    }

    #[test]
    fn autostart_initialized_defaults_false_and_round_trips() {
        let db = Db::open_in_memory().unwrap();
        assert!(!db.read(get_autostart_initialized).unwrap());
        db.write(|tx| set_autostart_initialized(tx, true)).unwrap();
        assert!(db.read(get_autostart_initialized).unwrap());
        db.write(|tx| set_autostart_initialized(tx, false)).unwrap();
        assert!(!db.read(get_autostart_initialized).unwrap());
    }

    #[test]
    fn activity_seen_only_moves_forward() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_activity_seen).unwrap(), None);
        db.write(|tx| set_activity_seen(tx, 5)).unwrap();
        assert_eq!(db.read(get_activity_seen).unwrap(), Some(5));
        db.write(|tx| set_activity_seen(tx, 3)).unwrap();
        assert_eq!(db.read(get_activity_seen).unwrap(), Some(5));
        db.write(|tx| set_activity_seen(tx, 9)).unwrap();
        assert_eq!(db.read(get_activity_seen).unwrap(), Some(9));
    }

    #[test]
    fn update_dismissed_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_update_dismissed).unwrap(), None);
        db.write(|tx| set_update_dismissed(tx, "0.2.0")).unwrap();
        assert_eq!(
            db.read(get_update_dismissed).unwrap().as_deref(),
            Some("0.2.0")
        );
        db.write(|tx| set_update_dismissed(tx, "0.2.1")).unwrap();
        assert_eq!(
            db.read(get_update_dismissed).unwrap().as_deref(),
            Some("0.2.1")
        );
    }

    #[test]
    fn style_generator_defaults_to_endpoint() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(
            db.read(|c| get_style_generator(c, 1)).unwrap(),
            Generator::Endpoint
        );
        db.write(|tx| set_style_generator(tx, 1, Generator::Agent))
            .unwrap();
        assert_eq!(
            db.read(|c| get_style_generator(c, 1)).unwrap(),
            Generator::Agent
        );
        assert_eq!(
            db.read(|c| get_style_generator(c, 2)).unwrap(),
            Generator::Endpoint
        );
    }

    #[test]
    fn llm_settings_round_trip_and_clear() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_llm_base_url).unwrap(), None);
        db.write(|tx| set_llm_base_url(tx, Some(" http://x/v1 ")))
            .unwrap();
        db.write(|tx| set_llm_model(tx, Some("m"))).unwrap();
        assert_eq!(
            db.read(get_llm_base_url).unwrap().as_deref(),
            Some("http://x/v1")
        );
        assert_eq!(db.read(get_llm_model).unwrap().as_deref(), Some("m"));
        db.write(|tx| set_llm_base_url(tx, Some(""))).unwrap();
        db.write(|tx| set_llm_model(tx, None)).unwrap();
        assert_eq!(db.read(get_llm_base_url).unwrap(), None);
        assert_eq!(db.read(get_llm_model).unwrap(), None);
        assert!(!db.read(get_llm_no_thinking).unwrap());
        db.write(|tx| set_llm_no_thinking(tx, true)).unwrap();
        assert!(db.read(get_llm_no_thinking).unwrap());
        db.write(|tx| set_llm_no_thinking(tx, false)).unwrap();
        assert!(!db.read(get_llm_no_thinking).unwrap());
    }

    #[test]
    fn char_budget_range() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_style_char_budget).unwrap(), 30_000);
        for bad in [4_999, 200_001] {
            assert!(matches!(
                db.write(|tx| set_style_char_budget(tx, bad)),
                Err(Error::Invalid(_))
            ));
        }
        db.write(|tx| set_style_char_budget(tx, 5_000)).unwrap();
        assert_eq!(db.read(get_style_char_budget).unwrap(), 5_000);
        db.write(|tx| set_style_char_budget(tx, 200_000)).unwrap();
        assert_eq!(db.read(get_style_char_budget).unwrap(), 200_000);
    }

    #[test]
    fn attachment_settings_defaults_bounds_and_paths() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_attachment_max_mb).unwrap(), 25);
        assert_eq!(db.read(get_attachment_cache_mb).unwrap(), 500);
        assert_eq!(db.read(get_attachment_save_dir).unwrap(), None);
        db.write(|tx| set_attachment_max_mb(tx, 40)).unwrap();
        assert_eq!(db.read(get_attachment_max_mb).unwrap(), 40);
        assert_eq!(db.read(attachment_max_bytes).unwrap(), 40_000_000);
        for bad in [0, 201] {
            assert!(matches!(
                db.write(|tx| set_attachment_max_mb(tx, bad)),
                Err(Error::Invalid(_))
            ));
        }
        db.write(|tx| set_attachment_max_mb(tx, 200)).unwrap();
        db.write(|tx| set_attachment_max_mb(tx, 1)).unwrap();
        assert_eq!(db.read(get_attachment_max_mb).unwrap(), 1);

        let abs = std::env::temp_dir().join("mb-save");
        let abs = abs.to_str().unwrap().to_string();
        db.write(|tx| set_attachment_save_dir(tx, Some(&abs)))
            .unwrap();
        assert_eq!(db.read(get_attachment_save_dir).unwrap(), Some(abs));
        for bad in ["rel/dir", "Downloads", "..\\x"] {
            assert!(matches!(
                db.write(|tx| set_attachment_save_dir(tx, Some(bad))),
                Err(Error::Invalid(_))
            ));
        }
        db.write(|tx| set_attachment_save_dir(tx, None)).unwrap();
        assert_eq!(db.read(get_attachment_save_dir).unwrap(), None);
    }

    #[test]
    fn embed_threads_round_trips_and_ignores_garbage() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_embed_threads).unwrap(), None);
        db.write(|tx| set_embed_threads(tx, 5)).unwrap();
        assert_eq!(db.read(get_embed_threads).unwrap(), Some(5));
        db.write(|tx| set_embed_threads(tx, 2)).unwrap();
        assert_eq!(db.read(get_embed_threads).unwrap(), Some(2));
        db.write(|tx| {
            tx.execute(
                "UPDATE meta SET value = 'viele' WHERE key = 'embed_threads'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.read(get_embed_threads).unwrap(), None);
    }

    #[test]
    fn general_instructions_trim_null_and_limit() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(get_general_instructions).unwrap(), None);
        db.write(|tx| set_general_instructions(tx, Some("  Immer höflich.\n")))
            .unwrap();
        assert_eq!(
            db.read(get_general_instructions).unwrap().as_deref(),
            Some("Immer höflich.")
        );
        db.write(|tx| set_general_instructions(tx, Some(" \n ")))
            .unwrap();
        assert_eq!(db.read(get_general_instructions).unwrap(), None);
        db.write(|tx| set_general_instructions(tx, Some("x")))
            .unwrap();
        db.write(|tx| set_general_instructions(tx, None)).unwrap();
        assert_eq!(db.read(get_general_instructions).unwrap(), None);
        let max = "ä".repeat(INSTRUCTIONS_MAX_CHARS);
        db.write(|tx| set_general_instructions(tx, Some(&max)))
            .unwrap();
        let over = "ä".repeat(INSTRUCTIONS_MAX_CHARS + 1);
        assert!(matches!(
            db.write(|tx| set_general_instructions(tx, Some(&over))),
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            db.read(get_general_instructions)
                .unwrap()
                .unwrap()
                .chars()
                .count(),
            INSTRUCTIONS_MAX_CHARS
        );
    }
}
