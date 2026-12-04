//! mark_processed against the fakes: local state first, the optional server keyword on every
//! location, and a server that refuses keywords (review focus 5).

use super::*;
use crate::db::processed;

impl Fx {
    fn keyword(&self, on: bool) {
        self.db
            .write(|c| accounts::set_processed_keyword(c, self.acc, on))
            .unwrap();
    }

    fn mark(&self) -> Option<processed::Processed> {
        self.db.read(|c| processed::get(c, self.msg, None)).unwrap()
    }
}

#[tokio::test]
async fn mark_then_unmark_locally_without_connection() {
    let f = fx();
    f.level(1);
    let o = f
        .svc
        .mark_processed(f.msg, Some("erledigt".into()), true, "agent-a", &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedMarked));
    assert_eq!(
        result_json(&o.result),
        json!({ "message_id": f.msg, "processed": true, "server_keyword": "off" })
    );
    assert!(o.undo.is_none());
    assert_eq!((o.account_id, o.message_id), (f.acc, Some(f.msg)));
    let p = f.mark().unwrap();
    assert_eq!(
        (p.note.as_deref(), p.client_name.as_str()),
        (Some("erledigt"), "agent-a")
    );
    // keyword off: no connection at all
    assert_eq!(f.state().connects, 0);

    let o = f
        .svc
        .mark_processed(f.msg, None, false, "agent-b", &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedUnmarked));
    assert_eq!(result_json(&o.result)["processed"], json!(false));
    assert!(f.mark().is_none());
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn marks_only_the_mailbox_the_agent_may_and_leaves_the_others() {
    let f = fx();
    let b =
        f.db.write(|c| {
            let b = accounts::insert(c, &crate::db::testutil::new_account("b@x.de"), 1)?;
            let inbox = folders::upsert(c, b, "INBOX", Some(FolderRole::Inbox))?;
            messages::upsert_location(c, f.msg, inbox, 20, &[], &[])?;
            processed::mark(c, f.msg, b, Some("von B"), "agent-b", 5)?;
            Ok(b)
        })
        .unwrap();
    let only_a = Grants::Client {
        client_id: 1,
        levels: [(f.acc, 1)].into(),
    };
    let in_a = |f: &Fx| {
        f.db.read(|c| processed::get(c, f.msg, Some(&[f.acc])))
            .unwrap()
    };
    let in_b = |f: &Fx| f.db.read(|c| processed::get(c, f.msg, Some(&[b]))).unwrap();
    f.svc
        .mark_processed(f.msg, Some("von A".into()), true, "agent-a", &only_a)
        .await
        .unwrap();
    assert_eq!(in_a(&f).unwrap().note.as_deref(), Some("von A"));
    let kept = in_b(&f).unwrap();
    assert_eq!(
        (
            kept.note.as_deref(),
            kept.client_name.as_str(),
            kept.processed_at
        ),
        (Some("von B"), "agent-b", 5)
    );
    // removing the mark in A leaves B marked
    let o = f
        .svc
        .mark_processed(f.msg, None, false, "agent-a", &only_a)
        .await
        .unwrap();
    assert_eq!(o.result.mark_removed, Some(true));
    assert!(in_a(&f).is_none());
    assert_eq!(in_b(&f).unwrap().note.as_deref(), Some("von B"));
    // a second unmark in A finds nothing there, although B is still marked
    let o = f
        .svc
        .mark_processed(f.msg, None, false, "agent-a", &only_a)
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedWasNot));
}

#[tokio::test]
async fn note_is_trimmed_and_blank_means_none() {
    let f = fx();
    f.svc
        .mark_processed(f.msg, Some("  hallo \n".into()), true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(f.mark().unwrap().note.as_deref(), Some("hallo"));
    for blank in ["", "   \n\t"] {
        f.svc
            .mark_processed(f.msg, Some(blank.into()), true, "a", &f.g())
            .await
            .unwrap();
        assert_eq!(f.mark().unwrap().note, None, "{blank:?}");
    }
}

#[tokio::test]
async fn too_long_note_is_invalid_and_nothing_changes() {
    let f = fx();
    f.keyword(true);
    let r = f
        .svc
        .mark_processed(f.msg, Some("x".repeat(2001)), true, "a", &f.g())
        .await;
    assert!(matches!(r, Err(ActionRefusal::Invalid(_))), "{r:?}");
    assert!(f.mark().is_none());
    assert_eq!(f.state().connects, 0);
    // exactly the limit is fine
    f.svc
        .mark_processed(f.msg, Some("x".repeat(2000)), true, "a", &f.g())
        .await
        .unwrap();
}

#[tokio::test]
async fn unknown_message_is_not_found() {
    let f = fx();
    let r = f.svc.mark_processed(9999, None, true, "a", &f.g()).await;
    assert!(matches!(r, Err(ActionRefusal::NotFound)), "{r:?}");
    assert!(f.mark().is_none());
}

#[tokio::test]
async fn keyword_on_sets_and_removes_on_every_location() {
    let f = fx();
    f.level(1);
    f.keyword(true);
    f.add_location(f.archive, 20);
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("set"));
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedMarked));
    assert_eq!(
        f.calls(),
        vec![
            "flags INBOX 1 10 +$Bearbeitet -".to_string(),
            "flags Archiv 2 20 +$Bearbeitet -".to_string(),
        ]
    );
    let (connects, logouts) = {
        let s = f.state();
        (s.connects, s.logouts)
    };
    assert_eq!((connects, logouts), (1, 1));

    let o = f
        .svc
        .mark_processed(f.msg, None, false, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("removed"));
    let calls = f.calls();
    assert_eq!(calls[2], "flags INBOX 1 10 + -$Bearbeitet");
    assert_eq!(calls[3], "flags Archiv 2 20 + -$Bearbeitet");
    assert!(f.mark().is_none());
}

#[tokio::test]
async fn server_without_keyword_support_keeps_the_local_mark() {
    let f = fx();
    f.level(1);
    f.keyword(true);
    f.state().reject_keywords = true;
    let o = f
        .svc
        .mark_processed(f.msg, Some("n".into()), true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("failed"));
    assert_eq!(
        o.summary,
        with_note(UiMessage::new(Code::ProcessedMarked), Code::KeywordFailed)
    );
    assert!(f.mark().is_some());
    assert_eq!(f.state().logouts, 1);
}

#[tokio::test]
async fn connection_failure_is_a_failed_keyword_not_an_error() {
    let f = fx();
    f.keyword(true);
    f.state().connect_error = Some(ActionError::Connection("down".into()));
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("failed"));
    assert!(f.mark().is_some());
}

#[tokio::test]
async fn keyword_on_some_locations_only_is_partial() {
    let f = fx();
    f.keyword(true);
    f.add_location(f.archive, 20);
    {
        let mut s = f.state();
        s.flags.push_back(Ok(()));
        s.flags
            .push_back(Err(ActionError::Rejected("NO [CANNOT] no".into())));
    }
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("partial"));
    assert_eq!(
        o.summary,
        with_note(UiMessage::new(Code::ProcessedMarked), Code::KeywordPartial)
    );
    assert!(f.mark().is_some());
    // all failing stays "failed"
    {
        let mut s = f.state();
        for _ in 0..2 {
            s.flags
                .push_back(Err(ActionError::Rejected("NO [CANNOT] no".into())));
        }
    }
    let o = f
        .svc
        .mark_processed(f.msg, None, false, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("failed"));
}

#[tokio::test]
async fn mark_processed_without_a_location_does_not_connect() {
    let f = fx();
    f.keyword(true);
    // The mail loses its last location (a sync pass) after the call picked its account but
    // before it got the account lock.
    let guard = f.svc.lock(f.acc).await;
    let g = f.g();
    let call = f.svc.mark_processed(f.msg, None, true, "a", &g);
    let vanish = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.db.write(|c| {
            c.execute(
                "DELETE FROM message_locations WHERE message_id = ?1",
                [f.msg],
            )?;
            Ok(())
        })
        .unwrap();
        drop(guard);
    };
    let (o, ()) = tokio::join!(call, vanish);
    let o = o.unwrap();
    assert_eq!(
        result_json(&o.result)["server_keyword"],
        json!("no_location")
    );
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedMarked));
    assert!(f.mark().is_some());
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn mark_processed_with_every_location_gone_is_no_location() {
    let f = fx();
    f.keyword(true);
    f.add_location(f.archive, 20);
    {
        let mut s = f.state();
        for _ in 0..2 {
            s.flags.push_back(Err(ActionError::Gone));
        }
    }
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(
        result_json(&o.result)["server_keyword"],
        json!("no_location")
    );
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedMarked));
    assert_eq!(f.state().logouts, 1);
    // a refused STORE and a connection error stay failures
    f.state()
        .flags
        .push_back(Err(ActionError::Rejected("NO".into())));
    f.state()
        .flags
        .push_back(Err(ActionError::Rejected("NO".into())));
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("failed"));
    f.state().connect_error = Some(ActionError::Connection("down".into()));
    let o = f
        .svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["server_keyword"], json!("failed"));
}

#[tokio::test]
async fn unmarking_reports_whether_there_was_a_mark() {
    let f = fx();
    let o = f
        .svc
        .mark_processed(f.msg, None, false, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["mark_removed"], json!(false));
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedWasNot));
    f.svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    let o = f
        .svc
        .mark_processed(f.msg, None, false, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["mark_removed"], json!(true));
    assert_eq!(o.summary, UiMessage::new(Code::ProcessedUnmarked));
}

#[tokio::test]
async fn a_note_with_processed_false_is_invalid_and_changes_nothing() {
    let f = fx();
    f.keyword(true);
    f.svc
        .mark_processed(f.msg, None, true, "a", &f.g())
        .await
        .unwrap();
    let connects = f.state().connects;
    let r = f
        .svc
        .mark_processed(f.msg, Some("weg damit".into()), false, "a", &f.g())
        .await;
    assert_eq!(r, Err(ActionRefusal::NoteWithoutMark));
    assert!(f.mark().is_some());
    assert_eq!(f.state().connects, connects);
    // a blank note is no note
    let o = f
        .svc
        .mark_processed(f.msg, Some("  ".into()), false, "a", &f.g())
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["mark_removed"], json!(true));
}
