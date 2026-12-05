//! forward_email against the fakes: the allowed-recipient gate (review focus 1) and
//! attachments that vanished or are too large (review focus 2).

use std::sync::{Arc, Weak};

use serde_json::json;

use super::*;
use crate::actions::compose::FileAttachment;
use crate::actions::testing::FakeAttachmentSource;
use crate::db::attachments;
use crate::mail::model::PartInfo;

fn req(f: &Fx, to: &[&str], cc: &[&str], bcc: &[&str]) -> ForwardRequest {
    let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
    ForwardRequest {
        message_id: f.msg,
        to: v(to),
        cc: v(cc),
        bcc: v(bcc),
        text: "Zur Info.".into(),
        signature: SignatureChoice::None,
        include_attachments: true,
        language: None,
    }
}

fn file(name: &str, mime: &str, data: &[u8]) -> FileAttachment {
    FileAttachment {
        filename: name.into(),
        content_type: mime.into(),
        data: data.to_vec(),
    }
}

fn pdf() -> FileAttachment {
    file("rechnung.pdf", "application/pdf", b"%PDF-1.4 rechnung")
}

fn txt() -> FileAttachment {
    file("notiz.txt", "text/plain", b"eine Notiz")
}

impl Fx {
    /// Adds an attachment row to the fixture mail (`inline`: an image without disposition).
    fn attach(&self, part: &str, name: &str, mime: &str, encoding: Option<&str>, size: u32) {
        let p = PartInfo {
            part: part.into(),
            mime_type: mime.into(),
            charset: None,
            encoding: encoding.map(str::to_string),
            size,
            filename: Some(name.into()),
            is_attachment: true,
            disposition: None,
        };
        self.db
            .write(|c| {
                attachments::sync_for_message(c, self.msg, &[p], None, u64::MAX, |_, _| true)?;
                Ok(())
            })
            .unwrap();
    }

    /// The fixture mail with a PDF and a text attachment; the source serves both.
    fn with_files(&self) -> Arc<FakeAttachmentSource> {
        self.attach("2", "rechnung.pdf", "application/pdf", Some("base64"), 400);
        self.attach("3", "notiz.txt", "text/plain", None, 10);
        self.source(Ok(vec![pdf(), txt()]))
    }

    fn source(&self, r: Result<Vec<FileAttachment>, ActionRefusal>) -> Arc<FakeAttachmentSource> {
        let src = Arc::new(FakeAttachmentSource::new(r));
        let weak: Weak<FakeAttachmentSource> = Arc::downgrade(&src);
        self.svc.set_attachment_source(weak);
        src
    }

    fn delete_original(&self) {
        self.db
            .write(|c| {
                c.execute("DELETE FROM messages WHERE id = ?1", [self.msg])?;
                Ok(())
            })
            .unwrap();
    }
}

/// `(file name, bytes)` of every attachment part of a mail.
fn files_in(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let m = mail_parser::MessageParser::default().parse(bytes).unwrap();
    m.attachments()
        .map(|p| {
            (
                p.attachment_name().unwrap_or("").to_string(),
                p.contents().to_vec(),
            )
        })
        .collect()
}

/// The decoded text part with LF line ends.
fn plain_of(bytes: &[u8]) -> String {
    let m = mail_parser::MessageParser::default().parse(bytes).unwrap();
    m.body_text(0).unwrap().replace("\r\n", "\n")
}

fn expected_files() -> Vec<(String, Vec<u8>)> {
    vec![
        ("rechnung.pdf".into(), pdf().data),
        ("notiz.txt".into(), txt().data),
    ]
}

// ------------------------------------------- sent

#[tokio::test]
async fn a_forward_with_one_attachment_names_it_in_the_singular() {
    let f = fx();
    f.allow("@firma.at");
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    let _src = f.source(Ok(vec![pdf()]));
    let o = f
        .svc
        .forward(req(&f, &["Chef <chef@firma.at>"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(
        o.summary,
        with_attachments(UiMessage::new(Code::Forwarded).with("n", 1), 1)
    );
}

#[tokio::test]
async fn a_forward_uses_the_account_mail_language_unless_the_agent_chooses() {
    let f = fx();
    f.allow("@firma.at");
    f.db.write(|c| crate::db::accounts::set_mail_language(c, f.acc, Some(Lang::En)))
        .unwrap();
    let mut r = req(&f, &["chef@firma.at"], &[], &[]);
    r.include_attachments = false;
    f.svc.forward(r.clone(), &f.g()).await.unwrap();
    r.language = Some(Lang::De);
    f.svc.forward(r, &f.g()).await.unwrap();
    let sends = f.sends();
    let en = text(&sends[0].1);
    assert!(en.contains("Subject: Fwd: Rechnung"), "{en}");
    assert!(
        plain_of(&sends[0].1).contains(
            "-------- Forwarded Message --------
Subject: Rechnung
"
        ),
        "{en}"
    );
    let de = text(&sends[1].1);
    assert!(de.contains("Subject: WG: Rechnung"), "{de}");
    assert!(plain_of(&sends[1].1).contains("-------- Weitergeleitete Nachricht --------"));
}

#[tokio::test]
async fn an_allowed_forward_is_sent_with_the_attachments_and_a_sent_copy() {
    let f = fx();
    f.allow("@firma.at");
    let src = f.with_files();
    let o = f
        .svc
        .forward(
            req(&f, &["Chef <chef@firma.at>"], &[], &["me@x.de"]),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(
        result_json(&o.result),
        json!({
            "sent": true,
            "recipients": 2,
            "attachments": 2,
            "forwarded_message_id": f.msg,
            "sent_copy": "saved",
        })
    );
    assert_eq!(
        o.summary,
        with_attachments(UiMessage::new(Code::Forwarded).with("n", 2), 2)
    );
    assert_eq!(
        (o.account_id, o.message_id, o.undo),
        (f.acc, Some(f.msg), None)
    );
    assert_eq!(src.calls(), vec![(f.acc, f.msg)]);
    let sends = f.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].0, vec!["chef@firma.at", "me@x.de"]);
    assert_eq!(files_in(&sends[0].1), expected_files());
    let body = text(&sends[0].1);
    assert!(body.contains("Subject: WG: Rechnung"), "{body}");
    assert!(!body.contains("In-Reply-To"), "{body}");
    let plain = plain_of(&sends[0].1);
    assert!(plain.starts_with("Zur Info."), "{plain}");
    assert!(
        plain.contains("-------- Weitergeleitete Nachricht --------\nBetreff: Rechnung\n"),
        "{plain}"
    );
    assert!(plain.contains("\n\nHallo\nWelt"), "{plain}");
    let st = f.state();
    assert_eq!(st.appended.len(), 1);
    assert_eq!(st.appended[0].0, "Gesendet");
    assert_eq!(files_in(&st.appended[0].2), expected_files());
    drop(st);
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn gmail_gets_no_sent_append_for_a_forward() {
    let f = fx_with("imap.gmail.com");
    f.allow("@firma.at");
    let _src = f.with_files();
    let o = f
        .svc
        .forward(req(&f, &["chef@firma.at"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent_copy"], json!("not_needed"));
    assert_eq!(f.sends().len(), 1);
    assert!(f.state().appended.is_empty());
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn a_forward_to_three_recipients_is_logged_as_a_coded_result() {
    let f = fx();
    f.allow("@x.de");
    let _src = f.with_files();
    let mut r = req(&f, &["a@x.de", "b@x.de"], &["c@x.de"], &[]);
    r.include_attachments = false;
    let o = f.svc.forward(r, &f.g()).await.unwrap();
    let id = f.log("forward_email", &o);
    let stored: String =
        f.db.read(|c| {
            Ok(
                c.query_row("SELECT result FROM activity_log WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(stored, r#"{"code":"forwarded","params":{"n":3}}"#);
}

#[tokio::test]
async fn without_attachments_no_file_parts_are_sent_and_nothing_is_fetched() {
    let f = fx();
    let src = f.with_files();
    let mut r = req(&f, &["me@x.de"], &[], &[]);
    r.include_attachments = false;
    let o = f.svc.forward(r, &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["attachments"], json!(0));
    assert_eq!(o.summary, UiMessage::new(Code::Forwarded).with("n", 1));
    assert!(src.calls().is_empty());
    assert!(files_in(&f.sends()[0].1).is_empty());
}

#[tokio::test]
async fn the_signature_follows_the_choice() {
    let f = fx();
    f.db.write(|c| signatures::create(c, f.acc, "Std", "Olli Text", None, 1))
        .unwrap();
    let mut r = req(&f, &["me@x.de"], &[], &[]);
    r.signature = SignatureChoice::Default;
    f.svc.forward(r, &f.g()).await.unwrap();
    let plain = plain_of(&f.sends()[0].1);
    let sig = plain.find("\n-- \nOlli Text").expect("signature");
    assert!(sig < plain.find("Weitergeleitete Nachricht").unwrap());
}

#[tokio::test]
async fn a_forward_draft_keeps_the_language_it_was_composed_in() {
    let f = fx();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let mut r = req(&f, &["evil@x.com"], &[], &[]);
    r.include_attachments = false;
    r.language = Some(Lang::En);
    let o = f.svc.forward(r, &f.g()).await.unwrap();
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    assert_eq!(f.draft(id).mail_language, Some(Lang::En));
    // The account language changes afterwards: the draft stays English.
    f.db.write(|c| crate::db::accounts::set_mail_language(c, f.acc, Some(Lang::De)))
        .unwrap();
    f.allow("evil@x.com");
    f.state().searches.push_back(Ok(vec![31]));
    f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    let plain = plain_of(&f.sends()[0].1);
    assert!(
        plain.contains("-------- Forwarded Message --------"),
        "{plain}"
    );
}

// ------------------------------------------- review focus 1: the gate

#[tokio::test]
async fn a_forward_to_an_outside_address_becomes_a_draft_with_the_attachments() {
    let f = fx();
    let src = f.with_files();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let o = f
        .svc
        .forward(req(&f, &["evil@x.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert!(f.sends().is_empty(), "nothing may be sent");
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["evil@x.com"])
    );
    assert_eq!(result_json(&o.result)["forwarded_message_id"], json!(f.msg));
    assert_eq!(o.message_id, Some(f.msg));
    assert_eq!(o.summary, blocked_summary(Code::DraftCreated));
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    let d = f.draft(id);
    assert_eq!((d.forward_of, d.forward_attachments), (Some(f.msg), true));
    assert_eq!(d.subject, "WG: Rechnung");
    assert_eq!(d.text, "Zur Info.");
    assert_eq!((d.folder_id, d.uid), (Some(f.drafts), Some(31)));
    {
        let st = f.state();
        assert_eq!(st.appended.len(), 1);
        assert_eq!(st.appended[0].0, "Entwürfe");
        assert_eq!(files_in(&st.appended[0].2), expected_files());
    }

    // Sending the saved draft goes through the same gate.
    f.state().searches.push_back(Ok(vec![31]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(result_json(&o.result)["forwarded_message_id"], json!(f.msg));
    assert!(f.sends().is_empty());
    assert_eq!(src.calls().len(), 1, "a blocked draft send fetches nothing");

    // Once allowed, it is sent with the attachments fetched again.
    f.allow("evil@x.com");
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true), "{o:?}");
    assert_eq!(result_json(&o.result)["forwarded_message_id"], json!(f.msg));
    assert_eq!(src.calls(), vec![(f.acc, f.msg), (f.acc, f.msg)]);
    assert_eq!(
        o.summary,
        with_attachments(UiMessage::new(Code::Sent).with("n", 1), 2)
    );
    let sends = f.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(files_in(&sends[0].1), expected_files());
    let body = text(&sends[0].1);
    assert!(body.contains("Subject: WG: Rechnung"), "{body}");
    assert!(plain_of(&sends[0].1).contains("Weitergeleitete Nachricht --------\nBetreff: Rechnung"));
    assert!(f.draft(id).sent_at.is_some());
}

#[tokio::test]
async fn sending_a_forward_draft_with_one_attachment_names_it_in_the_singular() {
    let f = fx();
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    let _src = f.source(Ok(vec![pdf()]));
    f.state().appends.push_back(Ok(Some((4, 31))));
    let o = f
        .svc
        .forward(req(&f, &["evil@x.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();

    f.allow("evil@x.com");
    f.state().searches.push_back(Ok(vec![31]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true), "{o:?}");
    assert_eq!(
        o.summary,
        with_attachments(UiMessage::new(Code::Sent).with("n", 1), 1)
    );
}

#[tokio::test]
async fn a_disallowed_bcc_blocks_the_forward() {
    let f = fx();
    f.allow("@firma.at");
    let o = f
        .svc
        .forward(
            req(&f, &["ok@firma.at"], &["chef@firma.at"], &["spy@evil.com"]),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.sends().is_empty());
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["spy@evil.com"])
    );
    assert!(result_json(&o.result)["draft_id"].as_i64().is_some());
}

#[tokio::test]
async fn a_display_name_trick_is_judged_by_the_real_address_for_forwards() {
    let f = fx();
    f.allow("buchhaltung@firma.at");
    let o = f
        .svc
        .forward(
            req(&f, &["\"buchhaltung@firma.at\" <evil@x.com>"], &[], &[]),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.sends().is_empty());
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["evil@x.com"])
    );
}

#[tokio::test]
async fn level_2_is_refused_without_fetching_or_connecting() {
    let f = fx();
    let src = f.with_files();
    f.level(2);
    assert_eq!(
        f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await,
        Err(ActionRefusal::Permission { needed: 3, have: 2 })
    );
    assert!(src.calls().is_empty());
    assert_eq!(f.state().connects, 0);
    assert!(f.sends().is_empty());
    f.level(3);
    assert!(f
        .svc
        .forward(req(&f, &["me@x.de"], &[], &[]), &f.g())
        .await
        .is_ok());
}

#[tokio::test]
async fn an_unknown_message_is_not_found() {
    let f = fx();
    let mut r = req(&f, &["me@x.de"], &[], &[]);
    r.message_id = 9999;
    assert_eq!(f.svc.forward(r, &f.g()).await, Err(ActionRefusal::NotFound));
}

// ------------------------------------------- review focus 2: vanished or too large

#[tokio::test]
async fn too_large_by_estimate_is_refused_without_fetching() {
    let f = fx();
    // base64: 34_000_000 encoded bytes are about 25.5 MB decoded, over the 18 MB limit.
    f.attach("2", "video.mp4", "video/mp4", Some("base64"), 34_000_000);
    let src = f.source(Ok(vec![pdf()]));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::TooLarge { draft: false }));
    assert!(src.calls().is_empty());
    assert!(f.sends().is_empty());
    assert!(f.state().appended.is_empty());
    assert_eq!(
        ActionRefusal::TooLarge { draft: false }.to_string(),
        "The attachments are too large to forward (over 18 MB); forward without attachments \
         (include_attachments: false) or save them with save_attachment."
    );
}

#[test]
fn the_forward_limit_fits_a_25_mb_smtp_limit_after_base64() {
    assert_eq!(FORWARD_MAX_BYTES, 18_000_000);
    // base64 grows by 4/3 plus line breaks (76 chars + CRLF)
    const { assert!(FORWARD_MAX_BYTES * 4 / 3 * 78 / 76 < 25_000_000) };
    assert!(ActionRefusal::TooLarge { draft: false }
        .to_string()
        .contains("(over 18 MB)"));
    assert_eq!(
        ActionRefusal::TooLarge { draft: true }.message(),
        UiMessage::new(Code::RefusalTooLargeSend).with("mb", 18)
    );
}

#[tokio::test]
async fn an_smtp_size_rejection_refuses_the_forward_as_too_large() {
    let f = fx();
    f.smtp
        .results
        .lock()
        .unwrap()
        .push_back(Err(ActionError::TooLarge("552 5.3.4 too big".into())));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::MessageTooLarge));
    assert_eq!(
        ActionRefusal::MessageTooLarge.to_string(),
        "The mail server refused the message because it is too large."
    );
    assert_eq!(
        ActionRefusal::MessageTooLarge.message(),
        UiMessage::new(Code::RefusalMessageTooLarge)
    );
}

#[tokio::test]
async fn too_large_after_fetching_is_refused() {
    let f = fx();
    f.attach("2", "a.bin", "application/octet-stream", None, 100);
    let big = vec![0u8; FORWARD_MAX_BYTES as usize + 1];
    let src = f.source(Ok(vec![file("a.bin", "application/octet-stream", &big)]));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::TooLarge { draft: false }));
    assert_eq!(src.calls(), vec![(f.acc, f.msg)]);
    assert!(f.sends().is_empty());
    assert!(f.state().appended.is_empty());
}

#[tokio::test]
async fn one_vanished_attachment_refuses_the_whole_forward() {
    let f = fx();
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    let _src = f.source(Err(ActionRefusal::Gone));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::Gone));
    assert!(f.sends().is_empty());
    assert!(f.state().appended.is_empty(), "no draft either");
}

#[tokio::test]
async fn fewer_files_than_attachments_are_refused() {
    let f = fx();
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    f.attach("3", "notiz.txt", "text/plain", None, 10);
    let _src = f.source(Ok(vec![pdf()]));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::AttachmentNotFetched));
    assert!(f.sends().is_empty());
}

#[tokio::test]
async fn an_inline_image_is_not_forwarded() {
    // Only an inline image: nothing to fetch, even a huge one does not count.
    let f = fx();
    f.attach("2", "logo.png", "image/png", Some("base64"), 90_000_000);
    let src = f.source(Ok(vec![]));
    let o = f
        .svc
        .forward(req(&f, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["attachments"], json!(0));
    assert_eq!(result_json(&o.result)["inline_images_skipped"], json!(1));
    assert!(src.calls().is_empty());
    assert!(files_in(&f.sends()[0].1).is_empty());
}

#[tokio::test]
async fn skipped_inline_images_are_counted_next_to_the_forwarded_files() {
    let f = fx();
    let _src = f.with_files();
    f.attach("4", "logo.png", "image/png", Some("base64"), 900);
    f.attach("5", "banner.gif", "image/gif", Some("base64"), 900);
    let o = f
        .svc
        .forward(req(&f, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["attachments"], json!(2));
    assert_eq!(result_json(&o.result)["inline_images_skipped"], json!(2));
    assert_eq!(files_in(&f.sends()[0].1), expected_files());
}

#[tokio::test]
async fn without_a_source_a_forward_with_attachments_fails_without_it_works() {
    let f = fx();
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::AttachmentsUnavailable));
    assert!(f.sends().is_empty());
    let mut r = req(&f, &["me@x.de"], &[], &[]);
    r.include_attachments = false;
    assert!(f.svc.forward(r, &f.g()).await.is_ok());

    // A mail without attachments needs no source.
    let f = fx();
    let o = f
        .svc
        .forward(req(&f, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["attachments"], json!(0));

    // A dropped source counts as missing.
    let f = fx();
    f.attach("2", "rechnung.pdf", "application/pdf", None, 40);
    drop(f.source(Ok(vec![pdf()])));
    let r = f.svc.forward(req(&f, &["me@x.de"], &[], &[]), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::AttachmentsUnavailable));
}

/// A blocked forward saved as a draft; returns `(draft id, source)`.
async fn saved_forward_draft(f: &Fx) -> (i64, Arc<FakeAttachmentSource>) {
    let src = f.with_files();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let o = f
        .svc
        .forward(req(f, &["evil@x.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    f.allow("evil@x.com");
    f.state().searches.push_back(Ok(vec![31]));
    (result_json(&o.result)["draft_id"].as_i64().unwrap(), src)
}

#[tokio::test]
async fn a_draft_whose_original_was_deleted_is_gone_and_stays() {
    let f = fx();
    let (id, _src) = saved_forward_draft(&f).await;
    f.delete_original();
    assert_eq!(f.draft(id).forward_of, None);
    assert_eq!(
        f.svc.send(SendRequest::DraftId(id), &f.g()).await,
        Err(ActionRefusal::Gone)
    );
    assert!(f.sends().is_empty());
    assert_eq!(f.draft(id).sent_at, None);
    assert!(!f.calls().iter().any(|c| c.starts_with("remove")));
}

#[tokio::test]
async fn a_draft_whose_attachment_vanished_is_gone_and_stays() {
    let f = fx();
    let (id, src) = saved_forward_draft(&f).await;
    *src.result.lock().unwrap() = Err(ActionRefusal::Gone);
    assert_eq!(
        f.svc.send(SendRequest::DraftId(id), &f.g()).await,
        Err(ActionRefusal::Gone)
    );
    assert!(f.sends().is_empty());
    assert_eq!(f.draft(id).sent_at, None);
}

#[tokio::test]
async fn a_draft_without_attachments_does_not_fetch() {
    let f = fx();
    let src = f.with_files();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let mut r = req(&f, &["evil@x.com"], &[], &[]);
    r.include_attachments = false;
    let o = f.svc.forward(r, &f.g()).await.unwrap();
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    assert!(!f.draft(id).forward_attachments);
    f.allow("evil@x.com");
    f.state().searches.push_back(Ok(vec![31]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert!(src.calls().is_empty());
    assert!(files_in(&f.sends()[0].1).is_empty());
}

#[tokio::test]
async fn a_draft_forwarded_without_attachments_whose_original_was_deleted_is_gone() {
    let f = fx();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let mut r = req(&f, &["evil@x.com"], &[], &[]);
    r.include_attachments = false;
    let o = f.svc.forward(r, &f.g()).await.unwrap();
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    assert!(f.draft(id).is_forward);
    f.allow("evil@x.com");
    f.state().searches.push_back(Ok(vec![31]));
    f.delete_original();
    assert_eq!(
        f.svc.send(SendRequest::DraftId(id), &f.g()).await,
        Err(ActionRefusal::Gone)
    );
    assert!(f.sends().is_empty());
    assert_eq!(f.draft(id).sent_at, None);
}

#[tokio::test]
async fn a_blocked_stored_forward_draft_fetches_nothing_even_without_a_source() {
    let f = fx();
    let src = f.with_files();
    f.state().appends.push_back(Ok(Some((4, 31))));
    let o = f
        .svc
        .forward(req(&f, &["evil@x.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    assert_eq!(src.calls().len(), 1);
    drop(src);
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["evil@x.com"])
    );
    assert_eq!(result_json(&o.result)["draft_id"], json!(id));
}

#[tokio::test]
async fn too_large_on_a_draft_send_says_not_sent() {
    let f = fx();
    let (id, src) = saved_forward_draft(&f).await;
    let big = vec![0u8; FORWARD_MAX_BYTES as usize + 1];
    *src.result.lock().unwrap() = Ok(vec![file("a.bin", "application/octet-stream", &big), txt()]);
    let r = f.svc.send(SendRequest::DraftId(id), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::TooLarge { draft: true }));
    let e = r.unwrap_err();
    assert_eq!(e.message().code, Code::RefusalTooLargeSend);
    assert_eq!(
        ActionRefusal::TooLarge { draft: false }.message().code,
        Code::RefusalTooLargeForward
    );
    assert_eq!(
        e.to_string(),
        ActionRefusal::TooLarge { draft: false }.to_string()
    );
    assert!(f.sends().is_empty());
    assert_eq!(f.draft(id).sent_at, None);
}

// ------------------------------------------- the original's text is missing

impl Fx {
    /// The fixture mail without its decoded text; `attempts`: its `text` queue entry
    /// (`None` = no entry).
    fn without_text(&self, attempts: Option<u32>) {
        self.db
            .write(|c| {
                c.execute(
                    "UPDATE messages SET body_text = NULL WHERE id = ?1",
                    [self.msg],
                )?;
                if let Some(n) = attempts {
                    crate::db::queue::enqueue(c, "message", self.msg, "text")?;
                    c.execute(
                        "UPDATE index_queue SET attempts = ?1 WHERE object_id = ?2 AND stage = 'text'",
                        rusqlite::params![n, self.msg],
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }
}

#[tokio::test]
async fn a_forward_without_the_original_text_is_refused_before_anything_happens() {
    for (attempts, expected) in [
        (Some(0), ActionRefusal::TextPending),
        (Some(4), ActionRefusal::TextPending),
        (Some(5), ActionRefusal::TextUnavailable),
        (None, ActionRefusal::TextUnavailable),
    ] {
        let f = fx();
        let src = f.with_files();
        f.without_text(attempts);
        // allowed and blocked recipients alike: nothing sent, no draft appended
        for to in ["me@x.de", "evil@x.com"] {
            let r = f.svc.forward(req(&f, &[to], &[], &[]), &f.g()).await;
            assert_eq!(r, Err(expected.clone()), "{attempts:?} {to}");
        }
        assert!(src.calls().is_empty(), "nothing fetched");
        assert!(f.sends().is_empty());
        assert!(f.state().appended.is_empty());
        assert_eq!(f.state().connects, 0);
    }
    assert_eq!(
        ActionRefusal::TextPending.to_string(),
        "The original email's text has not been downloaded yet; try again in a moment. \
         Nothing was sent."
    );
    assert_eq!(
        ActionRefusal::TextUnavailable.to_string(),
        "The original email's text could not be downloaded, so it cannot be forwarded. \
         Nothing was sent."
    );
    assert_eq!(
        ActionRefusal::TextPending.message(),
        UiMessage::new(Code::RefusalTextPending)
    );
    assert_eq!(
        ActionRefusal::TextUnavailable.message(),
        UiMessage::new(Code::RefusalTextUnavailable)
    );
}

#[tokio::test]
async fn a_stored_forward_draft_without_the_original_text_is_refused_and_kept() {
    for (attempts, expected) in [
        (Some(1), ActionRefusal::TextPending),
        (Some(5), ActionRefusal::TextUnavailable),
    ] {
        let f = fx();
        let (id, src) = saved_forward_draft(&f).await;
        f.without_text(attempts);
        let appended = f.state().appended.len();
        assert_eq!(
            f.svc.send(SendRequest::DraftId(id), &f.g()).await,
            Err(expected),
            "{attempts:?}"
        );
        assert_eq!(src.calls().len(), 1, "only the first forward fetched");
        assert!(f.sends().is_empty());
        assert_eq!(f.state().appended.len(), appended);
        assert_eq!(f.draft(id).sent_at, None);
        assert!(!f.calls().iter().any(|c| c.starts_with("remove")));
    }
}

// ------------------------------------------- agent keyword

#[tokio::test]
async fn a_forward_marks_the_sent_copy() {
    let f = fx();
    f.allow("@firma.at");
    f.agent_keyword(Some("Agent"));
    let o = f
        .svc
        .forward(
            ForwardRequest {
                include_attachments: false,
                ..req(&f, &["chef@firma.at"], &[], &[])
            },
            &f.g(),
        )
        .await
        .unwrap();
    match &o.result {
        crate::actions::results::ForwardResult::Forwarded(r) => {
            assert_eq!(
                r.agent_keyword,
                Some(crate::actions::results::AgentKeyword::Set)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        f.appended(),
        vec![(
            "Gesendet".to_string(),
            vec!["\\Seen".to_string(), "Agent".to_string()]
        )]
    );
}

#[tokio::test]
async fn a_forward_with_a_refused_keyword_saves_the_sent_copy_without_it() {
    let f = fx();
    f.allow("@firma.at");
    f.agent_keyword(Some("Agent"));
    f.state().reject_keywords = true;
    let o = f
        .svc
        .forward(
            ForwardRequest {
                include_attachments: false,
                ..req(&f, &["chef@firma.at"], &[], &[])
            },
            &f.g(),
        )
        .await
        .unwrap();
    match &o.result {
        crate::actions::results::ForwardResult::Forwarded(r) => {
            assert_eq!(
                r.agent_keyword,
                Some(crate::actions::results::AgentKeyword::Failed)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        f.appended(),
        vec![("Gesendet".to_string(), vec!["\\Seen".to_string()])]
    );
    assert_eq!(
        o.summary,
        with_note(
            UiMessage::new(Code::Forwarded).with("n", 1),
            Code::AgentKeywordFailed
        )
    );
}

#[tokio::test]
async fn a_blocked_forward_saves_a_marked_unread_draft() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    let o = f
        .svc
        .forward(
            ForwardRequest {
                include_attachments: false,
                ..req(&f, &["evil@x.com"], &[], &[])
            },
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(result_json(&o.result)["agent_keyword"], json!("set"));
    assert_eq!(
        f.appended(),
        vec![(
            "Entwürfe".to_string(),
            vec!["\\Draft".to_string(), "Agent".to_string()]
        )]
    );
}
