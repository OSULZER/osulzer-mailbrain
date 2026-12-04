//! The processed mark: local bookkeeping (level 1), plus the optional `$Bearbeitet` IMAP
//! keyword on the server when the account opted in.

use super::*;
use crate::actions::results::{Processed, ServerKeyword};
use crate::db::processed;
use crate::util::unix_now;

/// The IMAP keyword set on the server when an account opted in.
pub const PROCESSED_KEYWORD: &str = "$Bearbeitet";

/// How far the keyword got on the server.
enum KeywordResult {
    /// Every location that still exists has it (or had it removed).
    All,
    /// At least one location got it and at least one failed.
    Partial,
    Failed,
    /// The mail has no location left on the server in this account: nothing to change, and
    /// not a failure.
    NoLocation,
}

impl ActionService {
    /// Level 1. Marks the mail as processed (`processed: true`, with an optional note) or
    /// removes the mark, in the one mailbox the action resolves to (marks in the mail's other
    /// mailboxes stay as they are). The local state is written first; then, when the mail's account
    /// opted in, the keyword is set (or removed) on every location of that account. A server
    /// problem never fails the call: it shows as `server_keyword: "failed"` (or `"partial"`
    /// when only some locations got it). A mail without any location left on the server is
    /// `server_keyword: "no_location"`: no login, no failure. A note with `processed: false`
    /// is `NoteWithoutMark`.
    pub async fn mark_processed(
        &self,
        message_id: i64,
        note: Option<String>,
        processed: bool,
        client_name: &str,
        grants: &Grants,
    ) -> Result<ActionOutcome<Processed>, ActionRefusal> {
        let note = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        if note.is_some() && !processed {
            return Err(ActionRefusal::NoteWithoutMark);
        }
        let account_id = self.account_of(message_id, None, None, 1, grants).await?;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 1, grants).await?;

        let client = client_name.to_string();
        let now = unix_now();
        // whether a mark was removed (always true when marking)
        let had_mark = self
            .write(move |c| {
                if processed {
                    processed::mark(c, message_id, account_id, note.as_deref(), &client, now)
                        .map(|_| true)
                } else {
                    processed::unmark(c, message_id, account_id)
                }
            })
            .await?;

        let keyword = if account.processed_keyword {
            match self.apply_keyword(&account, message_id, processed).await {
                KeywordResult::All if processed => ServerKeyword::Set,
                KeywordResult::All => ServerKeyword::Removed,
                KeywordResult::Partial => ServerKeyword::Partial,
                KeywordResult::Failed => ServerKeyword::Failed,
                KeywordResult::NoLocation => ServerKeyword::NoLocation,
            }
        } else {
            ServerKeyword::Off
        };

        let mut summary = UiMessage::new(match (processed, had_mark) {
            (true, _) => Code::ProcessedMarked,
            (false, true) => Code::ProcessedUnmarked,
            (false, false) => Code::ProcessedWasNot,
        });
        match keyword {
            ServerKeyword::Failed => summary = with_note(summary, Code::KeywordFailed),
            ServerKeyword::Partial => summary = with_note(summary, Code::KeywordPartial),
            _ => {}
        }
        Ok(ActionOutcome {
            summary,
            result: Processed {
                message_id,
                processed,
                server_keyword: keyword,
                mark_removed: (!processed).then_some(had_mark),
            },
            undo: None,
            account_id,
            message_id: Some(message_id),
        })
    }

    /// Sets or removes the keyword on every location of the mail in `account`, over one
    /// connection. Locations that vanished are skipped. `NoLocation` when there was none to
    /// change (no connection is opened) or every one had vanished; `Partial` when some
    /// locations got it and others failed; `Failed` when others failed and none got it (or
    /// the server could not be reached).
    async fn apply_keyword(&self, account: &Account, message_id: i64, set: bool) -> KeywordResult {
        match self.keyword_on_locations(account, message_id, set).await {
            // nothing was tried or every location was gone: not a server failure
            Ok((0, false)) => KeywordResult::NoLocation,
            Ok((applied, false)) if applied > 0 => KeywordResult::All,
            Ok((applied, true)) if applied > 0 => KeywordResult::Partial,
            _ => KeywordResult::Failed,
        }
    }

    /// `(locations changed, whether any failed)`; `Err` when nothing could be tried.
    async fn keyword_on_locations(
        &self,
        account: &Account,
        message_id: i64,
        set: bool,
    ) -> Result<(usize, bool), ActionRefusal> {
        let account_id = account.id;
        let locs: Vec<Location> = self
            .read(move |c| {
                Ok(lookup::locations(c, message_id)?
                    .into_iter()
                    .filter(|l| l.account_id == account_id)
                    .collect())
            })
            .await?;
        if locs.is_empty() {
            // no password read, no connection
            return Ok((0, false));
        }
        let password = self.password(account_id).await?;
        let mut conn = self.connect(account, &password).await?;
        let (add, remove): (&[&str], &[&str]) = if set {
            (&[PROCESSED_KEYWORD], &[])
        } else {
            (&[], &[PROCESSED_KEYWORD])
        };
        let mut applied = 0;
        let mut failed = false;
        for loc in &locs {
            let Some(uv) = loc.uidvalidity else {
                self.changed(account_id);
                failed = true;
                continue;
            };
            match conn.set_flags(&loc.path, uv, loc.uid, add, remove).await {
                Ok(()) => applied += 1,
                Err(ActionError::Gone) => {}
                Err(e) => {
                    // mapped for its side effect: a changed UIDVALIDITY asks for a re-read
                    let _ = self.refuse(account_id, e);
                    failed = true;
                }
            }
        }
        conn.logout().await;
        Ok((applied, failed))
    }
}
