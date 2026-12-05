//! Moves on a Gmail account against the fakes: archiving into "All Mail", undoing it, moves
//! out of "All Mail", and Gmail's views (skipped folders) as targets.

use serde_json::json;

use super::*;

const ALL_MAIL: &str = "[Gmail]/Alle Nachrichten";

/// A Gmail account: the archive is the server-announced "All Mail", the fixture mail is in
/// INBOX (UID 10) and in All Mail (UID 500), and "[Gmail]/Wichtig" is a skipped view.
/// Returns the fixture and the view's folder id.
fn fx_gmail() -> (Fx, i64) {
    let f = fx_with("imap.gmail.com");
    f.state().caps.gmail = true;
    let (acc, archive) = (f.acc, f.archive);
    let view =
        f.db.write(|c| {
            c.execute(
                "UPDATE folders SET path = ?1 WHERE id = ?2",
                rusqlite::params![ALL_MAIL, archive],
            )?;
            let view = folders::upsert_full(c, acc, "[Gmail]/Wichtig", None, false, true)?;
            folders::set_state(c, view, 7, None, 0)?;
            Ok(view)
        })
        .unwrap();
    f.add_location(f.archive, 500);
    (f, view)
}

fn flags(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn gmail_archive_moves_inbox_to_all_mail_and_keeps_one_all_mail_location() {
    let (f, _) = fx_gmail();
    // Gmail answers the move with the UID the mail already has in All Mail.
    f.state().moves.push_back(Ok(Some((2, 500))));
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    assert_eq!(f.calls(), vec![format!("move INBOX 1 10 -> {ALL_MAIL}")]);
    assert_eq!(
        f.locations(),
        vec![(f.archive, 500, flags(&["\\Answered"]))]
    );
    assert_eq!(o.summary, UiMessage::new(Code::Archived));
    let u = o.undo.unwrap();
    assert_eq!(u["from_folder_id"], json!(f.inbox));
    assert_eq!(u["to_folder_id"], json!(f.archive));
    assert_eq!(u["uid_after"], json!(500));

    // Without a reported UID the existing All Mail location stays as it was.
    let (f, _) = fx_gmail();
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    assert_eq!(f.locations(), vec![(f.archive, 500, vec![])]);
    assert_eq!(o.undo.unwrap()["from_folder_id"], json!(f.inbox));
}

#[tokio::test]
async fn undo_of_a_gmail_archive_moves_back_to_inbox_and_all_mail_stays() {
    let (f, _) = fx_gmail();
    f.state().moves.push_back(Ok(Some((2, 500))));
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    let id = f.log("archive_email", &o);
    f.state().moves.push_back(Ok(Some((1, 12))));
    let r = f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::Undone));
    assert_eq!(
        f.calls(),
        vec![
            format!("move INBOX 1 10 -> {ALL_MAIL}"),
            format!("move {ALL_MAIL} 2 500 -> INBOX"),
        ]
    );
    // Gmail keeps every mail in All Mail: the INBOX location comes back once, and the
    // All Mail location stays (the sync would never add an old UID again).
    assert_eq!(
        f.locations(),
        vec![
            (f.archive, 500, flags(&["\\Answered"])),
            (f.inbox, 12, flags(&["\\Answered"])),
        ]
    );
}

#[tokio::test]
async fn gmail_moves_out_of_all_mail_keep_it_there_except_into_the_trash() {
    let (f, _) = fx_gmail();
    f.state().moves.push_back(Ok(Some((6, 30))));
    f.svc
        .move_to(f.msg, Some(f.archive), f.other, &f.g())
        .await
        .unwrap();
    assert_eq!(
        f.locations(),
        vec![
            (f.inbox, 10, flags(&["\\Answered"])),
            (f.archive, 500, vec![]),
            (f.other, 30, vec![]),
        ]
    );

    // The trash takes the mail out of All Mail too.
    let (f, _) = fx_gmail();
    f.svc.trash(f.msg, Some(f.archive), &f.g()).await.unwrap();
    assert_eq!(f.locations(), vec![(f.inbox, 10, flags(&["\\Answered"]))]);

    // Another server's archive is an ordinary folder: the location moves.
    let f = fx();
    f.add_location(f.archive, 500);
    f.svc
        .move_to(f.msg, Some(f.archive), f.other, &f.g())
        .await
        .unwrap();
    assert_eq!(f.locations(), vec![(f.inbox, 10, flags(&["\\Answered"]))]);
}

#[tokio::test]
async fn a_gmail_view_is_refused_as_a_target() {
    let (f, view) = fx_gmail();
    let r = f.svc.move_to(f.msg, None, view, &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::ViewFolder));
    let refusal = r.unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "That folder is a Gmail view (Important/Starred) and cannot be used as a target."
    );
    assert_eq!(refusal.message(), UiMessage::new(Code::RefusalViewFolder));

    // A role folder the user pointed at a view is refused the same way.
    let acc = f.acc;
    f.db.write(|c| {
        folders::set_role_override(c, acc, FolderRole::Archive, Some("[Gmail]/Wichtig"))
    })
    .unwrap();
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::ViewFolder)
    );
    assert_eq!(f.state().connects, 0, "nothing reaches the server");
    assert_eq!(f.locations().len(), 2);
}

#[tokio::test]
async fn gmail_with_a_keyword_marks_the_draft_but_appends_no_sent_copy() {
    let (f, _) = fx_gmail();
    f.agent_keyword(Some("Agent"));
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(d.result["agent_keyword"], json!("set"));
    assert_eq!(f.appended()[0].1, vec!["\\Draft", "Agent"]);
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(f.appended().len(), 1, "no Sent copy for Gmail");
    let s = sent_of(&o.result);
    assert_eq!(s.sent_copy, SentCopy::NotNeeded);
    assert_eq!(s.agent_keyword, None);
}
