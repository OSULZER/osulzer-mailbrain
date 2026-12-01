//! Undoing an entry of the activity log.

use mailbrain_core::actions::service::{ActionRefusal, ActionService};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::util::unix_now;
use tauri::{AppHandle, Emitter, State};

use crate::commands::AppState;
use crate::events;

/// The message for a refused undo. Internal failures and rejected input get one
/// general message; every other refusal carries its own.
fn undo_refusal_message(refusal: &ActionRefusal) -> UiMessage {
    match refusal {
        ActionRefusal::Internal | ActionRefusal::Invalid(_) => UiMessage::new(Code::UndoFailed),
        other => other.message(),
    }
}

/// Runs the undo; the service writes the `undo` activity row itself (also on refusal).
async fn undo_body(
    actions: &ActionService,
    activity_id: i64,
    now: i64,
) -> Result<UiMessage, UiMessage> {
    actions
        .undo(activity_id, now)
        .await
        .map(|outcome| outcome.summary)
        .map_err(|refusal| undo_refusal_message(&refusal))
}

/// Undoes a move/archive/trash or flag change; answers with the summary message. Refused
/// undos are logged too, so the windows are told about a new log entry either way.
#[tauri::command]
pub async fn undo_action(
    activity_id: i64,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<UiMessage, UiMessage> {
    let r = undo_body(&state.actions, activity_id, unix_now()).await;
    let _ = app.emit(events::ACTIVITY_CHANGED, ());
    r
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mailbrain_core::actions::service::ImapActionConnector;
    use mailbrain_core::actions::smtp::LettreSender;
    use mailbrain_core::db::activity::{self, Kind, NewActivity};
    use mailbrain_core::secrets::MemoryStore;
    use mailbrain_core::Db;
    use serde_json::json;

    use super::super::test_support::*;
    use super::*;

    fn offline_actions(db: &Db) -> ActionService {
        ActionService::new(
            db.clone(),
            Arc::new(MemoryStore::default()),
            Arc::new(ImapActionConnector),
            Arc::new(LettreSender),
            Arc::new(|_| {}),
        )
    }

    fn log(
        db: &Db,
        ts: i64,
        tool: &str,
        undo: Option<serde_json::Value>,
        params: serde_json::Value,
    ) -> i64 {
        db.write(|tx| {
            activity::append(
                tx,
                &NewActivity {
                    ts,
                    client_id: None,
                    client_name: "agent",
                    tool,
                    kind: Kind::Write,
                    account_id: Some(1),
                    message_id: Some(7),
                    params: &params,
                    ok: true,
                    result: &UiMessage::legacy("ok"),
                    undo: undo.as_ref(),
                },
            )
        })
        .unwrap()
    }

    fn move_undo(account_id: i64) -> serde_json::Value {
        json!({
            "kind": "move", "account_id": account_id, "message_id": 7,
            "from_folder_id": 1, "to_folder_id": 2,
            "uid_after": null, "uidvalidity_after": null, "message_id_header": null
        })
    }

    #[test]
    fn undo_refusals_are_messages() {
        let (db, id) = setup();
        let actions = offline_actions(&db);
        let week = activity::UNDO_WINDOW_SECS;
        let undone = log(&db, NOW - 10, "move_email", Some(move_undo(id)), json!({}));
        log(&db, NOW - 5, "undo", None, json!({ "undo_of": undone }));
        let expired = log(
            &db,
            NOW - week - 1,
            "move_email",
            Some(move_undo(id)),
            json!({}),
        );
        let plain = log(&db, NOW - 10, "send_email", None, json!({}));

        tauri::async_runtime::block_on(async {
            let cases = [
                (4711, UiMessage::new(Code::UndoEntryUnknown)),
                (undone, UiMessage::new(Code::UndoAlreadyUndone)),
                (expired, UiMessage::new(Code::UndoExpired).with("days", 7)),
                (plain, UiMessage::new(Code::UndoNotUndoable)),
            ];
            for (activity_id, msg) in cases {
                let e = undo_body(&actions, activity_id, NOW).await.unwrap_err();
                assert_eq!(e, msg, "{activity_id}");
            }
        });
        // The service logged each refused undo itself: one row per attempt, none counts as done.
        let undo_rows = db
            .read(|c| activity::list(c, None, None, 50, NOW))
            .unwrap()
            .into_iter()
            .filter(|e| e.tool == "undo" && !e.ok)
            .count();
        assert_eq!(undo_rows, 4);
    }

    #[test]
    fn undo_refusal_messages_come_from_the_refusal() {
        assert_eq!(
            undo_refusal_message(&ActionRefusal::UndoNotLogged),
            UiMessage::new(Code::UndoNotLogged)
        );
        assert_eq!(
            undo_refusal_message(&ActionRefusal::Internal),
            UiMessage::new(Code::UndoFailed)
        );
        assert_eq!(
            undo_refusal_message(&ActionRefusal::Gone).code,
            Code::RefusalGone
        );
    }
}
