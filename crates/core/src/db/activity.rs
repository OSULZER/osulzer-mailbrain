//! Append-only log of MCP tool calls.

use rusqlite::{Connection, OptionalExtension};

use crate::i18n::message::UiMessage;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Read,
    Write,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Read => "read",
            Kind::Write => "write",
        }
    }
}

impl std::str::FromStr for Kind {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "read" => Ok(Kind::Read),
            "write" => Ok(Kind::Write),
            other => Err(Error::Invalid(format!("activity kind: {other}"))),
        }
    }
}

pub struct NewActivity<'a> {
    pub ts: i64,
    pub client_id: Option<i64>,
    pub client_name: &'a str,
    pub tool: &'a str,
    pub kind: Kind,
    pub account_id: Option<i64>,
    pub message_id: Option<i64>,
    pub params: &'a serde_json::Value,
    pub ok: bool,
    pub result: &'a UiMessage,
    /// Data to reverse the action later (moves, flag changes, trash); stored as is.
    pub undo: Option<&'a serde_json::Value>,
}

/// `client_name` of rows the user writes in the app (undo, mark all processed). The empty
/// string: a client name is trimmed and at least one character long (`clients::create`), so
/// no client can collide with it. The window shows it translated; rows from before it was a
/// sentinel say "Benutzer".
pub const CLIENT_USER: &str = "";

/// `client_name` of rows the app writes itself (style generation); not an agent's action.
pub const CLIENT_APP: &str = "Mailbrain";

pub const PARAMS_MAX: usize = 2000;
pub const RESULT_MAX: usize = 300;

#[derive(serde::Serialize, Debug, Clone, PartialEq)]
pub struct ActivityEntry {
    pub id: i64,
    pub ts: i64,
    pub client_name: String,
    pub tool: String,
    pub kind: Kind,
    pub account_id: Option<i64>,
    pub message_id: Option<i64>,
    pub params_json: String,
    pub ok: bool,
    pub result: UiMessage,
    pub message_subject: Option<String>,
    pub message_from: Option<String>,
    /// Undo data present, not yet undone, and younger than `UNDO_WINDOW_SECS`.
    pub undo_available: bool,
    /// A successful undo row refers to this entry.
    pub undone: bool,
}

const MASK: &str = "***";
const MAX_LIST: u32 = 200;

fn is_secret_key(key: &str) -> bool {
    ["token", "password", "authorization"]
        .iter()
        .any(|k| key.eq_ignore_ascii_case(k))
}

/// Copy of `v` with the value of every secret key replaced, at any depth.
fn mask_secrets(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, val)| {
                    let val = if is_secret_key(k) {
                        Value::String(MASK.into())
                    } else {
                        mask_secrets(val)
                    };
                    (k.clone(), val)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(mask_secrets).collect()),
        other => other.clone(),
    }
}

fn cut(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Copy of the message with every text in its params (at any depth) cut to `RESULT_MAX`
/// chars; the message itself stays valid JSON.
fn cut_texts(v: &mut serde_json::Value) {
    use serde_json::Value;
    match v {
        Value::String(s) if s.chars().count() > RESULT_MAX => *s = cut(s, RESULT_MAX),
        Value::Object(map) => map.values_mut().for_each(cut_texts),
        Value::Array(items) => items.iter_mut().for_each(cut_texts),
        _ => {}
    }
}

fn stored_result(m: &UiMessage) -> String {
    let mut v = serde_json::to_value(m).expect("a message serializes");
    cut_texts(&mut v);
    v.to_string()
}

/// Stores one entry. `params` is masked and cut to `PARAMS_MAX` chars (so the
/// stored text may be truncated JSON), every text inside `result` is cut to `RESULT_MAX`
/// chars (the stored message stays valid JSON).
pub fn append(c: &Connection, a: &NewActivity) -> Result<i64> {
    let params = serde_json::to_string(&mask_secrets(a.params))
        .map_err(|e| Error::Invalid(format!("params: {e}")))?;
    let undo = a
        .undo
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| Error::Invalid(format!("undo: {e}")))?;
    c.execute(
        "INSERT INTO activity_log (ts, client_id, client_name, tool, kind, account_id,
                                   message_id, params_json, ok, result, undo_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            a.ts,
            a.client_id,
            a.client_name,
            a.tool,
            a.kind.as_str(),
            a.account_id,
            a.message_id,
            cut(&params, PARAMS_MAX),
            a.ok,
            stored_result(a.result),
            undo,
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// Seconds an action stays undoable.
pub const UNDO_WINDOW_SECS: i64 = 7 * 24 * 3600;

const UNDONE_EXPR: &str = "EXISTS (SELECT 1 FROM activity_log u
                                   WHERE u.tool = 'undo' AND u.ok = 1
                                     AND CASE WHEN u.tool = 'undo' AND json_valid(u.params_json)
                                              THEN json_extract(u.params_json, '$.undo_of') END = a.id)";

fn query_entries(
    c: &Connection,
    where_sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<(ActivityEntry, Option<String>)>> {
    let sql = format!(
        "SELECT a.id, a.ts, a.client_name, a.tool, a.kind, a.account_id, a.message_id,
                a.params_json, a.ok, a.result, m.subject,
                CASE WHEN m.id IS NULL THEN NULL
                     WHEN m.from_name IS NOT NULL AND m.from_addr IS NOT NULL
                          THEN m.from_name || ' <' || m.from_addr || '>'
                     ELSE COALESCE(m.from_name, m.from_addr) END,
                {UNDONE_EXPR}, a.undo_json, a.ts >= ?1 - {UNDO_WINDOW_SECS}
         FROM activity_log a LEFT JOIN messages m ON m.id = a.message_id
         WHERE {where_sql}"
    );
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(args, |r| {
        let kind: String = r.get(4)?;
        let undone: bool = r.get(12)?;
        let undo: Option<String> = r.get(13)?;
        let fresh: bool = r.get(14)?;
        Ok((
            ActivityEntry {
                id: r.get(0)?,
                ts: r.get(1)?,
                client_name: r.get(2)?,
                tool: r.get(3)?,
                kind: Kind::Read,
                account_id: r.get(5)?,
                message_id: r.get(6)?,
                params_json: r.get(7)?,
                ok: r.get(8)?,
                result: UiMessage::from_stored(&r.get::<_, String>(9)?),
                message_subject: r.get(10)?,
                message_from: r.get(11)?,
                undo_available: undo.is_some() && fresh && !undone,
                undone,
            },
            kind,
            undo,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut entry, kind, undo) = row?;
        entry.kind = kind.parse()?;
        out.push((entry, undo));
    }
    Ok(out)
}

/// Newest first (`id DESC`); `before_id` pages, `limit` is capped at 200. `now` (unix
/// seconds) decides whether an action is still inside the undo window.
pub fn list(
    c: &Connection,
    kind: Option<Kind>,
    before_id: Option<i64>,
    limit: u32,
    now: i64,
) -> Result<Vec<ActivityEntry>> {
    let rows = query_entries(
        c,
        "(?2 IS NULL OR a.kind = ?2) AND (?3 IS NULL OR a.id < ?3)
         ORDER BY a.id DESC LIMIT ?4",
        &[
            &now,
            &kind.map(Kind::as_str),
            &before_id,
            &limit.min(MAX_LIST),
        ],
    )?;
    Ok(rows.into_iter().map(|(e, _)| e).collect())
}

/// How many actions of agents (rows with a client name, not the user's or the app's own) are newer than
/// `seen_id`; `None` counts all of them.
pub fn count_agent_since(c: &Connection, seen_id: Option<i64>) -> Result<u32> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM activity_log
         WHERE id > ?1 AND client_name NOT IN (?2, ?3, 'Benutzer')",
        rusqlite::params![seen_id.unwrap_or(0), CLIENT_USER, CLIENT_APP],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// One entry together with the undo data stored with it.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityDetail {
    pub entry: ActivityEntry,
    pub undo: Option<serde_json::Value>,
}

pub fn get(c: &Connection, id: i64, now: i64) -> Result<ActivityDetail> {
    let (entry, undo) = query_entries(c, "a.id = ?2", &[&now, &id])?
        .into_iter()
        .next()
        .ok_or(Error::NotFound)?;
    let undo = undo
        .map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|e| Error::Invalid(format!("undo data: {e}")))?;
    Ok(ActivityDetail { entry, undo })
}

/// The id of the (successful) undo row for activity `id`, if there is one.
pub fn undo_of(c: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT id FROM activity_log
         WHERE tool = 'undo' AND ok = 1
           AND CASE WHEN tool = 'undo' AND json_valid(params_json)
                    THEN json_extract(params_json, '$.undo_of') END = ?1
         ORDER BY id LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use serde_json::json;

    const NOW: i64 = 1_000_000;
    const WEEK: i64 = 7 * 24 * 3600;

    fn write_act<'a>(
        ts: i64,
        tool: &'a str,
        params: &'a serde_json::Value,
        undo: Option<&'a serde_json::Value>,
    ) -> NewActivity<'a> {
        NewActivity {
            tool,
            kind: Kind::Write,
            undo,
            ..act(ts, Kind::Write, None, params, "ok")
        }
    }

    #[test]
    fn count_agent_since_skips_the_users_own_rows_and_seen_ones() {
        let db = Db::open_in_memory().unwrap();
        let none = json!({});
        let (a, b) = db
            .write(|tx| {
                let a = append(tx, &write_act(NOW, "move_email", &none, None))?;
                let b = append(tx, &write_act(NOW, "set_flags", &none, None))?;
                for name in [CLIENT_USER, CLIENT_APP, "Benutzer"] {
                    append(
                        tx,
                        &NewActivity {
                            client_name: name,
                            ..write_act(NOW, "undo", &none, None)
                        },
                    )?;
                }
                Ok((a, b))
            })
            .unwrap();
        assert_eq!(db.read(|c| count_agent_since(c, None)).unwrap(), 2);
        assert_eq!(db.read(|c| count_agent_since(c, Some(a))).unwrap(), 1);
        assert_eq!(db.read(|c| count_agent_since(c, Some(b))).unwrap(), 0);
    }

    #[test]
    fn undo_flags_available_undone_and_expired() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let undo = json!({"op": "move", "from": 1});
            let none = json!({});
            let fresh = append(tx, &write_act(NOW - 10, "move_email", &none, Some(&undo)))?;
            let edge = append(tx, &write_act(NOW - WEEK, "move_email", &none, Some(&undo)))?;
            let old = append(
                tx,
                &write_act(NOW - WEEK - 1, "move_email", &none, Some(&undo)),
            )?;
            let no_undo = append(tx, &write_act(NOW - 5, "send_email", &none, None))?;
            let to_undo = append(tx, &write_act(NOW - 20, "set_flags", &none, Some(&undo)))?;
            let flags = |id: i64| -> (bool, bool) {
                let e = list(tx, None, None, 50, NOW)
                    .unwrap()
                    .into_iter()
                    .find(|e| e.id == id)
                    .unwrap();
                (e.undo_available, e.undone)
            };
            assert_eq!(flags(fresh), (true, false));
            assert_eq!(flags(edge), (true, false));
            assert_eq!(flags(old), (false, false));
            assert_eq!(flags(no_undo), (false, false));
            assert_eq!(flags(to_undo), (true, false));
            assert_eq!(undo_of(tx, to_undo)?, None);

            let p = json!({ "undo_of": to_undo });
            let u = append(tx, &write_act(NOW - 1, "undo", &p, None))?;
            assert_eq!(undo_of(tx, to_undo)?, Some(u));
            assert_eq!(flags(to_undo), (false, true));
            assert_eq!(flags(fresh), (true, false));
            // an old action that was undone is "undone" too, not merely expired
            let p = json!({ "undo_of": old });
            append(tx, &write_act(NOW - 1, "undo", &p, None))?;
            assert_eq!(flags(old), (false, true));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn truncated_params_json_does_not_break_list_get_or_undo_of() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let big = json!({ "q": "ä".repeat(5000) });
            let none = json!({});
            let first = append(tx, &write_act(NOW - 1, "move_email", &none, None))?;
            let long = append(tx, &write_act(NOW - 1, "create_draft", &big, None))?;
            let p = json!({ "undo_of": first });
            let u = append(tx, &write_act(NOW - 1, "undo", &p, None))?;
            let all = list(tx, None, None, 50, NOW)?;
            assert_eq!(all.len(), 3);
            assert!(all.iter().find(|e| e.id == first).unwrap().undone);
            assert!(!all.iter().find(|e| e.id == long).unwrap().undone);
            assert!(get(tx, long, NOW).is_ok());
            assert_eq!(undo_of(tx, first)?, Some(u));
            assert_eq!(undo_of(tx, long)?, None);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn get_returns_entry_and_undo_data() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let undo = json!({"op": "flags", "set": ["\\Seen"]});
            let p = json!({"message_id": 3});
            let id = append(tx, &write_act(NOW - 1, "set_flags", &p, Some(&undo)))?;
            let plain = append(tx, &write_act(NOW - 1, "send_email", &p, None))?;
            let d = get(tx, id, NOW)?;
            assert_eq!(d.entry.id, id);
            assert_eq!(d.entry.tool, "set_flags");
            assert!(d.entry.undo_available);
            assert_eq!(d.undo, Some(undo));
            assert_eq!(get(tx, plain, NOW)?.undo, None);
            assert!(matches!(get(tx, 999, NOW), Err(crate::Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn undo_lookup_uses_the_expression_index() {
        let db = Db::open_in_memory().unwrap();
        db.read(|c| {
            let plan: Vec<String> = c
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT id FROM activity_log
                     WHERE tool = 'undo' AND CASE WHEN tool = 'undo' AND json_valid(params_json)
                          THEN json_extract(params_json, '$.undo_of') END = 5",
                )?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<std::result::Result<_, _>>()?;
            assert!(
                plan.iter().any(|p| p.contains("activity_undo_of")),
                "{plan:?}"
            );
            Ok(())
        })
        .unwrap();
    }

    fn act<'a>(
        ts: i64,
        kind: Kind,
        message_id: Option<i64>,
        params: &'a serde_json::Value,
        result: &'a str,
    ) -> NewActivity<'a> {
        NewActivity {
            ts,
            client_id: None,
            client_name: "Claude",
            tool: "search_mail",
            kind,
            account_id: None,
            message_id,
            params,
            ok: true,
            // leaked: tests only, the row needs a message that lives as long as `'a`
            result: Box::leak(Box::new(UiMessage::legacy(result))),
            undo: None,
        }
    }

    fn msg_with(
        c: &Connection,
        key: &str,
        subject: Option<&str>,
        from: (Option<&str>, Option<&str>),
    ) -> i64 {
        c.execute(
            "INSERT INTO messages (message_key, created_at, subject, from_name, from_addr)
             VALUES (?1, 1, ?2, ?3, ?4)",
            rusqlite::params![key, subject, from.0, from.1],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn append_and_list_newest_first_with_mail_columns() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let m1 = msg_with(tx, "a", Some("Rechnung"), (Some("Anna"), Some("anna@x.de")));
            let m2 = msg_with(tx, "b", None, (None, Some("only@x.de")));
            let m3 = msg_with(tx, "c", Some("S"), (Some("Nur Name"), None));
            let p = json!({"q": "x"});
            let id1 = append(tx, &act(1, Kind::Read, Some(m1), &p, "ok"))?;
            let id2 = append(tx, &act(2, Kind::Read, Some(m2), &p, "ok"))?;
            append(tx, &act(3, Kind::Write, Some(m3), &p, "ok"))?;
            append(tx, &act(4, Kind::Read, None, &p, "ok"))?;
            let all = list(tx, None, None, 50, NOW)?;
            assert_eq!(all.len(), 4);
            assert!(all.windows(2).all(|w| w[0].id > w[1].id));
            assert_eq!(all[0].message_subject, None);
            assert_eq!(all[0].message_from, None);
            assert_eq!(all[1].message_subject.as_deref(), Some("S"));
            assert_eq!(all[1].message_from.as_deref(), Some("Nur Name"));
            let e2 = all.iter().find(|e| e.id == id2).unwrap();
            assert_eq!(e2.message_from.as_deref(), Some("only@x.de"));
            assert_eq!(e2.message_subject, None);
            let e1 = all.iter().find(|e| e.id == id1).unwrap();
            assert_eq!(e1.message_from.as_deref(), Some("Anna <anna@x.de>"));
            assert_eq!(e1.message_subject.as_deref(), Some("Rechnung"));
            assert_eq!(
                (
                    e1.ts,
                    e1.client_name.as_str(),
                    e1.tool.as_str(),
                    e1.kind,
                    e1.ok
                ),
                (1, "Claude", "search_mail", Kind::Read, true)
            );
            assert_eq!(e1.params_json, r#"{"q":"x"}"#);
            assert_eq!(e1.message_id, Some(m1));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn list_filters_by_kind_and_pages_with_before_id() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let p = json!({});
            let mut ids = vec![];
            for i in 0..5 {
                let kind = if i % 2 == 0 { Kind::Read } else { Kind::Write };
                ids.push(append(tx, &act(i, kind, None, &p, "ok"))?);
            }
            let ids_of = |v: Vec<ActivityEntry>| v.iter().map(|e| e.id).collect::<Vec<_>>();
            assert_eq!(
                ids_of(list(tx, Some(Kind::Write), None, 50, NOW)?),
                vec![ids[3], ids[1]]
            );
            assert_eq!(ids_of(list(tx, None, None, 2, NOW)?), vec![ids[4], ids[3]]);
            assert_eq!(
                ids_of(list(tx, None, Some(ids[3]), 2, NOW)?),
                vec![ids[2], ids[1]]
            );
            assert_eq!(
                ids_of(list(tx, Some(Kind::Read), Some(ids[2]), 50, NOW)?),
                vec![ids[0]]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn list_caps_the_limit_at_200() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let p = json!({});
            for i in 0..205 {
                append(tx, &act(i, Kind::Read, None, &p, "ok"))?;
            }
            assert_eq!(list(tx, None, None, 1000, NOW)?.len(), 200);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn entry_survives_the_deletion_of_its_message() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let m = msg_with(tx, "a", Some("Betreff"), (Some("A"), Some("a@x.de")));
            let p = json!({});
            append(tx, &act(1, Kind::Read, Some(m), &p, "ok"))?;
            tx.execute("DELETE FROM messages WHERE id = ?1", [m])?;
            let e = &list(tx, None, None, 10, NOW)?[0];
            assert_eq!(e.message_id, Some(m));
            assert_eq!((&e.message_subject, &e.message_from), (&None, &None));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn long_params_and_results_are_cut_on_char_boundaries() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let p = json!({ "q": "ä".repeat(5000) });
            let result = "ö".repeat(1000);
            append(tx, &act(1, Kind::Read, None, &p, &result))?;
            let e = &list(tx, None, None, 10, NOW)?[0];
            assert_eq!(e.params_json.chars().count(), PARAMS_MAX);
            // cut inside the message: still a legacy text, not broken JSON
            let text = e.result.params["text"].as_str().unwrap();
            assert_eq!(e.result.code, crate::i18n::message::Code::LegacyText);
            assert_eq!(text.chars().count(), RESULT_MAX);
            assert!(text.chars().all(|c| c == 'ö'));
            let short = json!({"q": "kurz"});
            append(tx, &act(2, Kind::Read, None, &short, "ok"))?;
            assert_eq!(
                list(tx, None, None, 10, NOW)?[0].params_json,
                r#"{"q":"kurz"}"#
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn results_are_stored_as_messages_and_old_texts_list_as_legacy_text() {
        use crate::i18n::message::Code;
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let p = json!({});
            let coded = UiMessage::new(Code::Forwarded).with("n", 3);
            let a = NewActivity {
                result: &coded,
                ..act(1, Kind::Write, None, &p, "x")
            };
            append(tx, &a)?;
            tx.execute(
                "INSERT INTO activity_log (ts, client_name, tool, kind, params_json, ok, result)
                 VALUES (2, 'Claude', 'get_email', 'read', '{}', 1, 'Mail gelesen')",
                [],
            )?;
            let stored: String =
                tx.query_row("SELECT result FROM activity_log WHERE ts = 1", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(stored, r#"{"code":"forwarded","params":{"n":3}}"#);
            let all = list(tx, None, None, 10, NOW)?;
            assert_eq!(all[1].result, coded);
            assert_eq!(all[0].result, UiMessage::legacy("Mail gelesen"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn secret_keys_are_masked() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let p = json!({
                "a": {"Token": "x-secret"}, "password": "y-secret",
                "list": [{"AUTHORIZATION": "z-secret", "keep": "token"}],
                "n": 5, "q": "password"
            });
            append(tx, &act(1, Kind::Read, None, &p, "ok"))?;
            let e = &list(tx, None, None, 10, NOW)?[0];
            for s in ["x-secret", "y-secret", "z-secret"] {
                assert!(!e.params_json.contains(s), "{}", e.params_json);
            }
            let v: serde_json::Value = serde_json::from_str(&e.params_json).unwrap();
            assert_eq!(v["a"]["Token"], "***");
            assert_eq!(v["password"], "***");
            assert_eq!(v["list"][0]["AUTHORIZATION"], "***");
            assert_eq!(v["list"][0]["keep"], "token");
            assert_eq!(
                (v["n"].clone(), v["q"].clone()),
                (json!(5), json!("password"))
            );
            // the caller's value is untouched
            assert_eq!(p["password"], "y-secret");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn kind_round_trips() {
        assert_eq!("read".parse::<Kind>().unwrap(), Kind::Read);
        assert_eq!(Kind::Write.as_str(), "write");
        assert!("x".parse::<Kind>().is_err());
        assert_eq!(serde_json::to_string(&Kind::Write).unwrap(), "\"write\"");
    }
}
