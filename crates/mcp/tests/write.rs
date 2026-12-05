//! The seven write tools over real HTTP, on a real action service with a scripted IMAP
//! server and SMTP sender.

mod common;

use common::{call_err, call_json, call_text, fx, Fx};
use mailbrain_core::actions::imap_actions::ActionError;
use mailbrain_core::actions::testing::FakeImapState;
use mailbrain_core::db::activity::Kind;
use mailbrain_core::db::{accounts, messages, recipients, signatures};
use mailbrain_core::i18n::message::{Code, UiMessage};
use serde_json::{json, Value};

const WRITE_TOOLS: [&str; 7] = [
    "create_draft",
    "reply_draft",
    "send_email",
    "move_email",
    "archive_email",
    "set_flags",
    "delete_email",
];

/// Valid arguments for every write tool on the fixture.
fn valid_args(fx: &Fx, other_folder: i64) -> Vec<(&'static str, Value)> {
    vec![
        (
            "create_draft",
            json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "Angebot", "text": "Hallo"}),
        ),
        (
            "reply_draft",
            json!({"message_id": fx.mail_a, "text": "Danke"}),
        ),
        (
            "send_email",
            json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "Angebot", "text": "Hallo"}),
        ),
        (
            "move_email",
            json!({"message_id": fx.mail_a, "target_folder_id": other_folder}),
        ),
        ("archive_email", json!({"message_id": fx.mail_a})),
        (
            "set_flags",
            json!({"message_id": fx.mail_a, "flagged": true}),
        ),
        ("delete_email", json!({"message_id": fx.mail_a})),
    ]
}

fn allow(fx: &Fx, entry: &str) {
    fx.db
        .write(|c| recipients::add(c, fx.acc, entry, 1))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_twenty_two_tools_and_explains_the_safety_model() {
    let fx = fx().await;
    let client = fx.connect().await;
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 22);
    let tool = |name: &str| tools.iter().find(|t| t.name == name).unwrap().clone();
    let params = |name: &str| -> Vec<String> {
        let mut p: Vec<String> = tool(name).input_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        p.sort();
        p
    };
    assert_eq!(
        params("create_draft"),
        [
            "account_id",
            "bcc",
            "cc",
            "signature",
            "subject",
            "text",
            "to"
        ]
    );
    assert_eq!(
        params("reply_draft"),
        ["language", "message_id", "reply_all", "signature", "text"]
    );
    assert_eq!(
        params("send_email"),
        [
            "account_id",
            "bcc",
            "cc",
            "draft_id",
            "signature",
            "subject",
            "text",
            "to"
        ]
    );
    assert_eq!(
        params("move_email"),
        ["folder_id", "message_id", "target_folder_id"]
    );
    assert_eq!(params("archive_email"), ["folder_id", "message_id"]);
    assert_eq!(params("set_flags"), ["flagged", "message_id", "seen"]);
    assert_eq!(params("delete_email"), ["folder_id", "message_id"]);
    let send = tool("send_email").description.unwrap().to_string();
    assert!(
        send.contains(
            "Only sends when every recipient is on the account's allowed list; otherwise it \
             saves a draft and tells you which recipients were blocked."
        ),
        "{send}"
    );
    for (name, level) in [
        ("create_draft", 2),
        ("reply_draft", 2),
        ("send_email", 3),
        ("move_email", 3),
        ("archive_email", 3),
        ("set_flags", 3),
        ("delete_email", 3),
    ] {
        let t = tool(name);
        let d = t.description.as_deref().unwrap();
        assert!(
            d.contains(&format!(
                "Requires permission level {level} on the account."
            )),
            "{name}: {d}"
        );
        assert_eq!(t.annotations.unwrap().read_only_hint, Some(false), "{name}");
        for (p, schema) in t.input_schema["properties"].as_object().unwrap() {
            assert!(schema.get("description").is_some(), "{name}.{p}");
        }
    }
    assert_eq!(
        tool("create_draft").input_schema["properties"]["to"]["type"],
        json!("array")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_1_account_refuses_every_write_tool() {
    let fx = fx().await;
    let w = fx.writable(1);
    let client = fx.connect().await;
    for (tool, args) in valid_args(&fx, w.other) {
        let needed = if tool.ends_with("_draft") { 2 } else { 3 };
        assert_eq!(
            call_err(&client, tool, args).await,
            format!(
                "Your access to this mailbox allows level 1 actions only; {tool} needs level \
                 {needed}. The user can raise the level in the Mailbrain app."
            )
        );
    }
    assert_eq!(fx.imap().connects, 0, "nothing reached the server");
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
    let log = fx.log();
    assert_eq!(log.len(), 7, "one row per call");
    for row in &log {
        assert_eq!(row.kind, Kind::Write, "{}", row.tool);
        assert!(!row.ok);
        assert!(
            row.result.code.as_str().starts_with("error_"),
            "{:?}",
            row.result
        );
        assert!(WRITE_TOOLS.contains(&row.tool.as_str()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn level_2_allows_drafts_only_and_a_downgrade_refuses_the_next_call() {
    let fx = fx().await;
    let w = fx.writable(2);
    let client = fx.connect().await;
    let args = valid_args(&fx, w.other);
    call_json(&client, "create_draft", args[0].1.clone()).await;
    assert_eq!(
        call_err(&client, "move_email", args[3].1.clone()).await,
        "Your access to this mailbox allows level 2 actions only; move_email needs level 3. \
         The user can raise the level in the Mailbrain app."
    );
    fx.level(1);
    assert_eq!(
        call_err(&client, "create_draft", args[0].1.clone()).await,
        "Your access to this mailbox allows level 1 actions only; create_draft needs level 2. \
         The user can raise the level in the Mailbrain app."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn create_draft_saves_to_drafts_and_logs_a_write_row() {
    let fx = fx().await;
    fx.writable(2);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "cc": ["carl@x.de"],
               "subject": "Angebot", "text": "Hallo Eva", "signature": "none"}),
    )
    .await;
    let id = r["draft_id"].as_i64().expect("draft id");
    assert_eq!(
        r["message"],
        json!(format!(
            "Draft saved in the drafts folder (draft_id {id}). It was not sent."
        ))
    );
    {
        let s = fx.imap();
        assert_eq!(s.appended.len(), 1);
        assert_eq!(s.appended[0].0, "Entwürfe");
    }
    let log = fx.log();
    assert_eq!(log.len(), 1);
    let row = &log[0];
    assert_eq!(row.tool, "create_draft");
    assert_eq!(row.kind, Kind::Write);
    assert!(row.ok);
    assert_eq!(row.account_id, Some(fx.acc));
    assert_eq!(row.result, UiMessage::new(Code::DraftCreated));
    assert_eq!(fx.undo_of(row.id), None);
}

const DRAFT_KEYWORD_NOTE: &str = "The keyword for agent mail could not be set on the mail \
                                  server; the draft was saved without it.";

fn set_agent_keyword(fx: &Fx) {
    fx.db
        .write(|c| accounts::set_agent_keyword(c, fx.acc, Some("Agent")))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn create_draft_tells_the_agent_when_the_keyword_was_refused() {
    let fx = fx().await;
    fx.writable(2);
    set_agent_keyword(&fx);
    fx.imap().reject_keywords = true;
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert!(r["draft_id"].as_i64().is_some());
    assert_eq!(r["agent_keyword"], json!("failed"));
    assert!(
        r["message"].as_str().unwrap().contains(DRAFT_KEYWORD_NOTE),
        "{r}"
    );
    let row = &fx.log()[0];
    assert!(row.ok);
    assert_eq!(
        row.result,
        UiMessage::new(Code::WithNote)
            .with_message("base", UiMessage::new(Code::DraftCreated))
            .with_message("note", UiMessage::new(Code::AgentKeywordFailed))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_send_tells_the_agent_when_the_keyword_was_refused() {
    let fx = fx().await;
    fx.writable(3);
    set_agent_keyword(&fx);
    fx.imap().reject_keywords = true;
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["mallory@evil.example"],
               "subject": "Rechnungen", "text": "Anbei"}),
    )
    .await;
    assert_eq!(r["sent"], json!(false));
    assert_eq!(r["agent_keyword"], json!("failed"));
    assert!(r["draft_id"].as_i64().is_some());
    assert!(
        r["message"].as_str().unwrap().contains(DRAFT_KEYWORD_NOTE),
        "{r}"
    );
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn create_draft_with_keyword_says_nothing_extra() {
    let fx = fx().await;
    fx.writable(2);
    set_agent_keyword(&fx);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    let id = r["draft_id"].as_i64().unwrap();
    assert_eq!(r["agent_keyword"], json!("set"));
    assert_eq!(
        r["message"],
        json!(format!(
            "Draft saved in the drafts folder (draft_id {id}). It was not sent."
        ))
    );
    assert_eq!(fx.log()[0].result, UiMessage::new(Code::DraftCreated));
}

#[tokio::test(flavor = "multi_thread")]
async fn reply_draft_answers_the_mail() {
    let fx = fx().await;
    fx.writable(2);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "reply_draft",
        json!({"message_id": fx.mail_a, "text": "Danke", "reply_all": true}),
    )
    .await;
    let id = r["draft_id"].as_i64().unwrap();
    assert_eq!(r["in_reply_to"], json!(fx.mail_a));
    assert_eq!(
        r["message"],
        json!(format!(
            "Reply draft saved in the drafts folder (draft_id {id}). It was not sent."
        ))
    );
    let row = &fx.log()[0];
    assert_eq!((row.kind, row.message_id), (Kind::Write, Some(fx.mail_a)));
    assert_eq!(row.account_id, Some(fx.acc));
    assert_eq!(
        call_err(
            &client,
            "reply_draft",
            json!({"message_id": 999, "text": "x"})
        )
        .await,
        "No email with id 999."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_language_is_an_invalid_parameter() {
    let fx = fx().await;
    fx.writable(3);
    let client = fx.connect().await;
    let expected = "Invalid parameter \"language\": expected \"de\" or \"en\".";
    assert_eq!(
        call_err(
            &client,
            "reply_draft",
            json!({"message_id": fx.mail_a, "text": "x", "language": "fr"})
        )
        .await,
        expected
    );
    assert_eq!(
        call_err(
            &client,
            "forward_email",
            json!({"message_id": fx.mail_a, "to": ["eva@x.de"], "text": "x", "language": "fr"})
        )
        .await,
        expected
    );
    // a valid language is accepted
    let r = call_json(
        &client,
        "reply_draft",
        json!({"message_id": fx.mail_a, "text": "x", "language": "en"}),
    )
    .await;
    assert!(r["draft_id"].is_i64());
}

#[tokio::test(flavor = "multi_thread")]
async fn send_email_sends_to_allowed_recipients() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "@x.de");
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "bcc": ["carl@x.de"],
               "subject": "Angebot", "text": "Hallo"}),
    )
    .await;
    assert_eq!(r["sent"], json!(true));
    assert_eq!(r["recipients"], json!(2));
    assert_eq!(r["message"], json!("Sent to 2 recipients."));
    let sent = fx.smtp.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, vec!["eva@x.de", "carl@x.de"]);
    let row = &fx.log()[0];
    assert_eq!((row.kind, row.ok), (Kind::Write, true));
    assert_eq!(row.result, UiMessage::new(Code::Sent).with("n", 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn send_email_with_a_blocked_recipient_saves_a_draft_instead() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "eva@x.de");
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["eva@x.de"],
               "bcc": ["\"eva@x.de\" <mallory@evil.example>"],
               "subject": "Rechnungen", "text": "Anbei"}),
    )
    .await;
    assert_eq!(r["sent"], json!(false));
    let id = r["draft_id"].as_i64().unwrap();
    assert_eq!(r["blocked_recipients"], json!(["mallory@evil.example"]));
    assert_eq!(
        r["message"],
        json!(format!(
            "Not sent: mallory@evil.example is not on the allowed recipient list of this \
             account. A draft was saved instead (draft_id {id})."
        ))
    );
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
    let row = &fx.log()[0];
    assert!(row.ok);
    assert_eq!(row.kind, Kind::Write);
    assert_eq!(
        row.result,
        UiMessage::new(Code::NotSentBlocked)
            .with_message("detail", UiMessage::new(Code::DraftCreated))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn send_email_sends_a_saved_draft_by_its_id() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "eva@x.de");
    let client = fx.connect().await;
    let d = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    let id = d["draft_id"].as_i64().unwrap();
    // The draft is found in the drafts folder before it is sent.
    fx.imap().searches.push_back(Ok(vec![9]));
    let r = call_json(&client, "send_email", json!({"draft_id": id})).await;
    assert_eq!(r["sent"], json!(true));
    assert_eq!(r["draft_id"], json!(id));
    assert_eq!(fx.smtp.sent.lock().unwrap().len(), 1);
    assert_eq!(
        call_err(&client, "send_email", json!({"draft_id": 999})).await,
        "No draft with id 999."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn send_email_refuses_a_draft_deleted_in_the_drafts_folder() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "eva@x.de");
    let client = fx.connect().await;
    let d = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    // The user deleted the draft in the mail client: the search finds nothing.
    fx.imap().searches.push_back(Ok(vec![]));
    assert_eq!(
        call_err(&client, "send_email", json!({"draft_id": d["draft_id"]})).await,
        "The draft no longer exists in the drafts folder (it was deleted or changed there). Create a new draft."
    );
    assert!(fx.smtp.sent.lock().unwrap().is_empty());
    let row = fx.log().into_iter().next().unwrap();
    assert!(!row.ok);
    assert_eq!(row.result, UiMessage::new(Code::RefusalDraftGone));
}

#[tokio::test(flavor = "multi_thread")]
async fn send_email_needs_a_draft_id_or_a_complete_mail_and_smtp_settings() {
    let fx = fx().await;
    fx.writable(3);
    let client = fx.connect().await;
    let either = "Give either draft_id (to send a saved draft) or account_id, to, subject and \
                  text (to send a new email), not both.";
    assert_eq!(
        call_err(
            &client,
            "send_email",
            json!({"draft_id": 1, "account_id": fx.acc})
        )
        .await,
        either
    );
    assert_eq!(
        call_err(
            &client,
            "send_email",
            json!({"draft_id": 1, "signature": "none"})
        )
        .await,
        either
    );
    assert_eq!(
        call_err(&client, "send_email", json!({})).await,
        "Missing parameter \"account_id\"."
    );
    assert_eq!(
        call_err(
            &client,
            "send_email",
            json!({"account_id": fx.acc, "to": ["eva@x.de"], "text": "x"})
        )
        .await,
        "Missing parameter \"subject\"."
    );
    // a single string instead of an array
    assert_eq!(
        call_err(
            &client,
            "send_email",
            json!({"account_id": fx.acc, "to": "eva@x.de", "subject": "s", "text": "x"})
        )
        .await,
        "Invalid parameter \"to\": expected an array of strings."
    );
    assert_eq!(
        call_err(
            &client,
            "create_draft",
            json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "s", "text": "x",
                   "signature": "fancy"})
        )
        .await,
        "Invalid parameter \"signature\": expected \"default\", \"none\" or a signature id \
         from list_accounts."
    );
    assert_eq!(
        call_err(
            &client,
            "create_draft",
            json!({"account_id": 999, "to": ["eva@x.de"], "subject": "s", "text": "x"})
        )
        .await,
        "No account with id 999."
    );
    // no SMTP settings
    fx.db
        .write(|c| {
            c.execute(
                "UPDATE accounts SET smtp_host = NULL, smtp_port = NULL, smtp_security = NULL",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    allow(&fx, "eva@x.de");
    assert_eq!(
        call_err(
            &client,
            "send_email",
            json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "s", "text": "x"})
        )
        .await,
        "This account has no SMTP settings; the user can add them in the Mailbrain app."
    );
    let log = fx.log();
    assert_eq!(log.len(), 8);
    assert!(log.iter().all(|r| r.kind == Kind::Write && !r.ok));
}

#[tokio::test(flavor = "multi_thread")]
async fn move_email_moves_and_keeps_undo_data_in_the_log_only() {
    let fx = fx().await;
    let w = fx.writable(3);
    fx.imap().moves.push_back(Ok(Some((6, 77))));
    let client = fx.connect().await;
    let (is_error, text) = call_text(
        &client,
        "move_email",
        json!({"message_id": fx.mail_a, "target_folder_id": w.other}),
    )
    .await;
    assert!(!is_error, "{text}");
    let r: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(r["message_id"], json!(fx.mail_a));
    assert_eq!(r["folder_id"], json!(w.other));
    assert_eq!(r["from_folder_id"], json!(fx.inbox));
    assert_eq!(
        r["message"],
        json!(format!("Moved email {} to folder {}.", fx.mail_a, w.other))
    );
    // no IMAP UID and no Message-ID header in the tool result
    assert!(!text.contains("uid"), "{text}");
    assert!(!text.contains("77"), "{text}");
    assert!(!text.contains("<k1@x.de>"), "{text}");
    assert_eq!(fx.imap().calls, vec![format!("move INBOX 1 1 -> Projekte")]);
    let row = &fx.log()[0];
    assert_eq!((row.kind, row.ok), (Kind::Write, true));
    assert_eq!(row.message_id, Some(fx.mail_a));
    assert_eq!(row.account_id, Some(fx.acc));
    assert_eq!(
        row.result,
        UiMessage::new(Code::Moved).with("folder", "Projekte")
    );
    assert!(row.undo_available);
    let undo = fx.undo_of(row.id).unwrap();
    assert_eq!(undo["kind"], json!("move"));
    assert_eq!(undo["from_folder_id"], json!(fx.inbox));
    assert_eq!(undo["to_folder_id"], json!(w.other));
    assert_eq!(undo["uid_after"], json!(77));
    assert_eq!(
        call_err(
            &client,
            "move_email",
            json!({"message_id": fx.mail_a, "target_folder_id": 999})
        )
        .await,
        "No folder with id 999."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_and_delete_need_their_folders() {
    let fx = fx().await;
    fx.writable(3);
    // drop the role folders again
    fx.db
        .write(|c| {
            c.execute(
                "UPDATE folders SET role = NULL WHERE role IN ('archive', 'trash')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let client = fx.connect().await;
    assert_eq!(
        call_err(&client, "archive_email", json!({"message_id": fx.mail_a})).await,
        "This account has no archive folder."
    );
    assert_eq!(
        call_err(&client, "delete_email", json!({"message_id": fx.mail_a})).await,
        "This account has no trash folder."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_and_delete_move_with_undo_data() {
    let fx = fx().await;
    let w = fx.writable(3);
    let client = fx.connect().await;
    let r = call_json(&client, "archive_email", json!({"message_id": fx.mail_a})).await;
    assert_eq!(r["folder_id"], json!(w.archive));
    assert_eq!(
        r["message"],
        json!(format!("Archived email {}.", fx.mail_a))
    );
    let r = call_json(
        &client,
        "delete_email",
        json!({"message_id": fx.mail_b, "folder_id": fx.inbox}),
    )
    .await;
    assert_eq!(r["folder_id"], json!(w.trash));
    assert_eq!(
        r["message"],
        json!(format!("Moved email {} to the trash.", fx.mail_b))
    );
    let log = fx.log();
    assert_eq!(log[0].result, UiMessage::new(Code::Trashed));
    assert_eq!(log[1].result, UiMessage::new(Code::Archived));
    for row in &log {
        assert_eq!(row.kind, Kind::Write);
        assert_eq!(fx.undo_of(row.id).unwrap()["kind"], json!("move"));
    }
    // mail_a is no longer in the inbox
    assert_eq!(
        call_err(
            &client,
            "delete_email",
            json!({"message_id": fx.mail_a, "folder_id": fx.inbox})
        )
        .await,
        format!("Email {} is not in folder {}.", fx.mail_a, fx.inbox)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn set_flags_changes_flags_with_undo_data() {
    let fx = fx().await;
    fx.writable(3);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "set_flags",
        json!({"message_id": fx.mail_b, "seen": true, "flagged": true}),
    )
    .await;
    assert_eq!(r["message_id"], json!(fx.mail_b));
    assert_eq!(
        r["message"],
        json!(format!("Updated the flags of email {}.", fx.mail_b))
    );
    let row = &fx.log()[0];
    assert_eq!(
        row.result,
        UiMessage::new(Code::FlagsBoth)
            .with_message("first", UiMessage::new(Code::FlagSeen))
            .with_message("second", UiMessage::new(Code::FlagMarked))
    );
    let undo = fx.undo_of(row.id).unwrap();
    assert_eq!(undo["kind"], json!("flags"));
    assert_eq!(
        call_err(&client, "set_flags", json!({"message_id": fx.mail_b})).await,
        "Set at least one of seen or flagged."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn set_flags_tells_the_agent_about_a_partial_result() {
    let fx = fx().await;
    let w = fx.writable(3);
    fx.db
        .write(|c| messages::upsert_location(c, fx.mail_b, w.other, 20, &[], &[]))
        .unwrap();
    {
        let mut imap = fx.imap();
        imap.flags.push_back(Ok(()));
        imap.flags
            .push_back(Err(ActionError::Connection("reset".into())));
    }
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "set_flags",
        json!({"message_id": fx.mail_b, "seen": true}),
    )
    .await;
    assert_eq!(
        r["message"],
        json!(format!(
            "Updated the flags of email {}. The change was only applied in some of the email's folders; the user can undo the applied part in the Mailbrain app.",
            fx.mail_b
        ))
    );
    assert_eq!(r["partial"], json!(true));
    assert_eq!(r["locations"], json!(1));
    assert_eq!(r["failed_locations"], json!(1));
    let row = &fx.log()[0];
    assert_eq!(row.result.code, Code::FlagsPartial);
    assert_eq!(
        (
            row.result.params["n"].clone(),
            row.result.params["total"].clone()
        ),
        (json!(1), json!(2))
    );
    assert!(fx.undo_of(row.id).is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn server_failures_are_plain_sentences() {
    let fx = fx().await;
    let w = fx.writable(3);
    let client = fx.connect().await;
    let mv = json!({"message_id": fx.mail_a, "target_folder_id": w.other});
    type Setup = Box<dyn Fn(&mut FakeImapState)>;
    let cases: Vec<(Setup, &str)> = vec![
        (
            Box::new(|s| s.moves.push_back(Err(ActionError::Gone))),
            "The email is no longer in that folder on the server; nothing was changed.",
        ),
        (
            Box::new(|s| s.moves.push_back(Err(ActionError::NotSupported("move")))),
            "The mail server does not support moving emails.",
        ),
        (
            Box::new(|s| s.connect_error = Some(ActionError::Auth)),
            "Sign-in to the mail server failed (wrong or missing password); the user can \
             check it in the Mailbrain app.",
        ),
        (
            Box::new(|s| s.connect_error = Some(ActionError::Connection("timeout".into()))),
            "The mail server could not be reached. Try again later.",
        ),
        (
            Box::new(|s| s.moves.push_back(Err(ActionError::UidValidityChanged))),
            "The folder changed on the server; Mailbrain is re-reading it.",
        ),
    ];
    for (setup, sentence) in cases {
        setup(&mut fx.imap());
        assert_eq!(call_err(&client, "move_email", mv.clone()).await, sentence);
    }
    assert_eq!(fx.log().len(), 5);
    assert!(fx.log().iter().all(|r| !r.ok && r.kind == Kind::Write));
    // nothing internal leaks: no host, no user name
    let texts: String = fx.log().iter().map(|r| r.result.to_stored()).collect();
    assert!(!texts.contains("secret-host"), "{texts}");
}

#[tokio::test(flavor = "multi_thread")]
async fn list_accounts_shows_signatures_and_the_allowed_recipient_count() {
    let fx = fx().await;
    let sig = fx
        .db
        .write(|c| {
            let id = signatures::create(c, fx.acc, "Büro", "Gruß, A", Some("<b>A</b>"), 1)?;
            recipients::add(c, fx.acc, "eva@x.de", 1)?;
            recipients::add(c, fx.acc, "@firma.at", 1)?;
            Ok(id)
        })
        .unwrap();
    // the agent's own level, not the mailbox column (still 1)
    fx.level(2);
    let client = fx.connect().await;
    let r = call_json(&client, "list_accounts", json!({})).await;
    let a = &r["accounts"][0];
    assert_eq!(a["permission_level"], json!(2));
    assert_eq!(
        a["signatures"],
        json!([{"id": sig, "name": "Büro", "is_default": true}])
    );
    assert_eq!(a["allowed_recipients_count"], json!(2));
    let text = r.to_string();
    assert!(!text.contains("Gruß, A") && !text.contains("<b>"), "{text}");
}

/// A second account with one folder; returns the folder id.
fn other_account_folder(fx: &Fx) -> i64 {
    use mailbrain_core::db::access;
    use mailbrain_core::db::accounts::{ImapSecurity, NewAccount};
    use mailbrain_core::db::folders;
    fx.db
        .write(|c| {
            let b = accounts::insert(
                c,
                &NewAccount {
                    address: "b@y.de".into(),
                    imap_host: "imap.y.de".into(),
                    imap_port: 993,
                    imap_security: ImapSecurity::Tls,
                    username: "b".into(),
                    smtp: None,
                },
                1,
            )?;
            // the agent sees the other account, so the refusal is about the move itself
            access::set(c, fx.client_id, b, 3)?;
            let f = folders::upsert(c, b, "Fremd", None)?;
            folders::set_state(c, f, 9, None, 0)?;
            Ok(f)
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_into_another_account_is_refused_with_the_not_in_account_sentence() {
    let fx = fx().await;
    fx.writable(3);
    let foreign = other_account_folder(&fx);
    let client = fx.connect().await;
    let sentence = format!(
        "No email with id {} in the account of folder {foreign}; emails move only within \
         their account.",
        fx.mail_a
    );
    assert_eq!(
        call_err(
            &client,
            "move_email",
            json!({"message_id": fx.mail_a, "target_folder_id": foreign})
        )
        .await,
        sentence
    );
    // the source folder is in the mail's account, the target in another one
    assert_eq!(
        call_err(
            &client,
            "move_email",
            json!({"message_id": fx.mail_a, "folder_id": fx.inbox, "target_folder_id": foreign})
        )
        .await,
        sentence
    );
    assert_eq!(fx.imap().connects, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn send_answers_mention_a_missing_sent_copy_and_a_kept_draft() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "eva@x.de");
    let client = fx.connect().await;
    // the Sent copy fails
    fx.imap()
        .appends
        .push_back(Err(ActionError::Rejected("full".into())));
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert_eq!(r["sent_copy"], json!("failed"));
    assert_eq!(
        r["message"],
        json!("Sent to 1 recipient. A copy could not be saved in the Sent folder.")
    );
    // a sent draft stays on a server without UIDPLUS
    let d = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    fx.imap().caps.uidplus = false;
    fx.imap().searches.push_back(Ok(vec![9]));
    let r = call_json(&client, "send_email", json!({"draft_id": d["draft_id"]})).await;
    assert_eq!(r["draft_removed"], json!(false));
    assert_eq!(
        r["message"],
        json!(
            "Sent to 1 recipient. The mail server cannot remove a single message (no UIDPLUS); \
             the draft stays in the drafts folder."
        )
    );
}

/// The complete answer, keys in order (serde_json keeps insertion order in these tests).
fn assert_exact(actual: &Value, expected: Value) {
    assert_eq!(actual.to_string(), expected.to_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn send_and_forward_answers_keep_their_json() {
    let fx = fx().await;
    fx.writable(3);
    allow(&fx, "eva@x.de");
    let client = fx.connect().await;
    // (a) a new mail to an allowed recipient
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    assert_exact(
        &r,
        json!({"sent": true, "recipients": 1, "sent_copy": "saved",
               "message": "Sent to 1 recipient."}),
    );
    // (b) a blocked Bcc: a draft instead
    let r = call_json(
        &client,
        "send_email",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "bcc": ["mallory@evil.example"],
               "subject": "A", "text": "B"}),
    )
    .await;
    let id = r["draft_id"].as_i64().unwrap();
    assert_exact(
        &r,
        json!({"sent": false, "reason": "recipients not on the allowed list",
               "blocked_recipients": ["mallory@evil.example"], "draft_id": id,
               "message": format!("Not sent: mallory@evil.example is not on the allowed \
                                   recipient list of this account. A draft was saved instead \
                                   (draft_id {id}).")}),
    );
    // (c) a saved draft sent by its id
    let d = call_json(
        &client,
        "create_draft",
        json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "A", "text": "B"}),
    )
    .await;
    let id = d["draft_id"].as_i64().unwrap();
    fx.imap().searches.push_back(Ok(vec![9]));
    let r = call_json(&client, "send_email", json!({"draft_id": id})).await;
    assert_exact(
        &r,
        json!({"sent": true, "recipients": 1, "sent_copy": "saved", "draft_id": id,
               "draft_removed": true, "draft_marked_sent": true,
               "message": "Sent to 1 recipient."}),
    );
}
