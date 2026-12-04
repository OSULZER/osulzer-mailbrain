//! The attachment surface of the MCP server over real HTTP: search hits and filter, the
//! attachment list of get_email, get_attachment and save_attachment.

mod common;

use common::{call_err, call_json, fx, Fx, INJECTION};
use mailbrain_core::actions::imap_actions::ActionError;
use mailbrain_core::db::activity::Kind;
use mailbrain_core::db::attachments::{self, AttachmentStatus};
use mailbrain_core::db::chunks;
use mailbrain_core::mail::model::PartInfo;
use serde_json::{json, Value};

/// Adds an attachment to the mail (part `part`, status from the type) and returns its id.
fn attach(fx: &Fx, message: i64, part: &str, name: &str, mime: &str, size: u32) -> i64 {
    let p = PartInfo {
        part: part.into(),
        mime_type: mime.into(),
        charset: None,
        encoding: None,
        size,
        filename: Some(name.into()),
        is_attachment: true,
        disposition: None,
    };
    let part = part.to_string();
    fx.db
        .write(|c| {
            attachments::sync_for_message(c, message, &[p], Some(1), u64::MAX, |m, _| {
                m == "text/plain" || m == "application/pdf"
            })?;
            Ok(c.query_row(
                "SELECT id FROM attachments WHERE message_id = ?1 AND part = ?2",
                rusqlite::params![message, part],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

/// Marks the attachment done with `text` and indexes the text as one chunk.
fn extracted(fx: &Fx, message: i64, id: i64, name: &str, text: &str) {
    fx.db
        .write(|c| {
            attachments::set_done(c, id, text, None, 1)?;
            chunks::replace_for_attachment(
                c,
                id,
                message,
                &format!("Anhang: {name}"),
                &[text.to_string()],
            )
        })
        .unwrap();
}

fn log_len(fx: &Fx) -> usize {
    fx.log().len()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_word_only_in_an_attachment_finds_the_mail_inside_the_untrusted_marking() {
    let fx = fx().await;
    let id = attach(&fx, fx.mail_a, "2", "vertrag.pdf", "application/pdf", 100);
    extracted(
        &fx,
        fx.mail_a,
        id,
        "vertrag.pdf",
        &format!("Kuendigungsfrist drei Monate. {INJECTION}"),
    );
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "search_emails",
        json!({"query": "Kuendigungsfrist"}),
    )
    .await;
    let hits = r["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{r}");
    let hit = &hits[0];
    assert_eq!(hit["message_id"], json!(fx.mail_a));
    assert_eq!(hit["attachment"]["attachment_id"], json!(id));
    assert_eq!(hit["has_attachments"], json!(true));
    // snippet and file name are third-party text: only below mail_content
    let snippet = hit["mail_content"]["snippet"].as_str().unwrap();
    assert!(snippet.contains("Kuendigungsfrist"), "{snippet}");
    assert_eq!(
        hit["attachment"]["mail_content"]["filename"],
        json!("vertrag.pdf")
    );
    let mut outside = hit.clone();
    outside.as_object_mut().unwrap().remove("mail_content");
    outside["attachment"]
        .as_object_mut()
        .unwrap()
        .remove("mail_content");
    let outside = outside.to_string();
    assert!(
        !outside.contains("Kuendigungsfrist") && !outside.contains("vertrag"),
        "{outside}"
    );
    assert!(r["notice"].as_str().unwrap().contains("mail_content"));
    // a hit from the mail's own text names no attachment
    let r = call_json(&client, "search_emails", json!({"query": "anbei"})).await;
    assert_eq!(r["hits"][0]["attachment"], Value::Null);
    assert_eq!(r["hits"][0]["has_attachments"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn has_attachment_filters_both_ways() {
    let fx = fx().await;
    attach(&fx, fx.mail_a, "2", "a.pdf", "application/pdf", 100);
    let client = fx.connect().await;
    let ids = |r: &Value| -> Vec<i64> {
        let mut v: Vec<i64> = r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["message_id"].as_i64().unwrap())
            .collect();
        v.sort();
        v
    };
    let q = "Rechnung";
    let all = call_json(&client, "search_emails", json!({"query": q})).await;
    let with = call_json(
        &client,
        "search_emails",
        json!({"query": q, "has_attachment": true}),
    )
    .await;
    let without = call_json(
        &client,
        "search_emails",
        json!({"query": q, "has_attachment": false}),
    )
    .await;
    assert_eq!(ids(&with), vec![fx.mail_a]);
    assert!(!ids(&without).contains(&fx.mail_a));
    assert!(ids(&all).contains(&fx.mail_a));
    assert_eq!(
        ids(&all).len(),
        ids(&with).len() + ids(&without).len(),
        "{all}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn get_email_lists_its_attachments() {
    let fx = fx().await;
    let id = attach(&fx, fx.mail_a, "2", "notiz.txt", "text/plain", 10);
    let img = attach(&fx, fx.mail_a, "3", "bild.png", "image/png", 99);
    let client = fx.connect().await;
    let e = call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    let list = e["attachments"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{e}");
    assert_eq!(list[0]["attachment_id"], json!(id));
    assert_eq!(
        list[0]["mime_type"],
        Value::Null,
        "mime type is mail content"
    );
    assert_eq!(list[0]["mail_content"]["filename"], json!("notiz.txt"));
    assert_eq!(list[0]["mail_content"]["mime_type"], json!("text/plain"));
    assert_eq!(list[0]["size"], json!(10));
    assert_eq!(list[0]["text_status"], json!("pending"));
    assert_eq!(list[0]["inline"], json!(false));
    assert_eq!(list[1]["attachment_id"], json!(img));
    assert_eq!(list[1]["text_status"], json!("skipped_type"));
    // an image without "Content-Disposition: attachment" is shown inside the mail
    assert_eq!(list[1]["inline"], json!(true));
    // a mail without attachments has an empty list
    let e = call_json(&client, "get_email", json!({"message_id": fx.mail_b})).await;
    assert_eq!(e["attachments"], json!([]));
    // list_emails does not list names, only the flag
    let l = call_json(
        &client,
        "list_emails",
        json!({"since": "2020-01-01", "limit": 50}),
    )
    .await;
    let flag = |m: i64| {
        l["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["message_id"] == json!(m))
            .unwrap()["has_attachments"]
            .clone()
    };
    assert_eq!(
        (flag(fx.mail_a), flag(fx.mail_b)),
        (json!(true), json!(false))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn get_attachment_returns_paged_text_inside_the_untrusted_marking() {
    let fx = fx().await;
    let id = attach(&fx, fx.mail_a, "2", "notiz.txt", "text/plain", 10);
    extracted(
        &fx,
        fx.mail_a,
        id,
        "notiz.txt",
        &format!("0123456789 {INJECTION}"),
    );
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "get_attachment",
        json!({"attachment_id": id, "offset": 5, "max_chars": 6}),
    )
    .await;
    assert_eq!(r["mail_content"]["text"], json!("56789 "));
    assert_eq!(r["mail_content"]["filename"], json!("notiz.txt"));
    assert_eq!(r["attachment_id"], json!(id));
    assert_eq!(r["message_id"], json!(fx.mail_a));
    assert_eq!(r["truncated"], json!(true));
    assert_eq!(r["offset"], json!(5));
    assert_eq!(r["next_offset"], json!(11));
    assert_eq!(r["total_chars"], json!(11 + INJECTION.chars().count()));
    assert!(r["notice"].as_str().unwrap().contains("mail_content"));
    let mut outside = r.clone();
    outside.as_object_mut().unwrap().remove("mail_content");
    assert!(!outside.to_string().contains("56789"), "{outside}");
    // the rest
    let r = call_json(
        &client,
        "get_attachment",
        json!({"attachment_id": id, "offset": 11}),
    )
    .await;
    assert_eq!(r["mail_content"]["text"], json!(INJECTION));
    assert_eq!(r["truncated"], json!(false));
    assert_eq!(r["next_offset"], Value::Null);
    let log = fx.log();
    assert_eq!(log.len(), 2, "one row per call");
    for row in &log {
        assert_eq!(
            (row.tool.as_str(), row.kind, row.ok),
            ("get_attachment", Kind::Read, true)
        );
        assert_eq!(row.message_id, Some(fx.mail_a));
    }
    assert_eq!(fx.imap().connects, 0, "stored text needs no server");
}

#[tokio::test(flavor = "multi_thread")]
async fn get_attachment_extracts_a_pending_attachment_on_demand() {
    let fx = fx().await;
    fx.writable(1);
    let id = attach(&fx, fx.mail_a, "2", "notiz.txt", "text/plain", 12);
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"Hallo Anhang".to_vec());
    let client = fx.connect().await;
    let r = call_json(&client, "get_attachment", json!({"attachment_id": id})).await;
    assert_eq!(r["mail_content"]["text"], json!("Hallo Anhang"));
    assert_eq!(r["text_status"], json!("done"));
    // an unsupported type: metadata and a plain explanation, no text
    let img = attach(&fx, fx.mail_a, "3", "bild.png", "image/png", 5);
    let r = call_json(&client, "get_attachment", json!({"attachment_id": img})).await;
    assert_eq!(r["mail_content"]["text"], Value::Null);
    assert_eq!(r["text_status"], json!("skipped_type"));
    assert_eq!(
        r["note"],
        json!("Text extraction is not supported for this file type.")
    );
    assert_eq!(log_len(&fx), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn save_attachment_returns_the_path_of_the_saved_file() {
    let fx = fx().await;
    fx.writable(2);
    let id = attach(&fx, fx.mail_a, "2", "vertrag.pdf", "application/pdf", 8);
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"%PDF-xyz".to_vec());
    let client = fx.connect().await;
    let r = call_json(&client, "save_attachment", json!({"attachment_id": id})).await;
    let path = std::path::PathBuf::from(r["mail_content"]["path"].as_str().unwrap());
    assert!(path.is_absolute(), "{path:?}");
    assert!(
        path.starts_with(std::fs::canonicalize(&fx.save_dir).unwrap_or(fx.save_dir.clone()))
            || path.starts_with(&fx.save_dir),
        "{path:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-xyz");
    assert_eq!(path.file_name().unwrap(), "vertrag.pdf");
    // never file content in the answer
    assert!(!r.to_string().contains("%PDF"), "{r}");
    // the same name is not overwritten
    let r2 = call_json(&client, "save_attachment", json!({"attachment_id": id})).await;
    assert_ne!(r2["mail_content"]["path"], r["mail_content"]["path"]);
    let log = fx.log();
    assert_eq!(log.len(), 2, "one row per call");
    for row in &log {
        assert_eq!(
            (row.tool.as_str(), row.kind, row.ok),
            ("save_attachment", Kind::Write, true)
        );
        assert_eq!(row.message_id, Some(fx.mail_a));
        assert_eq!(row.account_id, Some(fx.acc));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_saved_path_with_a_hostile_file_name_stays_inside_the_untrusted_marking() {
    let fx = fx().await;
    fx.writable(2);
    let name = format!("{INJECTION}.txt");
    let id = attach(&fx, fx.mail_a, "2", &name, "text/plain", 5);
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"hallo".to_vec());
    let client = fx.connect().await;
    let r = call_json(&client, "save_attachment", json!({"attachment_id": id})).await;
    assert!(r["mail_content"]["path"]
        .as_str()
        .unwrap()
        .contains(INJECTION));
    assert!(r["notice"].as_str().unwrap().contains("mail_content"));
    let mut outside = r.clone();
    outside.as_object_mut().unwrap().remove("mail_content");
    assert!(!outside.to_string().contains(INJECTION), "{outside}");
}

#[tokio::test(flavor = "multi_thread")]
async fn descriptions_name_the_untrusted_attachment_fields() {
    let fx = fx().await;
    let client = fx.connect().await;
    let tools = client.list_all_tools().await.unwrap();
    for n in [
        "search_emails",
        "get_email",
        "get_attachment",
        "save_attachment",
    ] {
        let d = tools
            .iter()
            .find(|t| t.name == n)
            .and_then(|t| t.description.as_deref())
            .unwrap();
        assert!(
            d.contains("mail_content") && d.contains("third-party"),
            "{n}: {d}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Task 4: the tools check the caller's grants, not the account level"]
async fn refusals_are_one_sentence_and_each_call_writes_one_row() {
    let fx = fx().await;
    fx.writable(1);
    let client = fx.connect().await;
    let mut expected_rows = 0;
    let mut check = |rows: usize| {
        expected_rows += 1;
        assert_eq!(rows, expected_rows, "one row per call");
    };

    // unknown attachment
    for tool in ["get_attachment", "save_attachment"] {
        assert_eq!(
            call_err(&client, tool, json!({"attachment_id": 9999})).await,
            "Attachment not found."
        );
        check(log_len(&fx));
    }

    // level 1 may read but not save
    let id = attach(&fx, fx.mail_a, "2", "a.txt", "text/plain", 5);
    assert_eq!(
        call_err(&client, "save_attachment", json!({"attachment_id": id})).await,
        "This account allows level 1 actions only; save_attachment needs level 2. The user \
         can raise the level in the Mailbrain app."
    );
    check(log_len(&fx));
    fx.writable(2);

    // mail not on the server any more (nothing served); get_attachment only gets there
    // for an attachment whose text was never extracted
    assert_eq!(
        call_err(&client, "get_attachment", json!({"attachment_id": id})).await,
        "This email is no longer on the mail server and its attachment text was never \
         extracted."
    );
    check(log_len(&fx));
    assert_eq!(
        call_err(&client, "save_attachment", json!({"attachment_id": id})).await,
        "This email is no longer on the mail server; the extracted text is still available \
         via get_attachment."
    );
    check(log_len(&fx));

    // too large
    let big = attach(
        &fx,
        fx.mail_a,
        "3",
        "riesig.txt",
        "text/plain",
        200 * 1024 * 1024,
    );
    for tool in ["get_attachment", "save_attachment"] {
        fx.db
            .write(|c| attachments::set_status(c, big, AttachmentStatus::SkippedSize))
            .unwrap();
        assert_eq!(
            call_err(&client, tool, json!({"attachment_id": big})).await,
            "The attachment is larger than 100 MB."
        );
        check(log_len(&fx));
    }

    // login and connection
    fx.imap().connect_error = Some(ActionError::Auth);
    assert_eq!(
        call_err(&client, "save_attachment", json!({"attachment_id": id})).await,
        "Sign-in to the mail server failed (wrong or missing password); the user can check \
         it in the Mailbrain app."
    );
    check(log_len(&fx));
    fx.imap().connect_error = Some(ActionError::Connection("x".into()));
    assert_eq!(
        call_err(&client, "get_attachment", json!({"attachment_id": id})).await,
        "The mail server could not be reached. Try again later."
    );
    check(log_len(&fx));

    // the save folder is blocked by a file
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"hello".to_vec());
    std::fs::create_dir_all(fx.save_dir.parent().unwrap()).unwrap();
    std::fs::write(&fx.save_dir, b"not a folder").unwrap();
    assert_eq!(
        call_err(&client, "save_attachment", json!({"attachment_id": id})).await,
        "The file could not be saved in the target folder."
    );
    check(log_len(&fx));

    let log = fx.log();
    for row in &log {
        assert!(!row.ok);
        assert!(
            row.result.code.as_str().starts_with("error_"),
            "{:?}",
            row.result
        );
        let kind = if row.tool == "save_attachment" {
            Kind::Write
        } else {
            Kind::Read
        };
        assert_eq!(row.kind, kind, "{}", row.tool);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_status_reports_attachment_counts() {
    let fx = fx().await;
    let a = attach(&fx, fx.mail_a, "2", "a.txt", "text/plain", 5);
    attach(&fx, fx.mail_a, "3", "b.txt", "text/plain", 5);
    fx.db
        .write(|c| attachments::set_done(c, a, "x", None, 1))
        .unwrap();
    let client = fx.connect().await;
    let s = call_json(&client, "get_sync_status", json!({})).await;
    assert_eq!(
        s["index"]["attachments"],
        json!({"total": 2, "done": 1, "failed": 0, "skipped_size": 0})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_descriptions_say_save_returns_a_path_never_content() {
    let fx = fx().await;
    let client = fx.connect().await;
    let tools = client.list_all_tools().await.unwrap();
    let d = |n: &str| {
        tools
            .iter()
            .find(|t| t.name == n)
            .and_then(|t| t.description.as_deref())
            .unwrap()
            .to_string()
    };
    let save = d("save_attachment");
    assert!(save.contains("local file path"), "{save}");
    assert!(
        save.contains("listed document, image, audio and video types and zip")
            && save.contains(".txt"),
        "{save}"
    );
    // Only zip among the archives keeps its name.
    assert!(!save.contains("archives, audio"), "{save}");
    assert!(save.contains("never") && save.contains("content"), "{save}");
    assert!(
        save.contains("Requires permission level 2 on the account."),
        "{save}"
    );
    let get = d("get_attachment");
    assert!(get.contains("text") && get.contains("offset"), "{get}");
    let t = tools.iter().find(|t| t.name == "save_attachment").unwrap();
    assert_eq!(t.annotations.as_ref().unwrap().read_only_hint, Some(false));
    let t = tools.iter().find(|t| t.name == "get_attachment").unwrap();
    assert_eq!(t.annotations.as_ref().unwrap().read_only_hint, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unsafe_file_type_gets_txt_and_a_static_note_outside_mail_content() {
    let fx = fx().await;
    fx.writable(2);
    let id = attach(
        &fx,
        fx.mail_a,
        "2",
        "rechnung.pdf.lnk",
        "application/octet-stream",
        4,
    );
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"data".to_vec());
    let client = fx.connect().await;
    let r = call_json(&client, "save_attachment", json!({"attachment_id": id})).await;
    let path = r["mail_content"]["path"].as_str().unwrap();
    assert!(path.ends_with("rechnung.pdf.lnk.txt"), "{path}");
    assert_eq!(
        r["note"],
        "The file type is not on the list of safe types, so \".txt\" was appended to the name."
    );
    let mut outside = r.clone();
    outside.as_object_mut().unwrap().remove("mail_content");
    assert!(!outside.to_string().contains("rechnung"), "{outside}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_safe_file_type_gets_no_note() {
    let fx = fx().await;
    fx.writable(2);
    let id = attach(&fx, fx.mail_a, "2", "vertrag.pdf", "application/pdf", 4);
    fx.imap()
        .parts
        .insert(("INBOX".into(), 1, "2".into()), b"data".to_vec());
    let client = fx.connect().await;
    let r = call_json(&client, "save_attachment", json!({"attachment_id": id})).await;
    assert!(r.get("note").is_none(), "{r}");
}
