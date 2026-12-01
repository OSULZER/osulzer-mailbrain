//! Languages of the app: the UI language, the language of mail texts, and the message type.

use serde::{Deserialize, Serialize};

pub mod message;

/// A language the app speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    De,
    En,
}

impl Lang {
    /// German for a locale starting with `de` (any case, `de`, `de-AT`, `de_AT.UTF-8`);
    /// everything else, including no locale, is English.
    pub fn from_locale(tag: Option<&str>) -> Lang {
        match tag {
            Some(t)
                if t.trim()
                    .get(..2)
                    .is_some_and(|p| p.eq_ignore_ascii_case("de")) =>
            {
                Lang::De
            }
            _ => Lang::En,
        }
    }

    /// `"de"` or `"en"` exactly.
    pub fn parse(s: &str) -> Option<Lang> {
        match s {
            "de" => Some(Lang::De),
            "en" => Some(Lang::En),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
        }
    }
}

/// The language of the operating system.
pub fn system_lang() -> Lang {
    Lang::from_locale(sys_locale::get_locale().as_deref())
}

/// The UI language setting: follow the system or a fixed language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    System,
    De,
    En,
}

impl UiLanguage {
    pub fn effective(self, system: Lang) -> Lang {
        match self {
            UiLanguage::System => system,
            UiLanguage::De => Lang::De,
            UiLanguage::En => Lang::En,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            UiLanguage::System => "system",
            UiLanguage::De => "de",
            UiLanguage::En => "en",
        }
    }

    pub fn parse(s: &str) -> Option<UiLanguage> {
        match s {
            "system" => Some(UiLanguage::System),
            "de" => Some(UiLanguage::De),
            "en" => Some(UiLanguage::En),
            _ => None,
        }
    }
}

/// Tray menu entry that shows the main window.
pub fn tray_open(l: Lang) -> &'static str {
    match l {
        Lang::De => "Öffnen",
        Lang::En => "Open",
    }
}

/// Tray menu entry that ends the app.
pub fn tray_quit(l: Lang) -> &'static str {
    match l {
        Lang::De => "Beenden",
        Lang::En => "Quit",
    }
}

/// Text of the startup dialog (and the startup error file) when the database cannot be opened.
pub fn startup_db_error(l: Lang, reason: &str) -> String {
    match l {
        Lang::De => format!(
            "Mailbrain konnte die Datenbank nicht öffnen: {reason}. Die Datenbank wurde nicht verändert."
        ),
        Lang::En => format!(
            "Mailbrain could not open its database: {reason}. The database was not changed."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_and_startup_texts_per_language() {
        assert_eq!(tray_open(Lang::De), "Öffnen");
        assert_eq!(tray_open(Lang::En), "Open");
        assert_eq!(tray_quit(Lang::De), "Beenden");
        assert_eq!(tray_quit(Lang::En), "Quit");
        assert_eq!(
            startup_db_error(Lang::De, "disk full"),
            "Mailbrain konnte die Datenbank nicht öffnen: disk full. Die Datenbank wurde nicht verändert."
        );
        assert_eq!(
            startup_db_error(Lang::En, "disk full"),
            "Mailbrain could not open its database: disk full. The database was not changed."
        );
    }

    #[test]
    fn from_locale_cases() {
        for t in ["de", "de-AT", "de_AT.UTF-8", "DE-ch"] {
            assert_eq!(Lang::from_locale(Some(t)), Lang::De, "{t}");
        }
        for t in [Some("en-US"), Some("fr"), Some(""), None] {
            assert_eq!(Lang::from_locale(t), Lang::En, "{t:?}");
        }
    }

    #[test]
    fn effective_cases() {
        assert_eq!(UiLanguage::System.effective(Lang::De), Lang::De);
        assert_eq!(UiLanguage::System.effective(Lang::En), Lang::En);
        assert_eq!(UiLanguage::En.effective(Lang::De), Lang::En);
        assert_eq!(UiLanguage::De.effective(Lang::En), Lang::De);
    }

    #[test]
    fn parse_and_as_str_round_trip() {
        for l in [Lang::De, Lang::En] {
            assert_eq!(Lang::parse(l.as_str()), Some(l));
        }
        for l in [UiLanguage::System, UiLanguage::De, UiLanguage::En] {
            assert_eq!(UiLanguage::parse(l.as_str()), Some(l));
        }
        assert_eq!(Lang::parse("DE"), None);
        assert_eq!(UiLanguage::parse("xx"), None);
    }
}
