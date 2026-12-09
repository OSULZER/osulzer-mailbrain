//! Spam filter commands: the switch per account, the global sound switch and the day's count.
//! Errors are `UiMessage`s.

use mailbrain_core::db::folders::{self, FolderRole};
use mailbrain_core::db::{accounts, settings, spam};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::{llm, Db, Error};
use serde::Serialize;
use tauri::State;

use super::{blocking_msg, user_error, AppState};

/// Marker the write closure returns through `Error::Invalid`.
const NO_ENDPOINT: &str = "no endpoint";

/// What the spam filter settings of one account show.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SpamSettings {
    pub enabled: bool,
    /// An endpoint and a model are set (the filter can be switched on).
    pub endpoint_set: bool,
    /// The endpoint is on a private host (`llm::is_private_host`): mail content stays local.
    pub endpoint_private: bool,
    /// Path of the account's junk folder; `None`: there is none and the filter moves nothing.
    pub junk_folder: Option<String>,
    /// The junk folder is the inbox itself (a wrong choice): the filter moves nothing.
    pub junk_is_inbox: bool,
    /// The global sound switch.
    pub sound: bool,
    /// Mails of the account still queued for the check (with attempts left); many of them while the
    /// filter is on hint at an endpoint that cannot be reached.
    pub waiting: u32,
}

/// Mails the filter moved for one account since the given time and that were not taken back.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SpamCount {
    pub account_id: i64,
    pub moved: u32,
}

pub(crate) fn read_spam_settings(db: &Db, account_id: i64) -> Result<SpamSettings, UiMessage> {
    db.read(|c| {
        accounts::get(c, account_id)?;
        let base_url = settings::get_llm_base_url(c)?;
        let model = settings::get_llm_model(c)?;
        let junk = folders::role_folder(c, account_id, FolderRole::Junk)?.map(|(f, _)| f);
        let inbox = folders::role_folder(c, account_id, FolderRole::Inbox)?.map(|(f, _)| f);
        Ok(SpamSettings {
            enabled: spam::enabled(c, account_id)?,
            endpoint_set: base_url.is_some() && model.is_some(),
            endpoint_private: base_url.as_deref().is_some_and(llm::is_private_host),
            junk_is_inbox: matches!((&junk, &inbox), (Some(j), Some(i)) if j.id == i.id),
            junk_folder: junk.map(|f| f.path),
            sound: settings::get_spam_sound(c)?,
            waiting: spam::waiting(c, account_id)?,
        })
    })
    .map_err(|e| user_error(&e))
}

/// Switches the filter of an account; switching on needs an endpoint and a model.
pub(crate) fn apply_spam_filter(
    db: &Db,
    account_id: i64,
    on: bool,
) -> Result<SpamSettings, UiMessage> {
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        if on
            && (settings::get_llm_base_url(tx)?.is_none() || settings::get_llm_model(tx)?.is_none())
        {
            return Err(Error::Invalid(NO_ENDPOINT.into()));
        }
        spam::set_enabled(tx, account_id, on)
    })
    .map_err(|e| match e {
        Error::Invalid(m) if m == NO_ENDPOINT => UiMessage::new(Code::SpamNoEndpoint),
        other => user_error(&other),
    })?;
    read_spam_settings(db, account_id)
}

pub(crate) fn apply_spam_sound(db: &Db, on: bool) -> Result<(), UiMessage> {
    db.write(|tx| settings::set_spam_sound(tx, on))
        .map_err(|e| user_error(&e))
}

/// One entry for every account with the filter on (`moved` 0 when nothing was moved since
/// `since`), none for the others.
pub(crate) fn spam_today(db: &Db, since: i64) -> Result<Vec<SpamCount>, UiMessage> {
    db.read(|c| {
        let moved = spam::moved_since(c, since)?;
        let mut out = Vec::new();
        for a in accounts::list(c)? {
            if !spam::enabled(c, a.id)? {
                continue;
            }
            out.push(SpamCount {
                account_id: a.id,
                moved: moved
                    .iter()
                    .find(|(id, _)| *id == a.id)
                    .map_or(0, |(_, n)| *n),
            });
        }
        Ok(out)
    })
    .map_err(|e| user_error(&e))
}

#[tauri::command]
pub async fn get_spam_settings(
    account_id: i64,
    state: State<'_, AppState>,
) -> Result<SpamSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || read_spam_settings(&db, account_id)).await
}

/// Refused with `SpamNoEndpoint` when switching on without an endpoint and a model.
#[tauri::command]
pub async fn set_spam_filter(
    account_id: i64,
    on: bool,
    state: State<'_, AppState>,
) -> Result<SpamSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_spam_filter(&db, account_id, on)).await
}

#[tauri::command]
pub async fn set_spam_sound(on: bool, state: State<'_, AppState>) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_spam_sound(&db, on)).await
}

/// `since` is the local midnight the window computes (Unix seconds).
#[tauri::command]
pub async fn get_spam_today(
    since: i64,
    state: State<'_, AppState>,
) -> Result<Vec<SpamCount>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || spam_today(&db, since)).await
}

#[cfg(test)]
mod tests {
    use mailbrain_core::db::accounts::{self, ImapSecurity, NewAccount};
    use mailbrain_core::db::folders::{self, FolderRole};
    use mailbrain_core::db::{settings, spam};
    use mailbrain_core::i18n::message::{Code, UiMessage};
    use mailbrain_core::Db;

    use super::*;

    fn account(db: &Db, address: &str) -> i64 {
        let new = NewAccount {
            address: address.into(),
            imap_host: "imap.firma.at".into(),
            imap_port: 993,
            imap_security: ImapSecurity::Tls,
            username: "user".into(),
            smtp: None,
        };
        db.write(|tx| accounts::insert(tx, &new, 1)).unwrap()
    }

    fn set_endpoint(db: &Db, base_url: &str) {
        db.write(|c| {
            settings::set_llm_base_url(c, Some(base_url))?;
            settings::set_llm_model(c, Some("model-x"))
        })
        .unwrap();
    }

    #[test]
    fn switching_on_needs_an_endpoint_and_a_model() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let refused = UiMessage::new(Code::SpamNoEndpoint);
        assert_eq!(apply_spam_filter(&db, a, true).unwrap_err(), refused);
        assert!(!read_spam_settings(&db, a).unwrap().enabled);
        // An address without a model is not enough.
        db.write(|c| settings::set_llm_base_url(c, Some("http://localhost:1234/v1")))
            .unwrap();
        assert_eq!(apply_spam_filter(&db, a, true).unwrap_err(), refused);
        assert!(!db.read(|c| spam::enabled(c, a)).unwrap());

        set_endpoint(&db, "http://localhost:1234/v1");
        let s = apply_spam_filter(&db, a, true).unwrap();
        assert!(s.enabled && s.endpoint_set);
        assert!(db.read(|c| spam::enabled(c, a)).unwrap());

        // Switching off works without an endpoint.
        db.write(|c| settings::set_llm_model(c, None)).unwrap();
        let s = apply_spam_filter(&db, a, false).unwrap();
        assert!(!s.enabled && !s.endpoint_set);

        assert_eq!(
            apply_spam_filter(&db, 999, false).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        assert_eq!(
            read_spam_settings(&db, 999).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn settings_say_whether_the_endpoint_is_private() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let s = read_spam_settings(&db, a).unwrap();
        assert!(!s.endpoint_set && !s.endpoint_private && !s.enabled && !s.sound);

        set_endpoint(&db, "https://api.example.com/v1");
        let s = read_spam_settings(&db, a).unwrap();
        assert!(s.endpoint_set && !s.endpoint_private);

        set_endpoint(&db, "http://localhost:1234/v1");
        let s = read_spam_settings(&db, a).unwrap();
        assert!(s.endpoint_set && s.endpoint_private);
    }

    #[test]
    fn settings_show_the_junk_folder_and_whether_it_is_the_inbox() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let s = read_spam_settings(&db, a).unwrap();
        assert_eq!((s.junk_folder, s.junk_is_inbox), (None, false));

        db.write(|c| {
            folders::upsert(c, a, "INBOX", Some(FolderRole::Inbox))?;
            folders::upsert(c, a, "INBOX.Spam", Some(FolderRole::Junk))?;
            Ok(())
        })
        .unwrap();
        let s = read_spam_settings(&db, a).unwrap();
        assert_eq!(
            (s.junk_folder.as_deref(), s.junk_is_inbox),
            (Some("INBOX.Spam"), false)
        );

        db.write(|c| folders::set_role_override(c, a, FolderRole::Junk, Some("INBOX")))
            .unwrap();
        let s = read_spam_settings(&db, a).unwrap();
        assert_eq!(
            (s.junk_folder.as_deref(), s.junk_is_inbox),
            (Some("INBOX"), true)
        );
    }

    #[test]
    fn settings_count_the_mails_waiting_for_the_check() {
        use mailbrain_core::db::queue;
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let b = account(&db, "b@firma.at");
        assert_eq!(read_spam_settings(&db, a).unwrap().waiting, 0);
        db.write(|c| {
            let fa = folders::upsert(c, a, "INBOX", Some(FolderRole::Inbox))?;
            let fb = folders::upsert(c, b, "INBOX", Some(FolderRole::Inbox))?;
            for (key, folder) in [("k1", fa), ("k2", fa), ("k3", fb)] {
                c.execute(
                    "INSERT INTO messages (message_key, created_at) VALUES (?1, 1)",
                    [key],
                )?;
                let id = c.last_insert_rowid();
                c.execute(
                    "INSERT INTO message_locations (message_id, folder_id, uid) VALUES (?1, ?2, ?1)",
                    [id, folder],
                )?;
                queue::enqueue(c, "message", id, queue::STAGE_SPAM)?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(read_spam_settings(&db, a).unwrap().waiting, 2);
        assert_eq!(read_spam_settings(&db, b).unwrap().waiting, 1);
        let json = serde_json::to_value(read_spam_settings(&db, a).unwrap()).unwrap();
        assert_eq!(json["waiting"], 2);
    }

    #[test]
    fn the_sound_switch_is_global() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let b = account(&db, "b@firma.at");
        apply_spam_sound(&db, true).unwrap();
        assert!(read_spam_settings(&db, a).unwrap().sound);
        assert!(read_spam_settings(&db, b).unwrap().sound);
        apply_spam_sound(&db, false).unwrap();
        assert!(!read_spam_settings(&db, a).unwrap().sound);
    }

    #[test]
    fn today_counts_per_account_with_the_filter_on() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let b = account(&db, "b@firma.at");
        let off = account(&db, "c@firma.at");
        let mv = |account_id, header: &str, ts, activity_id| {
            let header = header.to_string();
            db.write(move |c| {
                spam::record_move(
                    c,
                    &spam::NewMove {
                        account_id,
                        message_id_header: Some(&header),
                        from_addr: "x@bad.com",
                        ts,
                        activity_id,
                    },
                )
            })
            .unwrap();
        };
        db.write(|c| {
            spam::set_enabled(c, a, true)?;
            spam::set_enabled(c, b, true)
        })
        .unwrap();
        mv(a, "<1@x>", 100, 1);
        mv(a, "<2@x>", 200, 2);
        mv(a, "<3@x>", 300, 3);
        mv(off, "<4@x>", 200, 4);
        db.write(|c| spam::take_back_by_activity(c, 3)).unwrap();

        assert_eq!(
            spam_today(&db, 150).unwrap(),
            vec![
                SpamCount {
                    account_id: a,
                    moved: 1
                },
                SpamCount {
                    account_id: b,
                    moved: 0
                },
            ]
        );
        let json = serde_json::to_value(spam_today(&db, 0).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                {"account_id": a, "moved": 2},
                {"account_id": b, "moved": 0},
            ])
        );
    }
}
