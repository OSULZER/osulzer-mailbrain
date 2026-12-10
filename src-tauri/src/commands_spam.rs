//! Spam filter commands: the switch per account, the global sound switch and the day's count.
//! Errors are `UiMessage`s.

use mailbrain_core::db::folders::{self, FolderRole};
use mailbrain_core::db::llm_servers::{self, Task};
use mailbrain_core::db::{accounts, settings, spam};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::{llm, Db, Error};
use serde::Serialize;
use tauri::State;

use super::{blocking_msg, user_error, AppState};

/// Markers the write closures return through `Error::Invalid`.
const NO_ENDPOINT: &str = "no endpoint";
const THRESHOLD_RANGE: &str = "threshold out of range";

/// What the spam filter settings of one account show.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SpamSettings {
    pub enabled: bool,
    /// The spam task has a server and a model (the filter can be switched on).
    pub endpoint_set: bool,
    /// The spam task's server is on a private host (`llm::is_private_host`): mail content stays
    /// local.
    pub endpoint_private: bool,
    /// Score from which the filter moves a mail of the account (50 to 100).
    pub threshold: u8,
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
        let endpoint = llm_servers::endpoint_for(c, Task::Spam)?;
        let junk = folders::role_folder(c, account_id, FolderRole::Junk)?.map(|(f, _)| f);
        let inbox = folders::role_folder(c, account_id, FolderRole::Inbox)?.map(|(f, _)| f);
        Ok(SpamSettings {
            enabled: spam::enabled(c, account_id)?,
            endpoint_set: endpoint.is_some(),
            endpoint_private: endpoint
                .as_ref()
                .is_some_and(|e| llm::is_private_host(&e.base_url)),
            threshold: spam::threshold(c, account_id)?,
            junk_is_inbox: matches!((&junk, &inbox), (Some(j), Some(i)) if j.id == i.id),
            junk_folder: junk.map(|f| f.path),
            sound: settings::get_spam_sound(c)?,
            waiting: spam::waiting(c, account_id)?,
        })
    })
    .map_err(|e| user_error(&e))
}

/// Switches the filter of an account; switching on needs a server and a model for the spam task.
pub(crate) fn apply_spam_filter(
    db: &Db,
    account_id: i64,
    on: bool,
) -> Result<SpamSettings, UiMessage> {
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        if on && llm_servers::assignment(tx, Task::Spam)?.is_none() {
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

/// Sets the score from which the filter moves a mail of the account.
pub(crate) fn apply_spam_threshold(
    db: &Db,
    account_id: i64,
    value: u32,
) -> Result<SpamSettings, UiMessage> {
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        match u8::try_from(value) {
            Ok(v) => spam::set_threshold(tx, account_id, v),
            Err(_) => Err(Error::Invalid(THRESHOLD_RANGE.into())),
        }
    })
    .map_err(|e| match e {
        Error::Invalid(_) => UiMessage::new(Code::SpamThresholdRange)
            .with("min", *spam::THRESHOLD_RANGE.start())
            .with("max", *spam::THRESHOLD_RANGE.end()),
        other => user_error(&other),
    })?;
    read_spam_settings(db, account_id)
}

/// The mailbox's latest ratings, newest first.
pub(crate) fn read_spam_ratings(db: &Db, account_id: i64) -> Result<Vec<spam::Rating>, UiMessage> {
    db.read(|c| {
        accounts::get(c, account_id)?;
        spam::ratings(c, account_id)
    })
    .map_err(|e| user_error(&e))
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

/// Refused with `SpamNoEndpoint` when switching on while the spam task has no server and model.
#[tauri::command]
pub async fn set_spam_filter(
    account_id: i64,
    on: bool,
    state: State<'_, AppState>,
) -> Result<SpamSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_spam_filter(&db, account_id, on)).await
}

/// `value` from 50 to 100, else refused with `SpamThresholdRange`.
#[tauri::command]
pub async fn set_spam_threshold(
    account_id: i64,
    value: u32,
    state: State<'_, AppState>,
) -> Result<SpamSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_spam_threshold(&db, account_id, value)).await
}

#[tauri::command]
pub async fn get_spam_ratings(
    account_id: i64,
    state: State<'_, AppState>,
) -> Result<Vec<spam::Rating>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || read_spam_ratings(&db, account_id)).await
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
    use mailbrain_core::db::llm_servers::{self, Assignment, Task};
    use mailbrain_core::db::spam;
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

    fn add_server_named(db: &Db, name: &str, base_url: &str) -> i64 {
        db.write(|c| Ok(llm_servers::add(c, name, base_url, 1)?.id))
            .unwrap()
    }

    fn add_server(db: &Db, base_url: &str) -> i64 {
        add_server_named(db, "Server", base_url)
    }

    fn assign(db: &Db, task: Task, server_id: i64, model: &str) {
        db.write(|c| {
            llm_servers::assign(
                c,
                task,
                Some(&Assignment {
                    server_id,
                    model: model.into(),
                    no_thinking: false,
                }),
            )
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
        // A server without an assignment is not enough, nor is the style task.
        let server = add_server(&db, "http://localhost:1234/v1");
        assert_eq!(apply_spam_filter(&db, a, true).unwrap_err(), refused);
        assign(&db, Task::Style, server, "m");
        assert_eq!(apply_spam_filter(&db, a, true).unwrap_err(), refused);
        assert!(!db.read(|c| spam::enabled(c, a)).unwrap());

        assign(&db, Task::Spam, server, "model-x");
        let s = apply_spam_filter(&db, a, true).unwrap();
        assert!(s.enabled && s.endpoint_set);
        assert!(db.read(|c| spam::enabled(c, a)).unwrap());

        // Clearing the task while the filter is on is allowed: it waits; switching off works.
        db.write(|c| llm_servers::assign(c, Task::Spam, None))
            .unwrap();
        let s = read_spam_settings(&db, a).unwrap();
        assert!(s.enabled && !s.endpoint_set);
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

        let public = add_server(&db, "https://api.example.com/v1");
        let local = add_server_named(&db, "Local", "http://localhost:1234/v1");
        // The spam server decides, whatever the style task uses.
        assign(&db, Task::Spam, public, "m");
        assign(&db, Task::Style, local, "m");
        let s = read_spam_settings(&db, a).unwrap();
        assert!(s.endpoint_set && !s.endpoint_private);

        assign(&db, Task::Spam, local, "m");
        assign(&db, Task::Style, public, "m");
        let s = read_spam_settings(&db, a).unwrap();
        assert!(s.endpoint_set && s.endpoint_private);
    }

    #[test]
    fn threshold_round_trips_and_refuses_values_out_of_range() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let b = account(&db, "b@firma.at");
        assert_eq!(read_spam_settings(&db, a).unwrap().threshold, 80);
        assert_eq!(apply_spam_threshold(&db, a, 65).unwrap().threshold, 65);
        assert_eq!(read_spam_settings(&db, a).unwrap().threshold, 65);
        assert_eq!(read_spam_settings(&db, b).unwrap().threshold, 80);
        for ok in [50, 100] {
            assert_eq!(
                apply_spam_threshold(&db, a, ok).unwrap().threshold,
                ok as u8
            );
        }
        let refused = UiMessage::new(Code::SpamThresholdRange)
            .with("min", 50)
            .with("max", 100);
        for bad in [0, 45, 101, 300, 70_000] {
            assert_eq!(
                apply_spam_threshold(&db, a, bad).unwrap_err(),
                refused,
                "{bad}"
            );
        }
        assert_eq!(read_spam_settings(&db, a).unwrap().threshold, 100);
        assert_eq!(
            apply_spam_threshold(&db, 999, 70).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        let json = serde_json::to_value(read_spam_settings(&db, a).unwrap()).unwrap();
        assert_eq!(json["threshold"], 100);
    }

    #[test]
    fn ratings_come_back_newest_first_for_the_account() {
        let db = Db::open_in_memory().unwrap();
        let a = account(&db, "a@firma.at");
        let b = account(&db, "b@firma.at");
        assert!(read_spam_ratings(&db, a).unwrap().is_empty());
        db.write(|c| {
            for (acc, ts, from, score) in [
                (a, 10, "one@x.at", Some(20)),
                (b, 11, "other@x.at", Some(99)),
                (a, 12, "two@x.at", None),
                (a, 13, "three@x.at", Some(95)),
            ] {
                spam::add_rating(
                    c,
                    &spam::NewRating {
                        account_id: acc,
                        ts,
                        from_addr: from,
                        subject: Some("s"),
                        score,
                        reason: "",
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
        let froms: Vec<String> = read_spam_ratings(&db, a)
            .unwrap()
            .into_iter()
            .map(|r| r.from_addr)
            .collect();
        assert_eq!(froms, ["three@x.at", "two@x.at", "one@x.at"]);
        assert_eq!(
            read_spam_ratings(&db, 999).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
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
