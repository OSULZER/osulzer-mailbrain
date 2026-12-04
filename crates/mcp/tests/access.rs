//! Every tool works inside the calling agent's grants: an ungranted mailbox, and every folder,
//! mail, thread and attachment in it, answers exactly like one that does not exist.

mod common;

use common::{call_err, call_json, call_text, fx, fx_migrated, Fx, MailboxB};
use mailbrain_core::db::{access, accounts, drafts, messages, processed, settings};
use serde_json::{json, Value};

/// An id no table holds.
const MISSING: i64 = 999_999;

/// Replaces every number equal to `id` in an answer (whole digit runs only) so answers for
/// different ids can be compared.
fn masked(text: &str, id: i64) -> String {
    let id = id.to_string();
    let mut out = String::new();
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        out.push_str(if *digits == id { "<id>" } else { digits });
        digits.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            flush(&mut digits, &mut out);
            out.push(ch);
        }
    }
    flush(&mut digits, &mut out);
    out
}

/// The tool's answer for `args` with `key` set to `id`.
async fn answer(
    client: &rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>,
    tool: &str,
    args: &Value,
    key: &str,
    id: i64,
) -> (bool, String) {
    let mut args = args.clone();
    args[key] = json!(id);
    let (is_error, text) = call_text(client, tool, args).await;
    (is_error, masked(&text, id))
}

/// Asserts that the tool answers the id from mailbox B exactly like an unknown id.
async fn same_as_missing(
    client: &rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>,
    tool: &str,
    args: Value,
    key: &str,
    hidden: i64,
) {
    let unknown = answer(client, tool, &args, key, MISSING).await;
    let ungranted = answer(client, tool, &args, key, hidden).await;
    assert!(unknown.0, "{tool}: {}", unknown.1);
    assert_eq!(ungranted, unknown, "{tool} with {key}");
}

/// The ids in a list, sorted.
fn ids(list: &Value, key: &str) -> Vec<i64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].as_i64().unwrap())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

async fn setup() -> (Fx, MailboxB) {
    let fx = fx().await;
    let b = fx.mailbox_b().await;
    (fx, b)
}

#[tokio::test(flavor = "multi_thread")]
async fn list_accounts_shows_only_granted_with_own_level() {
    let (fx, b) = setup().await;
    // the mailbox column says 1; the agent's own grant decides
    fx.level(2);
    let client = fx.connect().await;
    let r = call_json(&client, "list_accounts", json!({})).await;
    assert_eq!(ids(&r["accounts"], "id"), vec![fx.acc]);
    assert_eq!(r["accounts"][0]["permission_level"], json!(2));
    assert!(!r.to_string().contains("example.org"), "{r}");

    let (_, token) = fx.agent("Nur B", &[(b.acc, 3)]);
    let other = fx.connect_as(&token).await;
    let r = call_json(&other, "list_accounts", json!({})).await;
    assert_eq!(ids(&r["accounts"], "id"), vec![b.acc]);
    assert_eq!(r["accounts"][0]["permission_level"], json!(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_status_counts_only_granted() {
    let (fx, b) = setup().await;
    let client = fx.connect().await;
    let r = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(ids(&r["accounts"], "account_id"), vec![fx.acc]);
    // the fixture mailbox holds three mails and no attachment; B's mail and its extracted
    // attachment are not counted
    assert_eq!(r["index"]["messages"], json!(3), "{r}");
    assert_eq!(r["index"]["attachments"]["total"], json!(0), "{r}");
    assert_eq!(r["index"]["attachments"]["done"], json!(0), "{r}");
    assert!(!r.to_string().contains("example.org"), "{r}");
    // the model state stays
    assert_eq!(r["model"]["model_id"], json!("fake-model"));

    let (_, token) = fx.agent("Beide", &[(fx.acc, 1), (b.acc, 1)]);
    let both = fx.connect_as(&token).await;
    let r = call_json(&both, "get_sync_status", json!({})).await;
    assert_eq!(ids(&r["accounts"], "account_id"), vec![fx.acc, b.acc]);
    assert_eq!(r["index"]["messages"], json!(4), "{r}");
    assert_eq!(r["index"]["attachments"]["done"], json!(1), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn search_and_list_never_return_b() {
    let (fx, b) = setup().await;
    let client = fx.connect().await;

    let r = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    assert_eq!(
        ids(&r["hits"], "message_id"),
        vec![fx.mail_a, fx.mail_b],
        "{r}"
    );
    assert!(!r.to_string().contains("Musterfirma"), "{r}");
    // a word only in B's attachment
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnungsbetrag"}),
    )
    .await;
    assert_eq!(r["hits"], json!([]), "{r}");
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Rechnung", "account_id": fx.acc}),
    )
    .await;
    assert_eq!(ids(&r["hits"], "message_id"), vec![fx.mail_a, fx.mail_b]);

    let r = call_json(&client, "list_emails", json!({})).await;
    let listed = ids(&r["items"], "message_id");
    assert!(!listed.is_empty() && !listed.contains(&b.mail), "{r}");
    let r = call_json(&client, "list_emails", json!({"sender": "example.net"})).await;
    assert_eq!(r["items"], json!([]), "{r}");

    // naming B answers like naming nothing
    let query = json!({"query": "Rechnung"});
    same_as_missing(&client, "search_emails", query.clone(), "account_id", b.acc).await;
    same_as_missing(&client, "search_emails", query, "folder_id", b.inbox).await;
    same_as_missing(&client, "list_emails", json!({}), "account_id", b.acc).await;
    same_as_missing(&client, "list_emails", json!({}), "folder_id", b.inbox).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ids_from_b_are_not_found() {
    let (fx, b) = setup().await;
    let w = fx.writable(3);
    let client = fx.connect().await;
    let msg = |extra: Value| {
        let mut args = json!({"message_id": 0});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        args
    };
    same_as_missing(&client, "get_email", msg(json!({})), "message_id", b.mail).await;
    same_as_missing(
        &client,
        "get_thread",
        json!({"thread_id": 0}),
        "thread_id",
        b.thread,
    )
    .await;
    for tool in ["get_attachment", "save_attachment"] {
        same_as_missing(
            &client,
            tool,
            json!({"attachment_id": 0}),
            "attachment_id",
            b.attachment,
        )
        .await;
    }
    let cases = [
        ("reply_draft", msg(json!({"text": "Danke"}))),
        (
            "forward_email",
            msg(json!({"to": ["eva@x.de"], "text": "zur Info"})),
        ),
        ("move_email", msg(json!({"target_folder_id": w.other}))),
        ("archive_email", msg(json!({}))),
        ("delete_email", msg(json!({}))),
        ("set_flags", msg(json!({"seen": true}))),
        ("mark_processed", msg(json!({"note": "erledigt"}))),
    ];
    for (tool, args) in cases {
        same_as_missing(&client, tool, args, "message_id", b.mail).await;
    }
    // B's folders and B itself, in every tool that takes them
    same_as_missing(
        &client,
        "move_email",
        json!({"message_id": fx.mail_a, "target_folder_id": 0}),
        "target_folder_id",
        b.inbox,
    )
    .await;
    same_as_missing(
        &client,
        "move_email",
        json!({"message_id": fx.mail_a, "target_folder_id": w.other, "folder_id": 0}),
        "folder_id",
        b.inbox,
    )
    .await;
    for tool in ["archive_email", "delete_email"] {
        same_as_missing(
            &client,
            tool,
            json!({"message_id": fx.mail_a, "folder_id": 0}),
            "folder_id",
            b.inbox,
        )
        .await;
    }
    let account_cases = [
        ("list_folders", json!({})),
        ("get_instructions", json!({})),
        ("get_style_samples", json!({"register": "formal"})),
        (
            "get_recipient_register",
            json!({"address": "buchhaltung@example.net"}),
        ),
        (
            "create_draft",
            json!({"to": ["eva@x.de"], "subject": "A", "text": "B"}),
        ),
        (
            "send_email",
            json!({"to": ["eva@x.de"], "subject": "A", "text": "B"}),
        ),
        (
            "save_style_guide",
            json!({"register": "formal", "text": "Siezt."}),
        ),
    ];
    for (tool, args) in account_cases {
        same_as_missing(&client, tool, args, "account_id", b.acc).await;
    }
    assert_eq!(fx.imap().connects, 0, "nothing reached a server");
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
    let marked = fx.db.read(|c| processed::get(c, b.mail, None)).unwrap();
    assert!(marked.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mail_in_both_mailboxes_shows_only_the_granted_location() {
    let (fx, b) = setup().await;
    fx.db
        .write(|c| messages::upsert_location(c, fx.mail_a, b.inbox, 9, &["\\Flagged".into()], &[]))
        .unwrap();
    let client = fx.connect().await;
    let r = call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    let folders: Vec<i64> = ids(&r["folders"], "folder_id");
    assert_eq!(folders, vec![fx.inbox], "{r}");
    assert!(!r.to_string().contains("Flagged"), "{r}");
    assert!(
        !r.to_string().contains(&format!("\"account_id\":{}", b.acc)),
        "{r}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn processed_marks_stay_in_their_mailbox() {
    let (fx, b) = setup().await;
    // mail_a lies in A and in B; another agent marked it in B with a note
    fx.db
        .write(|c| {
            messages::upsert_location(c, fx.mail_a, b.inbox, 9, &[], &[])?;
            processed::mark(c, fx.mail_a, b.acc, Some("Notiz aus B"), "Agent B", 5)
        })
        .unwrap();
    let client = fx.connect().await;
    let r = call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    assert_eq!(r["processed"], Value::Null, "{r}");
    assert!(!r.to_string().contains("Notiz aus B"), "{r}");
    assert!(!r.to_string().contains("Agent B"), "{r}");
    let r = call_json(&client, "list_emails", json!({"unprocessed_only": true})).await;
    assert!(ids(&r["items"], "message_id").contains(&fx.mail_a), "{r}");

    // marking in A leaves B's mark as it was
    call_json(
        &client,
        "mark_processed",
        json!({"message_id": fx.mail_a, "note": "Notiz aus A"}),
    )
    .await;
    let (in_a, in_b) = fx
        .db
        .read(|c| {
            Ok((
                processed::get(c, fx.mail_a, Some(&[fx.acc]))?,
                processed::get(c, fx.mail_a, Some(&[b.acc]))?,
            ))
        })
        .unwrap();
    assert_eq!(in_a.unwrap().note.as_deref(), Some("Notiz aus A"));
    let in_b = in_b.unwrap();
    assert_eq!(
        (
            in_b.note.as_deref(),
            in_b.client_name.as_str(),
            in_b.processed_at
        ),
        (Some("Notiz aus B"), "Agent B", 5)
    );
    let r = call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    assert_eq!(r["processed"]["agent_note"], json!("Notiz aus A"), "{r}");
    let r = call_json(&client, "list_emails", json!({"unprocessed_only": true})).await;
    assert!(!ids(&r["items"], "message_id").contains(&fx.mail_a), "{r}");

    // removing it again in A: A unprocessed, B still marked
    call_json(
        &client,
        "mark_processed",
        json!({"message_id": fx.mail_a, "processed": false}),
    )
    .await;
    let r = call_json(&client, "list_emails", json!({"unprocessed_only": true})).await;
    assert!(ids(&r["items"], "message_id").contains(&fx.mail_a), "{r}");
    let still = fx
        .db
        .read(|c| processed::get(c, fx.mail_a, Some(&[b.acc])))
        .unwrap();
    assert_eq!(still.unwrap().note.as_deref(), Some("Notiz aus B"));
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_a_draft_of_b_answers_like_a_missing_draft() {
    let (fx, b) = setup().await;
    fx.writable(3);
    let draft = fx
        .db
        .write(|c| {
            drafts::insert(
                c,
                &drafts::NewDraft {
                    account_id: b.acc,
                    folder_id: None,
                    uid: None,
                    message_id_header: "<entwurf-b@example.org>".into(),
                    to: vec!["eva@example.com".into()],
                    cc: vec![],
                    bcc: vec![],
                    subject: "Entwurf in B".into(),
                    text: "Hallo".into(),
                    signature_id: None,
                    in_reply_to: None,
                    forward_of: None,
                    forward_attachments: false,
                    is_forward: false,
                    mail_language: None,
                },
                1,
            )
        })
        .unwrap();
    let client = fx.connect().await;
    same_as_missing(
        &client,
        "send_email",
        json!({"draft_id": 0}),
        "draft_id",
        draft,
    )
    .await;
    assert_eq!(fx.imap().connects, 0, "nothing reached a server");
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn read_grant_cannot_draft() {
    let fx = fx().await;
    fx.write_folders();
    let client = fx.connect().await;
    let e = call_err(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert_eq!(
        e,
        "Your access to this mailbox allows level 1 actions only; create_draft needs level 2. \
         The user can raise the level in the Mailbrain app."
    );
    assert_eq!(fx.imap().connects, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_grant_can_draft() {
    let fx = fx().await;
    fx.writable(2);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert!(r["draft_id"].as_i64().is_some(), "{r}");
    let r = call_json(
        &client,
        "reply_draft",
        json!({"message_id": fx.mail_a, "text": "Danke"}),
    )
    .await;
    assert!(r["draft_id"].as_i64().is_some(), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_without_grants_gets_empty_lists() {
    let (fx, _b) = setup().await;
    fx.db
        .write(|c| settings::set_general_instructions(c, Some("Antworte knapp.")))
        .unwrap();
    let (_, token) = fx.agent("Neu", &[]);
    let client = fx.connect_as(&token).await;
    let r = call_json(&client, "list_accounts", json!({})).await;
    assert_eq!(r, json!({"accounts": []}));
    let r = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    assert_eq!(r["hits"], json!([]), "{r}");
    let r = call_json(&client, "list_emails", json!({})).await;
    assert_eq!(r["items"], json!([]), "{r}");
    let r = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(r["accounts"], json!([]), "{r}");
    assert_eq!(r["index"]["messages"], json!(0), "{r}");
    let r = call_json(&client, "get_instructions", json!({})).await;
    assert_eq!(r["general"], json!("Antworte knapp."));
    assert_eq!(r["accounts"], json!([]), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn migrated_agent_keeps_working() {
    let fx = fx_migrated().await;
    let (grants, revoked) = fx
        .db
        .read(|c| {
            let revoked: i64 = c.query_row(
                "SELECT id FROM mcp_clients WHERE revoked_at IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            Ok((
                access::for_client(c, fx.client_id)?,
                access::for_client(c, revoked)?,
            ))
        })
        .unwrap();
    assert_eq!(grants, std::collections::BTreeMap::from([(fx.acc, 2)]));
    assert!(revoked.is_empty());
    let level = fx
        .db
        .read(|c| Ok(accounts::get(c, fx.acc)?.permission_level))
        .unwrap();
    assert_eq!(level, 2);

    let w = fx.write_folders();
    let client = fx.connect().await;
    let r = call_json(&client, "list_accounts", json!({})).await;
    assert_eq!(ids(&r["accounts"], "id"), vec![fx.acc]);
    assert_eq!(r["accounts"][0]["permission_level"], json!(2));
    let r = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    assert_eq!(ids(&r["hits"], "message_id"), vec![fx.mail_a, fx.mail_b]);
    let r = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert!(r["draft_id"].as_i64().is_some(), "{r}");
    assert_eq!(
        call_err(
            &client,
            "move_email",
            json!({"message_id": fx.mail_a, "target_folder_id": w.other})
        )
        .await,
        "Your access to this mailbox allows level 2 actions only; move_email needs level 3. \
         The user can raise the level in the Mailbrain app."
    );
}
