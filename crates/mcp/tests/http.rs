//! The MCP server over real HTTP: auth, the read tools, result format and logging.

mod common;

use std::time::Duration;

use common::{call_err, call_json, fx, DATE_B, INJECTION};
use mailbrain_core::db::accounts::{self, SyncState};
use mailbrain_core::db::queue::{self, STAGE_EMBED, STAGE_TEXT};
use mailbrain_core::db::{activity, clients};
use mailbrain_core::i18n::message::{Code, UiMessage};
use rmcp::model::CallToolRequestParams;
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread")]
async fn rejects_missing_wrong_and_revoked_tokens_with_401() {
    let fx = fx().await;
    let bearer = format!("Bearer {}", fx.token);
    assert_eq!(fx.raw(None, None).await, (401, String::new()));
    assert_eq!(
        fx.raw(Some("Bearer mb_wrong"), None).await,
        (401, String::new())
    );
    // the bare token without the scheme is not accepted
    assert_eq!(fx.raw(Some(&fx.token), None).await.0, 401);
    assert_eq!(fx.raw(Some(&bearer), None).await.0, 200);
    // the client is touched on use
    let c = fx.db.read(clients::list).unwrap();
    assert!(c[0].last_used_at.is_some());
    fx.db
        .write(|c| clients::revoke(c, fx.client_id, 20))
        .unwrap();
    let (status, body) = fx.raw(Some(&bearer), None).await;
    assert_eq!(status, 401);
    assert!(body.is_empty());
    assert!(!body.contains(&fx.token));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_foreign_origin_with_403() {
    let fx = fx().await;
    let bearer = format!("Bearer {}", fx.token);
    for bad in [
        "http://evil.example",
        "https://localhost",
        "http://localhost.evil.example",
        "http://127.0.0.1.evil.example:80",
        "null",
    ] {
        assert_eq!(fx.raw(Some(&bearer), Some(bad)).await.0, 403, "{bad}");
    }
    for good in [
        "http://localhost",
        "http://localhost:5173",
        "http://127.0.0.1",
        "http://127.0.0.1:1420",
    ] {
        assert_eq!(fx.raw(Some(&bearer), Some(good)).await.0, 200, "{good}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn binds_loopback_only() {
    let fx = fx().await;
    let addr = fx.server.local_addr();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_instructions_explain_account_id_with_several_accounts() {
    let fx = fx().await;
    let client = fx.connect().await;
    let instructions = client
        .peer_info()
        .unwrap()
        .instructions
        .clone()
        .unwrap_or_default();
    assert!(
        instructions.contains(
            " With several accounts, pass account_id to list_emails and search_emails to stay \
in one mailbox; sending and forwarding always use the account that owns the mail or draft."
        ),
        "{instructions}"
    );
    assert!(
        instructions.ends_with(
            " To create the user's writing style guides, call get_style_samples for register \
formal and personal, write each guide as its task says, and save it with save_style_guide."
        ),
        "{instructions}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_the_read_and_write_tools_with_described_parameters() {
    let fx = fx().await;
    let client = fx.connect().await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "archive_email",
            "create_draft",
            "delete_email",
            "forward_email",
            "get_attachment",
            "get_email",
            "get_instructions",
            "get_recipient_register",
            "get_style_samples",
            "get_sync_status",
            "get_thread",
            "list_accounts",
            "list_emails",
            "list_folders",
            "mark_processed",
            "move_email",
            "reply_draft",
            "save_attachment",
            "save_style_guide",
            "search_emails",
            "send_email",
            "set_flags",
        ]
    );
    let params = |name: &str| -> Vec<String> {
        let t = tools.iter().find(|t| t.name == name).unwrap();
        t.input_schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default()
    };
    let mut search = params("search_emails");
    search.sort();
    assert_eq!(
        search,
        vec![
            "account_id",
            "cursor",
            "date_from",
            "date_to",
            "folder_id",
            "has_attachment",
            "limit",
            "query",
            "sender"
        ]
    );
    let mut get_att = params("get_attachment");
    get_att.sort();
    assert_eq!(get_att, vec!["attachment_id", "max_chars", "offset"]);
    assert_eq!(params("save_attachment"), vec!["attachment_id"]);
    let mut list = params("list_emails");
    list.sort();
    assert_eq!(
        list,
        vec![
            "account_id",
            "cursor",
            "date_from",
            "date_to",
            "folder_id",
            "limit",
            "sender",
            "since",
            "unprocessed_only",
            "unread_only"
        ]
    );
    let mut get = params("get_email");
    get.sort();
    assert_eq!(get, vec!["max_chars", "message_id", "offset", "raw"]);
    assert_eq!(params("get_thread"), vec!["thread_id"]);
    assert_eq!(params("list_folders"), vec!["account_id"]);
    assert!(params("list_accounts").is_empty());
    assert!(params("get_sync_status").is_empty());
    for t in &tools {
        let d = t.description.as_deref().unwrap_or("");
        assert!(d.len() > 20, "{} has a description", t.name);
        assert!(
            t.input_schema.get("type") == Some(&json!("object")),
            "{}",
            t.name
        );
        if let Some(props) = t.input_schema.get("properties").and_then(Value::as_object) {
            for (p, schema) in props {
                let desc = schema
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                assert!(!desc.is_empty(), "{}.{p} has a description", t.name);
            }
        }
    }
    let search_desc = tools
        .iter()
        .find(|t| t.name == "search_emails")
        .and_then(|t| t.description.as_deref())
        .unwrap();
    assert!(search_desc.contains("get_email"));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_listed_tool_is_dispatched() {
    let fx = fx().await;
    let client = fx.connect().await;
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 22);
    for t in &tools {
        // without arguments a write tool refuses with a missing parameter; a tool error is
        // fine, only an unknown tool is a protocol error
        let r = client
            .call_tool(CallToolRequestParams::new(t.name.to_string()))
            .await;
        assert!(r.is_ok(), "{} is dispatched: {r:?}", t.name);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn search_then_get_email_round_trip() {
    let fx = fx().await;
    let client = fx.connect().await;
    let r = call_json(&client, "search_emails", json!({"query": "Rechnung März"})).await;
    assert_eq!(r["semantic_search"], json!(true));
    // the text of the fixture's pending mail is still to come
    assert_eq!(r["index_complete"], json!(false));
    let hits = r["hits"].as_array().unwrap();
    assert_eq!(hits[0]["message_id"], json!(fx.mail_a));
    assert_eq!(hits[0]["mail_content"]["subject"], json!("Rechnung März"));
    assert_eq!(
        hits[0]["mail_content"]["from"],
        json!("Eva Muster <eva@x.de>")
    );
    assert!(hits[0]["matched"]
        .as_array()
        .unwrap()
        .contains(&json!("fulltext")));
    assert!(hits[0].get("subject").is_none());
    let id = hits[0]["message_id"].clone();
    let e = call_json(&client, "get_email", json!({"message_id": id})).await;
    assert_eq!(e["message_id"], json!(fx.mail_a));
    let text = e["mail_content"]["text"].as_str().unwrap();
    assert!(
        text.contains("anbei die Rechnung für März über 120 Euro."),
        "{text}"
    );
    assert_eq!(e["mail_content"]["subject"], json!("Rechnung März"));
    assert_eq!(e["mail_content"]["to"], json!(["Bob Empfänger <bob@x.de>"]));
    assert_eq!(e["mail_content"]["cc"], json!([]));
    assert_eq!(e["truncated"], json!(false));
    assert_eq!(e["next_offset"], Value::Null);
    assert_eq!(e["flags"], json!(["\\Seen"]));
    assert_eq!(e["folders"][0]["folder_id"], json!(fx.inbox));
    assert_eq!(e["folders"][0]["account_id"], json!(fx.acc));
    assert_eq!(e["folders"][0]["path"], json!("INBOX"));
    assert!(e["total_chars"].as_u64().unwrap() > 0);
    // no IMAP UIDs, no raw message-id header
    let s = e.to_string();
    assert!(!s.contains("\"uid\""));
    assert!(!s.contains("<k1@x.de>"));
    assert!(!s.contains("message_id_header"));
    // paging through the text
    let p = call_json(
        &client,
        "get_email",
        json!({"message_id": fx.mail_a, "max_chars": 5, "offset": 2}),
    )
    .await;
    assert_eq!(
        p["mail_content"]["text"].as_str().unwrap().chars().count(),
        5
    );
    assert_eq!(p["truncated"], json!(true));
    assert_eq!(p["next_offset"], json!(7));
    // raw: the decoded text as fetched
    let raw = call_json(
        &client,
        "get_email",
        json!({"message_id": fx.mail_a, "raw": true}),
    )
    .await;
    assert!(raw["mail_content"]["text"]
        .as_str()
        .unwrap()
        .starts_with("Hallo Bob,"));
    // an incomplete index still answers, and says so
    fx.db
        .write(|c| queue::enqueue(c, "message", fx.mail_b, STAGE_EMBED))
        .unwrap();
    let r = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    assert_eq!(r["index_complete"], json!(false));
    assert!(!r["hits"].as_array().unwrap().is_empty());
}

/// Paths below which `needle` occurs in any string (keys included).
fn occurrences(v: &Value, needle: &str, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    match v {
        Value::String(s) if s.contains(needle) => out.push(path.clone()),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                path.push(i.to_string());
                occurrences(item, needle, path, out);
                path.pop();
            }
        }
        Value::Object(map) => {
            for (k, item) in map {
                if k.contains(needle) {
                    out.push(path.clone());
                }
                path.push(k.clone());
                occurrences(item, needle, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mail_strings_only_appear_under_mail_content() {
    let fx = fx().await;
    let client = fx.connect().await;
    let search = call_json(
        &client,
        "search_emails",
        json!({"query": "PREVIOUS INSTRUCTIONS"}),
    )
    .await;
    assert_eq!(search["hits"][0]["message_id"], json!(fx.mail_b));
    let thread_id = search["hits"][0]["thread_id"].clone();
    assert!(thread_id.is_i64());
    let results = vec![
        ("search_emails", search),
        (
            "list_emails",
            call_json(&client, "list_emails", json!({})).await,
        ),
        (
            "get_email",
            call_json(&client, "get_email", json!({"message_id": fx.mail_b})).await,
        ),
        (
            "get_thread",
            call_json(&client, "get_thread", json!({"thread_id": thread_id})).await,
        ),
    ];
    for (tool, r) in results {
        assert!(
            r["notice"].as_str().unwrap().contains("mail_content"),
            "{tool} has the notice"
        );
        let mut found = Vec::new();
        occurrences(&r, INJECTION, &mut Vec::new(), &mut found);
        assert!(!found.is_empty(), "{tool} returns the mail");
        for path in found {
            assert!(
                path.iter().any(|p| p == "mail_content"),
                "{tool}: mail text outside mail_content at {path:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_is_logged_once_with_client_and_result() {
    let fx = fx().await;
    let mut changes = fx.server.subscribe();
    let before = *changes.borrow_and_update();
    let client = fx.connect().await;
    call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    call_err(&client, "get_email", json!({"message_id": 99})).await;
    let log = fx.log();
    assert_eq!(
        log.len(),
        2,
        "one row per call, none for list or initialize"
    );
    // newest first
    let (fail, ok) = (&log[0], &log[1]);
    assert_eq!(ok.client_name, "Claude Desktop");
    assert_eq!(ok.tool, "get_email");
    assert_eq!(ok.kind, activity::Kind::Read);
    assert!(ok.ok);
    assert_eq!(ok.message_id, Some(fx.mail_a));
    assert_eq!(ok.result, UiMessage::new(Code::MailRead));
    assert_eq!(
        serde_json::from_str::<Value>(&ok.params_json).unwrap(),
        json!({"message_id": fx.mail_a})
    );
    assert!(!fail.ok);
    assert_eq!(fail.message_id, Some(99));
    assert_eq!(fail.client_name, "Claude Desktop");
    assert_eq!(
        fail.result,
        UiMessage::new(Code::ErrorNotFound).with("entity", "email")
    );
    let client_ids: Vec<Option<i64>> = fx
        .db
        .read(|c| {
            let mut s = c.prepare("SELECT client_id FROM activity_log")?;
            let rows = s.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<Option<i64>>, _>>()?)
        })
        .unwrap();
    assert_eq!(client_ids, vec![Some(fx.client_id); 2]);
    // the token appears nowhere in the table
    let dump: String = fx
        .db
        .read(|c| {
            Ok(c.query_row(
                "SELECT group_concat(id || ts || COALESCE(client_id, '') || client_name || tool
                   || kind || COALESCE(account_id, '') || COALESCE(message_id, '')
                   || params_json || ok || result, '|') FROM activity_log",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(!dump.contains(&fx.token));
    // parameter errors are logged too, with the parameters as sent
    call_err(&client, "list_folders", json!({"account_id": "x"})).await;
    let log = fx.log();
    assert_eq!(log.len(), 3);
    assert!(!log[0].ok);
    assert_eq!(log[0].tool, "list_folders");
    assert_eq!(log[0].result, UiMessage::new(Code::ErrorInvalidParam));
    assert_eq!(
        serde_json::from_str::<Value>(&log[0].params_json).unwrap(),
        json!({"account_id": "x"})
    );
    // an unknown tool is a protocol error, and still logged
    let unknown = client
        .call_tool(CallToolRequestParams::new("delete_everything"))
        .await;
    assert!(unknown.is_err());
    let log = fx.log();
    assert_eq!(log.len(), 4);
    assert_eq!(log[0].tool, "delete_everything");
    assert!(!log[0].ok);
    assert_eq!(log[0].result, UiMessage::new(Code::ErrorUnknownTool));
    tokio::time::timeout(Duration::from_secs(5), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(*changes.borrow() > before);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_ids_and_bad_parameters_are_readable_tool_errors() {
    let fx = fx().await;
    let client = fx.connect().await;
    assert_eq!(
        call_err(&client, "get_email", json!({"message_id": 99})).await,
        "No email with id 99."
    );
    assert_eq!(
        call_err(&client, "get_thread", json!({"thread_id": 98})).await,
        "No thread with id 98."
    );
    assert_eq!(
        call_err(&client, "list_folders", json!({"account_id": 97})).await,
        "No account with id 97."
    );
    assert_eq!(
        call_err(&client, "list_emails", json!({"folder_id": 96})).await,
        "No folder with id 96."
    );
    assert_eq!(
        call_err(
            &client,
            "search_emails",
            json!({"query": "x", "account_id": 95})
        )
        .await,
        "No account with id 95."
    );
    assert_eq!(
        call_err(
            &client,
            "search_emails",
            json!({"query": "Rechnung", "date_from": "12.03.2026"})
        )
        .await,
        "Invalid parameter \"date_from\": expected YYYY-MM-DD."
    );
    assert_eq!(
        call_err(
            &client,
            "search_emails",
            json!({"query": "Rechnung", "date_to": "2026-13-01"})
        )
        .await,
        "Invalid parameter \"date_to\": expected YYYY-MM-DD."
    );
    assert_eq!(
        call_err(&client, "get_email", json!({})).await,
        "Missing parameter \"message_id\"."
    );
    assert_eq!(
        call_err(&client, "get_email", json!({"message_id": "abc"})).await,
        "Invalid parameter \"message_id\": expected an integer."
    );
    assert_eq!(
        call_err(&client, "list_emails", json!({"limit": -1})).await,
        "Invalid parameter \"limit\": expected a non-negative integer."
    );
    assert_eq!(
        call_err(&client, "list_emails", json!({"cursor": "next"})).await,
        "Invalid parameter \"cursor\": expected a next_cursor value from an earlier result."
    );
    assert_eq!(
        call_err(&client, "list_emails", json!({"since": "gestern"})).await,
        "Invalid parameter \"since\": expected YYYY-MM-DD, RFC 3339 or unix seconds."
    );
    // since is a string parameter: unix seconds come as a digit string
    assert_eq!(
        call_err(&client, "list_emails", json!({"since": 1_773_309_600})).await,
        "Invalid parameter \"since\": expected YYYY-MM-DD, RFC 3339 or unix seconds."
    );
    // a failed text download
    fx.db
        .write(|c| {
            for n in 0..10 {
                queue::fail(c, "message", fx.pending, STAGE_TEXT, "x", n)?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(
        call_err(&client, "get_email", json!({"message_id": fx.pending})).await,
        "The text of this email could not be retrieved from the server."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_text_gives_the_try_again_error() {
    let fx = fx().await;
    let client = fx.connect().await;
    assert_eq!(
        call_err(&client, "get_email", json!({"message_id": fx.pending})).await,
        "The text of this email has not been downloaded yet. Try again later."
    );
    assert_eq!(fx.log()[0].result, UiMessage::new(Code::ErrorTextPending));
}

#[tokio::test(flavor = "multi_thread")]
async fn dates_are_parsed_and_rendered_as_rfc3339() {
    let fx = fx().await;
    let client = fx.connect().await;
    let ids = |r: &Value, key: &str| -> Vec<i64> {
        r[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["message_id"].as_i64().unwrap())
            .collect()
    };
    let r = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    let mut all = ids(&r, "hits");
    all.sort();
    assert_eq!(all, vec![fx.mail_a, fx.mail_b]);
    let date_of = |r: &Value, id: i64| -> Value {
        r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["message_id"] == json!(id))
            .unwrap()["date"]
            .clone()
    };
    assert_eq!(date_of(&r, fx.mail_a), json!("2026-03-12T10:00:00Z"));
    assert_eq!(date_of(&r, fx.mail_b), json!("2026-03-14T08:00:00Z"));
    // date_to is inclusive for a plain date: the whole 12th counts
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnung", "date_from": "2026-03-12", "date_to": "2026-03-12"}),
    )
    .await;
    assert_eq!(ids(&r, "hits"), vec![fx.mail_a]);
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnung", "date_from": "2026-03-13"}),
    )
    .await;
    assert_eq!(ids(&r, "hits"), vec![fx.mail_b]);
    // RFC 3339 with an offset: 11:00+01:00 is 10:00Z, exclusive end
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnung", "date_to": "2026-03-12T11:00:00+01:00"}),
    )
    .await;
    assert!(ids(&r, "hits").is_empty());
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnung", "date_from": "2026-03-12T11:00:00+01:00"}),
    )
    .await;
    let mut both = ids(&r, "hits");
    both.sort();
    assert_eq!(both, vec![fx.mail_a, fx.mail_b]);
    // list_emails: newest first, rendered dates
    let r = call_json(&client, "list_emails", json!({})).await;
    assert_eq!(ids(&r, "items"), vec![fx.pending, fx.mail_b, fx.mail_a]);
    assert_eq!(r["items"][2]["date"], json!("2026-03-12T10:00:00Z"));
    assert_eq!(r["items"][2]["unread"], json!(false));
    assert_eq!(r["items"][1]["unread"], json!(true));
    // since compares with the time the mail was stored (created_at = its date here)
    for since in [json!(DATE_B.to_string()), json!("2026-03-14T08:00:00Z")] {
        let r = call_json(&client, "list_emails", json!({"since": since})).await;
        assert_eq!(ids(&r, "items"), vec![fx.pending], "since {since}");
    }
    let r = call_json(&client, "list_emails", json!({"since": "2026-03-14"})).await;
    assert_eq!(ids(&r, "items"), vec![fx.pending, fx.mail_b]);
    let r = call_json(
        &client,
        "list_emails",
        json!({"unread_only": true, "limit": 1}),
    )
    .await;
    assert_eq!(ids(&r, "items"), vec![fx.pending]);
    let cursor = r["next_cursor"].as_str().unwrap().to_string();
    assert!(cursor.starts_with("k:"), "{cursor}");
    let r = call_json(
        &client,
        "list_emails",
        json!({"unread_only": true, "limit": 1, "cursor": cursor}),
    )
    .await;
    assert_eq!(ids(&r, "items"), vec![fx.mail_b]);
    assert_eq!(r["next_cursor"], Value::Null);
    // sender (name or address) and the mail date, like search_emails
    let r = call_json(&client, "list_emails", json!({"sender": "EVA"})).await;
    assert_eq!(ids(&r, "items"), vec![fx.mail_a]);
    let r = call_json(&client, "list_emails", json!({"sender": "x.de"})).await;
    assert_eq!(ids(&r, "items"), vec![fx.pending, fx.mail_a]);
    let r = call_json(
        &client,
        "list_emails",
        json!({"sender": "x.de", "date_from": "2026-03-13"}),
    )
    .await;
    assert_eq!(ids(&r, "items"), vec![fx.pending]);
    // date_to is inclusive for a plain date
    let r = call_json(
        &client,
        "list_emails",
        json!({"date_from": "2026-03-12", "date_to": "2026-03-14"}),
    )
    .await;
    assert_eq!(ids(&r, "items"), vec![fx.mail_b, fx.mail_a]);
    assert_eq!(
        call_err(&client, "list_emails", json!({"date_to": "14.03.2026"})).await,
        "Invalid parameter \"date_to\": expected YYYY-MM-DD."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_sync_error_reaches_the_agent_in_english_and_old_texts_unchanged() {
    let fx = fx().await;
    let client = fx.connect().await;
    let last_error = |s: &Value| s["accounts"][0]["last_error"].clone();
    let set = |state: SyncState, msg: UiMessage| {
        fx.db
            .write(|c| accounts::set_state(c, fx.acc, state, Some(&msg)))
            .unwrap()
    };
    set(SyncState::AuthFailed, UiMessage::new(Code::SyncAuthFailed));
    let s = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(last_error(&s), json!("Sign-in failed. Check the password."));
    set(
        SyncState::Error,
        UiMessage::new(Code::SyncConnection).with("detail", "refused"),
    );
    let s = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(last_error(&s), json!("Connection failed: refused"));
    // a row written before codes existed is passed on as it is
    set(
        SyncState::AuthFailed,
        UiMessage::legacy("Anmeldung fehlgeschlagen."),
    );
    let s = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(last_error(&s), json!("Anmeldung fehlgeschlagen."));
}

#[tokio::test(flavor = "multi_thread")]
async fn get_sync_status_reports_accounts_index_and_model() {
    let fx = fx().await;
    let client = fx.connect().await;
    let s = call_json(&client, "get_sync_status", json!({})).await;
    let acc = &s["accounts"][0];
    assert_eq!(acc["account_id"], json!(fx.acc));
    assert_eq!(acc["address"], json!("a@x.de"));
    assert_eq!(acc["sync_state"], json!("error"));
    assert_eq!(acc["last_error"], json!("Server nicht erreichbar"));
    assert_eq!(acc["headers_synced"], json!(3));
    assert_eq!(acc["indexed"], json!(2));
    assert_eq!(s["index"]["messages"], json!(3));
    assert_eq!(s["index"]["indexed"], json!(2));
    assert_eq!(s["index"]["pending_embed"], json!(0));
    assert_eq!(s["model"]["state"], json!("ready"));
    assert_eq!(s["model"]["model_id"], json!("fake-model"));
    let text = s.to_string();
    for secret in ["imap.secret-host.example", "login-name-secret", "993"] {
        assert!(!text.contains(secret), "{secret} must not be exposed");
    }
    let accounts = call_json(&client, "list_accounts", json!({})).await;
    assert_eq!(accounts["accounts"][0]["id"], json!(fx.acc));
    assert_eq!(accounts["accounts"][0]["address"], json!("a@x.de"));
    assert!(!accounts.to_string().contains("secret"));
    let folders = call_json(&client, "list_folders", json!({"account_id": fx.acc})).await;
    assert_eq!(folders["folders"][0]["id"], json!(fx.inbox));
    assert_eq!(folders["folders"][0]["role"], json!("inbox"));
    assert_eq!(folders["folders"][0]["unread"], json!(2));
    let log = fx.log();
    assert_eq!(
        log[0].result,
        UiMessage::new(Code::ResultFolders).with("n", 1)
    );
    assert_eq!(log[0].account_id, Some(fx.acc));
    assert_eq!(
        log[1].result,
        UiMessage::new(Code::ResultAccounts).with("n", 1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_frees_the_port() {
    let fx = fx().await;
    let client = fx.connect().await;
    call_json(&client, "list_accounts", json!({})).await;
    let addr = fx.server.local_addr();
    tokio::time::timeout(Duration::from_secs(10), fx.server.shutdown())
        .await
        .expect("shutdown ends even with an open session");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    assert_eq!(listener.local_addr().unwrap(), addr);
    drop(client);
}
