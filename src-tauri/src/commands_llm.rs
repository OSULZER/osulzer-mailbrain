//! Commands for the language model servers: the servers and their keys, the model of each task
//! and the character budget of the style generator. Errors are `UiMessage`s. API keys live only
//! in the keyring under the server's `key_ref` and never reach the window.

use std::sync::Arc;
use std::time::Duration;

use mailbrain_core::db::llm_servers::{self, Assignment, Server, Task};
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::llm::{self, Endpoint, LlmError};
use mailbrain_core::secrets::SecretStore;
use mailbrain_core::spam;
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::State;

use super::{blocking_msg, user_error, AppState};

const TEST_PROMPT: &str = "Antworte nur mit OK.";
const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const TASKS: [Task; 2] = [Task::Style, Task::Spam];

/// A server as the window shows it; the key itself never leaves the keyring.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct LlmServerView {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    pub has_key: bool,
    /// The host is local or in a private network, so mails stay in the network.
    pub private: bool,
    /// The tasks (`style`, `spam`) that use the server.
    pub used_by: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct TaskView {
    pub server_id: i64,
    pub model: String,
    pub no_thinking: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct LlmTasks {
    pub style: Option<TaskView>,
    pub spam: Option<TaskView>,
    /// Character budget for the mails shown to the style generator.
    pub char_budget: u32,
}

/// Trims a key; an empty one counts as none.
fn clean_key(key: Option<String>) -> Option<String> {
    key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

/// Sets the key under `key_ref`, or deletes the entry when there is none.
fn settle_key(
    secrets: &dyn SecretStore,
    key_ref: &str,
    key: Option<&str>,
) -> mailbrain_core::Result<()> {
    match key {
        Some(k) => secrets.set_secret(key_ref, k),
        None => secrets.delete_secret(key_ref),
    }
}

fn server_error(e: Error) -> UiMessage {
    match e {
        Error::Invalid(m) if m == llm_servers::NAME_TAKEN => {
            UiMessage::new(Code::LlmServerNameTaken)
        }
        Error::Secret(_) => UiMessage::new(Code::LlmKeyStore),
        other => user_error(&other),
    }
}

fn checked_url(url: &str) -> Result<String, UiMessage> {
    llm::normalize_base_url(url).map_err(|e| match e {
        LlmError::InvalidUrl => UiMessage::new(Code::LlmUrlExample),
        e => e.message(),
    })
}

fn checked_name(name: &str) -> Result<&str, UiMessage> {
    let name = name.trim();
    if name.is_empty() {
        return Err(UiMessage::new(Code::NoName));
    }
    if name.chars().count() > llm_servers::NAME_MAX_CHARS {
        return Err(UiMessage::new(Code::NameTooLong));
    }
    Ok(name)
}

/// One server with the tasks that use it (`assigned`: the assignment of every task).
fn view(
    secrets: &dyn SecretStore,
    assigned: &[(Task, Option<Assignment>)],
    s: Server,
) -> mailbrain_core::Result<LlmServerView> {
    let used_by = assigned
        .iter()
        .filter(|(_, a)| a.as_ref().is_some_and(|a| a.server_id == s.id))
        .map(|(t, _)| t.as_str().to_string())
        .collect();
    Ok(LlmServerView {
        has_key: secrets
            .get_secret(&s.key_ref)?
            .is_some_and(|k| !k.is_empty()),
        private: llm::is_private_host(&s.base_url),
        id: s.id,
        name: s.name,
        base_url: s.base_url,
        used_by,
    })
}

fn read_error(e: Error) -> UiMessage {
    match e {
        Error::Secret(_) => UiMessage::new(Code::LlmKeyRead),
        other => user_error(&other),
    }
}

/// All servers, or only the one with the id `only`.
fn read_views(
    db: &Db,
    secrets: &dyn SecretStore,
    only: Option<i64>,
) -> Result<Vec<LlmServerView>, UiMessage> {
    db.read(|c| {
        let mut assigned = Vec::new();
        for task in TASKS {
            assigned.push((task, llm_servers::assignment(c, task)?));
        }
        let mut servers = llm_servers::list(c)?;
        servers.retain(|s| only.is_none_or(|id| s.id == id));
        servers
            .into_iter()
            .map(|s| view(secrets, &assigned, s))
            .collect()
    })
    .map_err(read_error)
}

pub(crate) fn read_servers(
    db: &Db,
    secrets: &dyn SecretStore,
) -> Result<Vec<LlmServerView>, UiMessage> {
    read_views(db, secrets, None)
}

fn read_server(db: &Db, secrets: &dyn SecretStore, id: i64) -> Result<LlmServerView, UiMessage> {
    read_views(db, secrets, Some(id))?
        .pop()
        .ok_or_else(|| UiMessage::new(Code::NotFound))
}

/// Adds the server and settles the keyring entry under its new `key_ref` (a leftover entry of
/// that name is deleted); when the key cannot be stored the server is not added.
pub(crate) fn apply_add_server(
    db: &Db,
    secrets: &dyn SecretStore,
    name: &str,
    base_url: &str,
    key: Option<String>,
) -> Result<LlmServerView, UiMessage> {
    let name = checked_name(name)?;
    let url = checked_url(base_url)?;
    let key = clean_key(key);
    let id = db
        .write(|tx| {
            let s = llm_servers::add(tx, name, &url, unix_now())?;
            settle_key(secrets, &s.key_ref, key.as_deref())?;
            Ok(s.id)
        })
        .map_err(server_error)?;
    read_server(db, secrets, id)
}

/// Changes name and URL; the key and the task assignments stay.
pub(crate) fn apply_update_server(
    db: &Db,
    secrets: &dyn SecretStore,
    id: i64,
    name: &str,
    base_url: &str,
) -> Result<LlmServerView, UiMessage> {
    let name = checked_name(name)?;
    let url = checked_url(base_url)?;
    db.write(|tx| llm_servers::update(tx, id, name, &url))
        .map_err(server_error)?;
    read_server(db, secrets, id)
}

/// `None` or an empty key deletes the stored key.
pub(crate) fn apply_set_server_key(
    db: &Db,
    secrets: &dyn SecretStore,
    id: i64,
    key: Option<String>,
) -> Result<(), UiMessage> {
    let server = db
        .read(|c| llm_servers::get(c, id)?.ok_or(Error::NotFound))
        .map_err(|e| user_error(&e))?;
    settle_key(secrets, &server.key_ref, clean_key(key).as_deref())
        .map_err(|_| UiMessage::new(Code::LlmKeyStore))
}

/// Refused while a task uses the server. After the row is deleted the keyring entry goes too;
/// when that fails the caller gets `LlmKeyDeleteFailed` although the server is gone.
pub(crate) fn apply_remove_server(
    db: &Db,
    secrets: &dyn SecretStore,
    id: i64,
) -> Result<(), UiMessage> {
    let removed = db
        .write(|tx| llm_servers::remove(tx, id))
        .map_err(|e| user_error(&e))?;
    match removed {
        Err(tasks) => {
            // Same order as `used_by`.
            let names: Vec<&str> = TASKS
                .iter()
                .filter(|t| tasks.contains(t))
                .map(|t| t.as_str())
                .collect();
            Err(UiMessage::new(Code::LlmServerInUse).with("tasks", names.join(", ")))
        }
        Ok(key_ref) => secrets
            .delete_secret(&key_ref)
            .map_err(|_| UiMessage::new(Code::LlmKeyDeleteFailed)),
    }
}

/// The server's URL and key with the given model, for listing the models and for the test.
fn server_endpoint(
    db: &Db,
    secrets: &dyn SecretStore,
    id: i64,
    model: String,
) -> Result<Endpoint, UiMessage> {
    let server = db
        .read(|c| llm_servers::get(c, id)?.ok_or(Error::NotFound))
        .map_err(|e| user_error(&e))?;
    let api_key = secrets
        .get_secret(&server.key_ref)
        .map_err(|_| UiMessage::new(Code::LlmKeyRead))?
        .filter(|k| !k.is_empty());
    Ok(Endpoint {
        base_url: server.base_url,
        model,
        api_key,
        no_thinking: false,
        max_tokens: None,
    })
}

pub(crate) async fn list_models_of(
    db: &Db,
    secrets: &Arc<dyn SecretStore>,
    id: i64,
) -> Result<Vec<String>, UiMessage> {
    let (d, s) = (db.clone(), secrets.clone());
    let ep = blocking_msg(move || server_endpoint(&d, s.as_ref(), id, String::new())).await?;
    llm::list_models(&ep).await.map_err(|e| e.message())
}

/// With a model one short question is asked of it (with `task` `spam` under the same answer
/// cap as the spam worker); without one only the model list is fetched.
pub(crate) async fn test_server(
    db: &Db,
    secrets: &Arc<dyn SecretStore>,
    id: i64,
    model: Option<String>,
    task: Option<String>,
) -> Result<UiMessage, UiMessage> {
    let Some(model) = model else {
        list_models_of(db, secrets, id).await?;
        return Ok(UiMessage::new(Code::LlmServerOk));
    };
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err(UiMessage::new(Code::LlmNeedModel));
    }
    let task: Option<Task> = task
        .map(|t| t.parse().map_err(|e| user_error(&e)))
        .transpose()?;
    let (d, s) = (db.clone(), secrets.clone());
    let mut ep = blocking_msg(move || server_endpoint(&d, s.as_ref(), id, model)).await?;
    // The spam task's request carries the cap the worker sends, so the test exercises it.
    if task == Some(Task::Spam) {
        ep.max_tokens = Some(spam::MAX_ANSWER_TOKENS);
    }
    llm::chat_capped(&ep, TEST_PROMPT, TEST_PROMPT, TEST_TIMEOUT)
        .await
        .map_err(|e| e.message())?;
    Ok(UiMessage::new(Code::LlmTestOk).with("model", ep.model))
}

pub(crate) fn read_tasks(db: &Db) -> Result<LlmTasks, UiMessage> {
    let task_view = |a: Option<Assignment>| {
        a.map(|a| TaskView {
            server_id: a.server_id,
            model: a.model,
            no_thinking: a.no_thinking,
        })
    };
    db.read(|c| {
        Ok(LlmTasks {
            style: task_view(llm_servers::assignment(c, Task::Style)?),
            spam: task_view(llm_servers::assignment(c, Task::Spam)?),
            char_budget: settings::get_style_char_budget(c)?,
        })
    })
    .map_err(|e| user_error(&e))
}

/// Both `server_id` and `model` `None` clears the task (clearing `spam` while a mailbox has the
/// filter on is allowed: the filter waits).
pub(crate) fn apply_set_task(
    db: &Db,
    task: &str,
    server_id: Option<i64>,
    model: Option<String>,
    no_thinking: bool,
) -> Result<(), UiMessage> {
    let task: Task = task.parse().map_err(|e| user_error(&e))?;
    let model = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let assignment = match (server_id, model) {
        (None, None) => None,
        (Some(server_id), Some(model)) => Some(Assignment {
            server_id,
            model,
            no_thinking,
        }),
        (Some(_), None) => return Err(UiMessage::new(Code::LlmNeedModel)),
        // A model without a server is not something the window sends.
        (None, Some(_)) => return Err(UiMessage::new(Code::Internal)),
    };
    db.write(|tx| llm_servers::assign(tx, task, assignment.as_ref()))
        .map_err(|e| match e {
            Error::Invalid(m) if m.starts_with("unknown server") => UiMessage::new(Code::NotFound),
            other => user_error(&other),
        })
}

pub(crate) fn apply_char_budget(db: &Db, value: u32) -> Result<(), UiMessage> {
    db.write(|tx| settings::set_style_char_budget(tx, value))
        .map_err(|e| match e {
            Error::Invalid(_) => UiMessage::new(Code::LlmBudget)
                .with("min", *settings::STYLE_CHAR_BUDGET_RANGE.start())
                .with("max", *settings::STYLE_CHAR_BUDGET_RANGE.end()),
            e => user_error(&e),
        })
}

#[tauri::command]
pub async fn list_llm_servers(state: State<'_, AppState>) -> Result<Vec<LlmServerView>, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || read_servers(&db, secrets.as_ref())).await
}

#[tauri::command]
pub async fn add_llm_server(
    name: String,
    base_url: String,
    key: Option<String>,
    state: State<'_, AppState>,
) -> Result<LlmServerView, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || apply_add_server(&db, secrets.as_ref(), &name, &base_url, key)).await
}

#[tauri::command]
pub async fn update_llm_server(
    id: i64,
    name: String,
    base_url: String,
    state: State<'_, AppState>,
) -> Result<LlmServerView, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || apply_update_server(&db, secrets.as_ref(), id, &name, &base_url)).await
}

#[tauri::command]
pub async fn set_llm_server_key(
    id: i64,
    key: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || apply_set_server_key(&db, secrets.as_ref(), id, key)).await
}

#[tauri::command]
pub async fn remove_llm_server(id: i64, state: State<'_, AppState>) -> Result<(), UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || apply_remove_server(&db, secrets.as_ref(), id)).await
}

#[tauri::command]
pub async fn list_llm_server_models(
    id: i64,
    state: State<'_, AppState>,
) -> Result<Vec<String>, UiMessage> {
    list_models_of(&state.db, &state.secrets, id).await
}

#[tauri::command]
pub async fn test_llm_server(
    id: i64,
    model: Option<String>,
    task: Option<String>,
    state: State<'_, AppState>,
) -> Result<UiMessage, UiMessage> {
    test_server(&state.db, &state.secrets, id, model, task).await
}

#[tauri::command]
pub async fn get_llm_tasks(state: State<'_, AppState>) -> Result<LlmTasks, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || read_tasks(&db)).await
}

#[tauri::command]
pub async fn set_llm_task(
    task: String,
    server_id: Option<i64>,
    model: Option<String>,
    no_thinking: bool,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_set_task(&db, &task, server_id, model, no_thinking)).await
}

#[tauri::command]
pub async fn set_style_char_budget(
    value: u32,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || apply_char_budget(&db, value)).await
}

#[cfg(test)]
mod tests {
    use mailbrain_core::db::llm_servers::{self, Assignment, Task};
    use mailbrain_core::i18n::message::{Code, UiMessage};
    use mailbrain_core::llm::mock::{Mock, Reply};
    use mailbrain_core::secrets::{MemoryStore, SecretStore};
    use mailbrain_core::{Db, Error};

    use super::*;

    /// Deleting a secret fails; everything else works.
    #[derive(Default)]
    struct StuckDelete(MemoryStore);

    impl SecretStore for StuckDelete {
        fn set_password(&self, id: i64, pw: &str) -> mailbrain_core::Result<()> {
            self.0.set_password(id, pw)
        }
        fn get_password(&self, id: i64) -> mailbrain_core::Result<Option<String>> {
            self.0.get_password(id)
        }
        fn delete_password(&self, id: i64) -> mailbrain_core::Result<()> {
            self.0.delete_password(id)
        }
        fn set_secret(&self, name: &str, value: &str) -> mailbrain_core::Result<()> {
            self.0.set_secret(name, value)
        }
        fn get_secret(&self, name: &str) -> mailbrain_core::Result<Option<String>> {
            self.0.get_secret(name)
        }
        fn delete_secret(&self, _: &str) -> mailbrain_core::Result<()> {
            Err(Error::Secret("stuck".into()))
        }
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

    fn key_ref(db: &Db, id: i64) -> String {
        db.read(|c| Ok(llm_servers::get(c, id)?.unwrap().key_ref))
            .unwrap()
    }

    #[test]
    fn add_update_remove_round_trip_with_the_key_under_its_key_ref() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(
            &db,
            &store,
            " Local ",
            " http://192.168.1.10:1234/v1/ ",
            Some(" sk-secret ".into()),
        )
        .unwrap();
        assert_eq!(v.name, "Local");
        assert_eq!(v.base_url, "http://192.168.1.10:1234/v1");
        assert!(v.has_key && v.private && v.used_by.is_empty());
        let kr = key_ref(&db, v.id);
        assert_eq!(kr, format!("llm-server-{}", v.id));
        assert_eq!(store.get_secret(&kr).unwrap().as_deref(), Some("sk-secret"));

        // Another URL keeps key and assignments.
        assign(&db, Task::Style, v.id, "m");
        let u = apply_update_server(&db, &store, v.id, "Cloud", "https://api.example.com").unwrap();
        assert_eq!(u.base_url, "https://api.example.com/v1");
        assert!(u.has_key && !u.private);
        assert_eq!(u.used_by, ["style"]);
        assert_eq!(store.get_secret(&kr).unwrap().as_deref(), Some("sk-secret"));

        // Removal is refused while a task uses it, then deletes row and key.
        assert_eq!(
            apply_remove_server(&db, &store, v.id).unwrap_err(),
            UiMessage::new(Code::LlmServerInUse).with("tasks", "style")
        );
        assert!(store.get_secret(&kr).unwrap().is_some());
        db.write(|c| llm_servers::assign(c, Task::Style, None))
            .unwrap();
        apply_remove_server(&db, &store, v.id).unwrap();
        assert_eq!(store.get_secret(&kr).unwrap(), None);
        assert!(read_servers(&db, &store).unwrap().is_empty());
        assert_eq!(
            apply_remove_server(&db, &store, v.id).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn removal_of_a_used_server_names_both_tasks() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", "http://localhost:1/v1", None).unwrap();
        assign(&db, Task::Spam, v.id, "m");
        assign(&db, Task::Style, v.id, "m");
        assert_eq!(
            apply_remove_server(&db, &store, v.id).unwrap_err(),
            UiMessage::new(Code::LlmServerInUse).with("tasks", "style, spam")
        );
        assert_eq!(
            read_servers(&db, &store).unwrap()[0].used_by,
            ["style", "spam"]
        );
    }

    #[test]
    fn the_key_of_the_migrated_server_is_read_from_llm_endpoint() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        store.set_secret("llm-endpoint", "sk-old").unwrap();
        db.write(|c| {
            c.execute(
                "INSERT INTO llm_servers (name, base_url, key_ref, created_at)
                 VALUES ('Server 1', 'http://localhost:1/v1', 'llm-endpoint', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let list = read_servers(&db, &store).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].has_key);
        apply_set_server_key(&db, &store, list[0].id, None).unwrap();
        assert_eq!(store.get_secret("llm-endpoint").unwrap(), None);
        assert!(!read_servers(&db, &store).unwrap()[0].has_key);
    }

    #[test]
    fn the_list_never_contains_a_key_and_the_key_can_be_set_and_deleted() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(
            &db,
            &store,
            "S",
            "http://localhost:1/v1",
            Some("sk-geheim".into()),
        )
        .unwrap();
        let json = serde_json::to_string(&read_servers(&db, &store).unwrap()).unwrap();
        assert!(!json.contains("sk-geheim"), "{json}");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut keys: Vec<&String> = value[0].as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["base_url", "has_key", "id", "name", "private", "used_by"]
        );

        apply_set_server_key(&db, &store, v.id, Some("".into())).unwrap();
        assert!(!read_servers(&db, &store).unwrap()[0].has_key);
        apply_set_server_key(&db, &store, v.id, Some(" sk-2 ".into())).unwrap();
        assert_eq!(
            store.get_secret(&key_ref(&db, v.id)).unwrap().as_deref(),
            Some("sk-2")
        );
        apply_set_server_key(&db, &store, v.id, None).unwrap();
        assert!(!read_servers(&db, &store).unwrap()[0].has_key);
        assert_eq!(
            apply_set_server_key(&db, &store, 999, None).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn adding_settles_the_keyring_entry_under_the_new_key_ref() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        // A leftover entry under the name the next server will get must not survive.
        store.set_secret("llm-server-1", "sk-leftover").unwrap();
        let v = apply_add_server(&db, &store, "S", "http://localhost:1/v1", None).unwrap();
        assert_eq!(v.id, 1);
        assert!(!v.has_key);
        assert_eq!(store.get_secret("llm-server-1").unwrap(), None);
        // An empty key counts as none.
        store.set_secret("llm-server-2", "sk-leftover").unwrap();
        let w =
            apply_add_server(&db, &store, "T", "http://localhost:1/v1", Some("  ".into())).unwrap();
        assert!(!w.has_key);
        assert_eq!(store.get_secret("llm-server-2").unwrap(), None);
    }

    #[test]
    fn a_key_that_cannot_be_stored_leaves_no_server_behind() {
        struct NoSet;
        impl SecretStore for NoSet {
            fn set_password(&self, _: i64, _: &str) -> mailbrain_core::Result<()> {
                Ok(())
            }
            fn get_password(&self, _: i64) -> mailbrain_core::Result<Option<String>> {
                Ok(None)
            }
            fn delete_password(&self, _: i64) -> mailbrain_core::Result<()> {
                Ok(())
            }
            fn set_secret(&self, _: &str, _: &str) -> mailbrain_core::Result<()> {
                Err(Error::Secret("no".into()))
            }
            fn get_secret(&self, _: &str) -> mailbrain_core::Result<Option<String>> {
                Ok(None)
            }
            fn delete_secret(&self, _: &str) -> mailbrain_core::Result<()> {
                Ok(())
            }
        }
        let db = Db::open_in_memory().unwrap();
        assert_eq!(
            apply_add_server(&db, &NoSet, "S", "http://localhost:1/v1", Some("k".into()))
                .unwrap_err(),
            UiMessage::new(Code::LlmKeyStore)
        );
        assert!(db.read(llm_servers::list).unwrap().is_empty());
    }

    #[test]
    fn a_failed_key_deletion_is_reported_after_the_row_is_gone() {
        let db = Db::open_in_memory().unwrap();
        let store = StuckDelete::default();
        let v = apply_add_server(
            &db,
            &store.0,
            "S",
            "http://localhost:1/v1",
            Some("k".into()),
        )
        .unwrap();
        assert_eq!(
            apply_remove_server(&db, &store, v.id).unwrap_err(),
            UiMessage::new(Code::LlmKeyDeleteFailed)
        );
        assert!(db.read(llm_servers::list).unwrap().is_empty());
    }

    #[test]
    fn urls_and_names_are_checked() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let add = |name: &str, url: &str| apply_add_server(&db, &store, name, url, None);
        assert_eq!(
            add("S", "kaputt").unwrap_err(),
            UiMessage::new(Code::LlmUrlExample)
        );
        assert_eq!(
            add("S", "").unwrap_err(),
            UiMessage::new(Code::LlmUrlExample)
        );
        assert_eq!(
            add("  ", "http://a/v1").unwrap_err(),
            UiMessage::new(Code::NoName)
        );
        assert_eq!(
            add(&"x".repeat(61), "http://a/v1").unwrap_err(),
            UiMessage::new(Code::NameTooLong)
        );
        let a = add("Local", "http://a/v1").unwrap();
        assert_eq!(
            add("LOCAL", "http://b/v1").unwrap_err(),
            UiMessage::new(Code::LlmServerNameTaken)
        );
        let b = add("Other", "http://b/v1").unwrap();
        assert_eq!(
            apply_update_server(&db, &store, b.id, "local", "http://b/v1").unwrap_err(),
            UiMessage::new(Code::LlmServerNameTaken)
        );
        assert_eq!(
            apply_update_server(&db, &store, a.id, "Local", "nope").unwrap_err(),
            UiMessage::new(Code::LlmUrlExample)
        );
        assert_eq!(
            apply_update_server(&db, &store, 999, "X", "http://a/v1").unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        assert_eq!(read_servers(&db, &store).unwrap().len(), 2);
    }

    #[test]
    fn tasks_are_assigned_cleared_and_checked() {
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", "http://localhost:1/v1", None).unwrap();
        let t = read_tasks(&db).unwrap();
        assert_eq!((t.style, t.spam, t.char_budget), (None, None, 30_000));

        apply_set_task(&db, "style", Some(v.id), Some(" big ".into()), true).unwrap();
        apply_set_task(&db, "spam", Some(v.id), Some("small".into()), false).unwrap();
        let t = read_tasks(&db).unwrap();
        assert_eq!(
            t.style,
            Some(TaskView {
                server_id: v.id,
                model: "big".into(),
                no_thinking: true
            })
        );
        assert_eq!(
            t.spam,
            Some(TaskView {
                server_id: v.id,
                model: "small".into(),
                no_thinking: false
            })
        );
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(json["style"]["server_id"], v.id);
        assert_eq!(json["char_budget"], 30_000);

        // Unknown server, unknown task, missing or empty model, half an assignment.
        let e = |r: Result<(), UiMessage>| r.unwrap_err();
        assert_eq!(
            e(apply_set_task(
                &db,
                "spam",
                Some(999),
                Some("m".into()),
                false
            )),
            UiMessage::new(Code::NotFound)
        );
        assert_eq!(
            e(apply_set_task(
                &db,
                "other",
                Some(v.id),
                Some("m".into()),
                false
            ))
            .code,
            Code::Internal
        );
        for model in [None, Some("  ".to_string())] {
            assert_eq!(
                e(apply_set_task(&db, "spam", Some(v.id), model, false)),
                UiMessage::new(Code::LlmNeedModel)
            );
        }
        assert_eq!(
            e(apply_set_task(&db, "spam", None, Some("m".into()), false)).code,
            Code::Internal
        );
        assert_eq!(read_tasks(&db).unwrap().spam.unwrap().model, "small");

        // Both None clears.
        apply_set_task(&db, "spam", None, None, false).unwrap();
        assert_eq!(read_tasks(&db).unwrap().spam, None);
        assert!(read_tasks(&db).unwrap().style.is_some());
    }

    #[test]
    fn the_style_character_budget_is_its_own_setting() {
        let db = Db::open_in_memory().unwrap();
        apply_char_budget(&db, 50_000).unwrap();
        assert_eq!(read_tasks(&db).unwrap().char_budget, 50_000);
        assert_eq!(
            apply_char_budget(&db, 10).unwrap_err(),
            UiMessage::new(Code::LlmBudget)
                .with("min", 5_000)
                .with("max", 200_000)
        );
        assert_eq!(read_tasks(&db).unwrap().char_budget, 50_000);
    }

    fn shared(store: MemoryStore) -> Arc<dyn SecretStore> {
        Arc::new(store)
    }

    #[tokio::test]
    async fn listing_and_testing_use_the_server_its_key_and_the_given_model() {
        let mock = Mock::start(Reply::json(r#"{"data":[{"id":"b"},{"id":"a"}]}"#)).await;
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", &mock.base_url, Some("sk-x".into())).unwrap();
        let secrets = shared(store);
        assert_eq!(
            list_models_of(&db, &secrets, v.id).await.unwrap(),
            ["a", "b"]
        );
        // Without a model only the listing is tried.
        assert_eq!(
            test_server(&db, &secrets, v.id, None, None).await.unwrap(),
            UiMessage::new(Code::LlmServerOk)
        );
        assert!(
            mock.requests().iter().all(|r| r.contains("GET")),
            "{:?}",
            mock.requests()
        );
        assert_eq!(
            list_models_of(&db, &secrets, 999).await.unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[tokio::test]
    async fn testing_with_a_model_asks_the_model() {
        let mock = Mock::start(Reply::chat("OK")).await;
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", &mock.base_url, None).unwrap();
        let secrets = shared(store);
        assert_eq!(
            test_server(&db, &secrets, v.id, Some("qwen".into()), None)
                .await
                .unwrap(),
            UiMessage::new(Code::LlmTestOk).with("model", "qwen")
        );
        let req = mock.requests().join("\n");
        assert!(req.contains("POST") && req.contains("qwen"), "{req}");
        assert_eq!(
            test_server(&db, &secrets, v.id, Some("  ".into()), None)
                .await
                .unwrap_err(),
            UiMessage::new(Code::LlmNeedModel)
        );
    }

    #[tokio::test]
    async fn the_spam_test_carries_the_answer_cap_the_worker_sends() {
        let mock = Mock::start(Reply::chat("OK")).await;
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", &mock.base_url, None).unwrap();
        let secrets = shared(store);
        for task in [None, Some("style")] {
            test_server(&db, &secrets, v.id, Some("m".into()), task.map(Into::into))
                .await
                .unwrap();
        }
        test_server(&db, &secrets, v.id, Some("m".into()), Some("spam".into()))
            .await
            .unwrap();
        let reqs = mock.requests();
        assert!(!reqs[0].contains("max_tokens"), "{}", reqs[0]);
        assert!(!reqs[1].contains("max_tokens"), "{}", reqs[1]);
        assert!(reqs[2].contains("\"max_tokens\":2000"), "{}", reqs[2]);
        // An unknown task is refused.
        assert!(
            test_server(&db, &secrets, v.id, Some("m".into()), Some("x".into()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn the_spam_test_repeats_without_the_cap_when_the_server_refuses_it() {
        let mock = Mock::start(Reply::RefusesCap {
            content: "OK".into(),
        })
        .await;
        let db = Db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        let v = apply_add_server(&db, &store, "S", &mock.base_url, None).unwrap();
        let secrets = shared(store);
        assert_eq!(
            test_server(&db, &secrets, v.id, Some("m".into()), Some("spam".into()))
                .await
                .unwrap(),
            UiMessage::new(Code::LlmTestOk).with("model", "m")
        );
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert!(!reqs[1].contains("max_tokens"), "{}", reqs[1]);
    }
}
