//! Language model servers and the server and model each task uses. The API key of a server
//! lives in the keyring under `key_ref`, never in the database.

use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension};

use crate::{Error, Result};

pub const NAME_MAX_CHARS: usize = 60;
/// Message of the `Error::Invalid` for a name another server already has.
pub const NAME_TAKEN: &str = "server name already used";

/// What a model is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Style,
    Spam,
}

impl Task {
    pub fn as_str(self) -> &'static str {
        match self {
            Task::Style => "style",
            Task::Spam => "spam",
        }
    }
}

impl FromStr for Task {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "style" => Ok(Task::Style),
            "spam" => Ok(Task::Spam),
            other => Err(Error::Invalid(format!("task: {other}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Server {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    /// Name of the keyring entry holding the API key.
    pub key_ref: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub server_id: i64,
    pub model: String,
    pub no_thinking: bool,
}

/// Everything needed to call the model of a task.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEndpoint {
    pub server_id: i64,
    pub base_url: String,
    pub model: String,
    pub no_thinking: bool,
    pub key_ref: String,
}

fn server_from_row(r: &rusqlite::Row) -> rusqlite::Result<Server> {
    Ok(Server {
        id: r.get(0)?,
        name: r.get(1)?,
        base_url: r.get(2)?,
        key_ref: r.get(3)?,
    })
}

const SERVER_COLS: &str = "id, name, base_url, key_ref";

pub fn list(c: &Connection) -> Result<Vec<Server>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {SERVER_COLS} FROM llm_servers ORDER BY id"
    ))?;
    let rows = stmt
        .query_map([], server_from_row)?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

pub fn get(c: &Connection, id: i64) -> Result<Option<Server>> {
    Ok(c.query_row(
        &format!("SELECT {SERVER_COLS} FROM llm_servers WHERE id = ?1"),
        [id],
        server_from_row,
    )
    .optional()?)
}

/// The trimmed name, 1 to 60 characters and not used by another server (case ignored).
fn checked_name(c: &Connection, name: &str, own_id: i64) -> Result<String> {
    let name = name.trim();
    let len = name.chars().count();
    if len == 0 || len > NAME_MAX_CHARS {
        return Err(Error::Invalid(format!("server name length: {len}")));
    }
    let taken: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM llm_servers WHERE name = ?1 COLLATE NOCASE AND id <> ?2)",
        params![name, own_id],
        |r| r.get(0),
    )?;
    if taken {
        return Err(Error::Invalid(NAME_TAKEN.to_string()));
    }
    Ok(name.to_string())
}

pub fn add(c: &Connection, name: &str, base_url: &str, now: i64) -> Result<Server> {
    let name = checked_name(c, name, 0)?;
    // The key name derives from the id, which exists only after the insert: the placeholder is
    // unique per row (the id is not known yet) and replaced at once.
    c.execute(
        "INSERT INTO llm_servers (name, base_url, key_ref, created_at)
         VALUES (?1, ?2, 'pending-' || (SELECT COALESCE(MAX(id), 0) + 1 FROM llm_servers), ?3)",
        params![name, base_url.trim(), now],
    )?;
    let id = c.last_insert_rowid();
    c.execute(
        "UPDATE llm_servers SET key_ref = ?2 WHERE id = ?1",
        params![id, format!("llm-server-{id}")],
    )?;
    get(c, id)?.ok_or(Error::NotFound)
}

/// Changes name and URL; `key_ref` and the task models stay.
pub fn update(c: &Connection, id: i64, name: &str, base_url: &str) -> Result<()> {
    let name = checked_name(c, name, id)?;
    let n = c.execute(
        "UPDATE llm_servers SET name = ?2, base_url = ?3 WHERE id = ?1",
        params![id, name, base_url.trim()],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// `Ok(Err(tasks))` when tasks still use the server (nothing is deleted); `Ok(Ok(key_ref))`
/// after deleting, so the caller can delete the keyring entry.
pub fn remove(c: &Connection, id: i64) -> Result<std::result::Result<String, Vec<Task>>> {
    let tasks: Vec<Task> = c
        .prepare("SELECT task FROM llm_tasks WHERE server_id = ?1 ORDER BY task")?
        .query_map([id], |r| r.get::<_, String>(0))?
        .map(|t| t?.parse())
        .collect::<Result<_>>()?;
    if !tasks.is_empty() {
        return Ok(Err(tasks));
    }
    let key_ref: String = c
        .query_row("SELECT key_ref FROM llm_servers WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or(Error::NotFound)?;
    c.execute("DELETE FROM llm_servers WHERE id = ?1", [id])?;
    Ok(Ok(key_ref))
}

pub fn assignment(c: &Connection, task: Task) -> Result<Option<Assignment>> {
    Ok(c.query_row(
        "SELECT server_id, model, no_thinking <> 0 FROM llm_tasks WHERE task = ?1",
        [task.as_str()],
        |r| {
            Ok(Assignment {
                server_id: r.get(0)?,
                model: r.get(1)?,
                no_thinking: r.get(2)?,
            })
        },
    )
    .optional()?)
}

/// `None` clears the task; otherwise the server must exist and the model is not empty.
pub fn assign(c: &Connection, task: Task, a: Option<&Assignment>) -> Result<()> {
    let Some(a) = a else {
        c.execute("DELETE FROM llm_tasks WHERE task = ?1", [task.as_str()])?;
        return Ok(());
    };
    let model = a.model.trim();
    if model.is_empty() {
        return Err(Error::Invalid("model is empty".to_string()));
    }
    if get(c, a.server_id)?.is_none() {
        return Err(Error::Invalid(format!("unknown server: {}", a.server_id)));
    }
    c.execute(
        "INSERT INTO llm_tasks (task, server_id, model, no_thinking) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(task) DO UPDATE SET server_id = excluded.server_id,
           model = excluded.model, no_thinking = excluded.no_thinking",
        params![task.as_str(), a.server_id, model, a.no_thinking],
    )?;
    Ok(())
}

pub fn endpoint_for(c: &Connection, task: Task) -> Result<Option<TaskEndpoint>> {
    Ok(c.query_row(
        "SELECT t.server_id, s.base_url, t.model, t.no_thinking <> 0, s.key_ref
         FROM llm_tasks t JOIN llm_servers s ON s.id = t.server_id WHERE t.task = ?1",
        [task.as_str()],
        |r| {
            Ok(TaskEndpoint {
                server_id: r.get(0)?,
                base_url: r.get(1)?,
                model: r.get(2)?,
                no_thinking: r.get(3)?,
                key_ref: r.get(4)?,
            })
        },
    )
    .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn asg(server_id: i64, model: &str, no_thinking: bool) -> Assignment {
        Assignment {
            server_id,
            model: model.to_string(),
            no_thinking,
        }
    }

    #[test]
    fn add_list_get_update() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            assert!(list(c)?.is_empty());
            let a = add(c, "  Local  ", " http://a/v1 ", 5)?;
            let b = add(c, "Cloud", "http://b/v1", 6)?;
            assert_eq!(a.name, "Local");
            assert_eq!(a.base_url, "http://a/v1");
            assert_eq!(a.key_ref, format!("llm-server-{}", a.id));
            assert_ne!(a.key_ref, b.key_ref);
            assert_eq!(list(c)?, vec![a.clone(), b.clone()]);
            assert_eq!(get(c, b.id)?, Some(b.clone()));
            assert_eq!(get(c, 999)?, None);
            update(c, a.id, "Local 2", "http://a2/v1")?;
            let a2 = get(c, a.id)?.unwrap();
            assert_eq!(a2.name, "Local 2");
            assert_eq!(a2.base_url, "http://a2/v1");
            assert_eq!(a2.key_ref, a.key_ref);
            // keeping the own name (even in another case) is allowed
            update(c, a.id, "LOCAL 2", "http://a2/v1")?;
            assert!(matches!(update(c, 999, "x", "u"), Err(Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ids_and_key_names_are_never_reused() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "A", "http://a", 1)?;
            assert!(remove(c, a.id)?.is_ok());
            let b = add(c, "B", "http://b", 1)?;
            assert_ne!(a.id, b.id);
            assert_ne!(a.key_ref, b.key_ref);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn names_are_checked() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a = add(c, "Local", "http://a", 1)?;
            let b = add(c, "Other", "http://b", 1)?;
            for bad in ["", "   ", "local", " LOCAL ", &"x".repeat(61)] {
                assert!(
                    matches!(add(c, bad, "u", 1), Err(Error::Invalid(_))),
                    "{bad}"
                );
            }
            assert!(matches!(
                update(c, b.id, "lOCAL", "u"),
                Err(Error::Invalid(_))
            ));
            assert!(matches!(update(c, a.id, "", "u"), Err(Error::Invalid(_))));
            add(c, &"x".repeat(60), "u", 1)?;
            assert_eq!(list(c)?.len(), 3);
            // the database refuses a duplicate on its own as well
            let dup = c.execute(
                "INSERT INTO llm_servers (name, base_url, key_ref, created_at)
                 VALUES ('LOCAL', 'u', 'k', 1)",
                [],
            );
            assert!(dup.is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn remove_refuses_used_servers_and_returns_the_key_name_of_unused_ones() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let used = add(c, "Used", "http://a", 1)?;
            let free = add(c, "Free", "http://b", 1)?;
            assign(c, Task::Spam, Some(&asg(used.id, "m", false)))?;
            assign(c, Task::Style, Some(&asg(used.id, "m", false)))?;
            assert_eq!(remove(c, used.id)?, Err(vec![Task::Spam, Task::Style]));
            assert_eq!(list(c)?.len(), 2);
            assert_eq!(remove(c, free.id)?, Ok(free.key_ref));
            assert_eq!(list(c)?.len(), 1);
            assign(c, Task::Spam, None)?;
            assign(c, Task::Style, None)?;
            assert_eq!(remove(c, used.id)?, Ok(used.key_ref));
            assert!(matches!(remove(c, used.id), Err(Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn assign_checks_and_endpoint_for_joins() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let s = add(c, "Local", "http://a/v1", 1)?;
            assert_eq!(assignment(c, Task::Spam)?, None);
            assert_eq!(endpoint_for(c, Task::Spam)?, None);
            assert!(matches!(
                assign(c, Task::Spam, Some(&asg(999, "m", false))),
                Err(Error::Invalid(_))
            ));
            for bad in ["", "  "] {
                assert!(matches!(
                    assign(c, Task::Spam, Some(&asg(s.id, bad, false))),
                    Err(Error::Invalid(_))
                ));
            }
            assign(c, Task::Spam, Some(&asg(s.id, " qwen ", true)))?;
            assign(c, Task::Style, Some(&asg(s.id, "big", false)))?;
            assert_eq!(assignment(c, Task::Spam)?, Some(asg(s.id, "qwen", true)));
            assert_eq!(
                endpoint_for(c, Task::Spam)?,
                Some(TaskEndpoint {
                    server_id: s.id,
                    base_url: "http://a/v1".to_string(),
                    model: "qwen".to_string(),
                    no_thinking: true,
                    key_ref: s.key_ref.clone(),
                })
            );
            // reassigning replaces
            assign(c, Task::Spam, Some(&asg(s.id, "other", false)))?;
            assert_eq!(assignment(c, Task::Spam)?, Some(asg(s.id, "other", false)));
            assert_eq!(endpoint_for(c, Task::Style)?.unwrap().model, "big");
            assign(c, Task::Spam, None)?;
            assert_eq!(endpoint_for(c, Task::Spam)?, None);
            assert!(endpoint_for(c, Task::Style)?.is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn task_names() {
        assert_eq!("style".parse::<Task>().unwrap(), Task::Style);
        assert_eq!("spam".parse::<Task>().unwrap(), Task::Spam);
        assert!("x".parse::<Task>().is_err());
        assert_eq!(Task::Style.as_str(), "style");
        assert_eq!(Task::Spam.as_str(), "spam");
    }
}
