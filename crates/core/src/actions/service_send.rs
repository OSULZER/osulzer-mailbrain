//! Sending: the allowed-recipient gate, SMTP submission, Sent copy and draft removal.

use super::*;
use crate::actions::allowed;
use crate::actions::prepare::{prepare_draft, stored_lang};
use crate::actions::results::{AgentKeyword, MailSent, NotSent, SendResult, SentCopy, SentDraft};
use crate::db::drafts::Draft;
use crate::util::unix_now;

/// Why a sent draft stayed on the server (agent-facing).
const KEPT_NO_UIDPLUS: &str =
    "the mail server cannot remove a single message (no UIDPLUS); the draft stays in the drafts folder";
const KEPT_FAILED: &str = "the draft could not be removed from the drafts folder";

/// A saved draft as found in its drafts folder right before sending.
struct FoundDraft {
    folder: Folder,
    uidvalidity: u32,
    uid: u32,
}

/// What `submit` did: nothing sent (the outcome names the blocked recipients and the
/// draft), or sent with the Sent copy state and, for a saved draft, its removal and mark.
pub(super) enum Submitted {
    Blocked(ActionOutcome<NotSent>),
    Sent {
        copy: SentCopy,
        keyword: Option<AgentKeyword>,
        removal: Option<Result<(), &'static str>>,
        marked: Option<bool>,
    },
}

impl ActionService {
    /// Level 3. Sends only when every envelope recipient (To, Cc, Bcc) is allowed; otherwise
    /// saves a draft (or keeps the given one) and names the blocked addresses. A saved draft
    /// is sent (its stored version) only while it still exists in the drafts folder. A
    /// forward draft gets the original's attachments again; if the original or one of them
    /// is gone, nothing is sent and the draft stays.
    pub async fn send(
        &self,
        req: SendRequest,
        grants: &Grants,
    ) -> Result<ActionOutcome<SendResult>, ActionRefusal> {
        let account_id = match &req {
            SendRequest::New(m) => m.account_id,
            SendRequest::DraftId(id) => {
                let id = *id;
                self.read(move |c| drafts::get(c, id)).await?.account_id
            }
        };
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 3, grants).await?;
        let acc = account.clone();
        let now = unix_now();
        let mut forwarded_files = 0;
        let (composed, new_draft, existing) = match req {
            SendRequest::New(m) => {
                let (composed, d) = self.read(move |c| prepare_new(c, &acc, &m, now)).await?;
                (composed, Some(d), None)
            }
            SendRequest::DraftId(id) => {
                let d = self.read(move |c| drafts::get(c, id)).await?;
                if d.sent_at.is_some() {
                    return Err(ActionRefusal::DraftAlreadySent);
                }
                let is_forward = d.is_forward;
                // A forward whose original is gone (deleted or reference cleared) is `Gone`.
                let gone = move |e| match e {
                    ActionRefusal::NotFound if is_forward => ActionRefusal::Gone,
                    e => e,
                };
                let mut files = vec![];
                if is_forward {
                    // The gate first, on the draft without attachments: a blocked send
                    // downloads nothing (`submit` checks the real envelope again).
                    let (draft, a) = (d.clone(), acc.clone());
                    let probe = self
                        .read(move |c| Ok(prepare_draft(c, &a, &draft, vec![], now)))
                        .await
                        .and_then(|r| r)
                        .map_err(gone)?;
                    let blocked = self.blocked(&account, &probe).await?;
                    if !blocked.is_empty() {
                        return self
                            .not_sent(&account, &probe, None, Some(&d), blocked)
                            .await
                            .map(|o| o.map(SendResult::NotSent));
                    }
                    if d.forward_attachments {
                        let m = d.forward_of.ok_or(ActionRefusal::Gone)?;
                        let lang = stored_lang(&d);
                        files =
                            self.forward_files(account_id, m, lang)
                                .await
                                .map_err(|e| match e {
                                    ActionRefusal::TooLarge { .. } => {
                                        ActionRefusal::TooLarge { draft: true }
                                    }
                                    e => e,
                                })?;
                    }
                }
                forwarded_files = files.len();
                let draft = d.clone();
                let composed = self
                    .read(move |c| Ok(prepare_draft(c, &acc, &draft, files, now)))
                    .await
                    .and_then(|r| r)
                    .map_err(gone)?;
                (composed, None, Some(d))
            }
        };

        let (copy, keyword, removal, marked) = match self
            .submit(&account, &composed, new_draft, existing.as_ref(), now)
            .await?
        {
            Submitted::Blocked(outcome) => return Ok(outcome.map(SendResult::NotSent)),
            Submitted::Sent {
                copy,
                keyword,
                removal,
                marked,
            } => (copy, keyword, removal, marked),
        };

        let n = composed.envelope_recipients.len();
        let mut summary = UiMessage::new(Code::Sent).with("n", n);
        if forwarded_files > 0 {
            summary = with_attachments(summary, forwarded_files);
        }
        if copy == SentCopy::Failed {
            summary = with_note(summary, Code::SentCopyFailed);
        }
        if keyword == Some(AgentKeyword::Failed) {
            summary = with_note(summary, Code::AgentKeywordFailed);
        }
        if matches!(removal, Some(Err(_))) {
            summary = with_note(summary, Code::DraftNotRemoved);
        }
        if marked == Some(false) {
            summary = with_note(summary, Code::DraftNotMarkedSent);
        }
        let draft = existing.as_ref().map(|d| SentDraft {
            draft_id: d.id,
            draft_removed: matches!(removal, Some(Ok(()))),
            draft_note: removal.and_then(Result::err),
            draft_marked_sent: marked == Some(true),
            forwarded_message_id: d.forward_of,
        });
        Ok(ActionOutcome {
            summary,
            result: SendResult::Sent(MailSent {
                recipients: n,
                sent_copy: copy,
                agent_keyword: keyword,
                draft,
            }),
            undo: None,
            account_id,
            message_id: None,
        })
    }

    /// The allowed-recipient gate, then SMTP, the Sent copy and (for a saved draft) its
    /// removal. Blocked recipients save the new mail as a draft (or keep the given one).
    /// Called with the account lock held and the level checked.
    pub(super) async fn submit(
        &self,
        account: &Account,
        composed: &Composed,
        new_draft: Option<NewDraft>,
        existing: Option<&Draft>,
        now: i64,
    ) -> Result<Submitted, ActionRefusal> {
        let account_id = account.id;
        let blocked = self.blocked(account, composed).await?;
        if !blocked.is_empty() {
            return self
                .not_sent(account, composed, new_draft, existing, blocked)
                .await
                .map(Submitted::Blocked);
        }

        if account.smtp.is_none() {
            return Err(ActionRefusal::NoSmtp);
        }
        let password = self.password(account_id).await?;
        let found = match existing {
            Some(d) => Some(self.find_draft(account, &password, d).await?),
            None => None,
        };
        self.smtp
            .send(account, &password, composed)
            .await
            .map_err(|e| self.refuse(account_id, e))?;
        // The mail is out: nothing from here on turns the send into a failure.
        let marked = match existing {
            Some(d) => {
                let id = d.id;
                Some(
                    self.write(move |c| drafts::mark_sent(c, id, now))
                        .await
                        .is_ok(),
                )
            }
            None => None,
        };
        let (copy, keyword, removal) = self
            .after_send(account, &password, composed, found.as_ref())
            .await;
        self.changed(account_id);
        Ok(Submitted::Sent {
            copy,
            keyword,
            removal,
            marked,
        })
    }

    /// The envelope recipients of `composed` that are not allowed for the account.
    async fn blocked(
        &self,
        account: &Account,
        composed: &Composed,
    ) -> Result<Vec<String>, ActionRefusal> {
        let account_id = account.id;
        let envelope = composed.envelope_recipients.clone();
        let own = account.address.clone();
        self.read(move |c| allowed::blocked(c, account_id, &own, &envelope))
            .await
    }

    /// Blocked recipients: save the new mail as a draft (or keep the given draft) and name
    /// the blocked addresses. If even the draft cannot be saved, the refusal names them.
    async fn not_sent(
        &self,
        account: &Account,
        composed: &Composed,
        new_draft: Option<NewDraft>,
        existing: Option<&Draft>,
        blocked: Vec<String>,
    ) -> Result<ActionOutcome<NotSent>, ActionRefusal> {
        let forwarded_message_id = new_draft
            .as_ref()
            .and_then(|d| d.forward_of)
            .or(existing.and_then(|d| d.forward_of));
        let (summary, draft_id, note, keyword) = match (new_draft, existing) {
            (Some(d), _) => match self.save_draft(account, composed, d).await {
                Ok((Some(id), k)) => (blocked_summary(Code::DraftCreated), Some(id), None, k),
                Ok((None, k)) => (
                    blocked_summary(Code::LocalPending),
                    None,
                    Some(format!(
                        "{LOCAL_PENDING_EN} The draft is in the drafts folder, but no local \
                         draft id is available."
                    )),
                    k,
                ),
                Err(e) => {
                    return Err(ActionRefusal::BlockedDraftNotSaved {
                        blocked,
                        reason: Box::new(e),
                    })
                }
            },
            (None, Some(d)) => (blocked_summary(Code::DraftKept), Some(d.id), None, None),
            (None, None) => unreachable!("a send has a new or an existing draft"),
        };
        let summary = if keyword == Some(AgentKeyword::Failed) {
            with_note(summary, Code::AgentKeywordFailed)
        } else {
            summary
        };
        Ok(ActionOutcome {
            summary,
            result: NotSent {
                blocked_recipients: blocked,
                forwarded_message_id,
                draft_id,
                note,
                agent_keyword: keyword,
            },
            undo: None,
            account_id: account.id,
            message_id: None,
        })
    }

    /// Looks the draft up in its drafts folder by its Message-ID under the folder's stored
    /// UIDVALIDITY (never trusting a stored UID blindly). Exactly one hit is the draft to
    /// send; none means it was deleted or changed on the server. Every other outcome refuses
    /// too, so nothing is sent that the user may have withdrawn.
    async fn find_draft(
        &self,
        account: &Account,
        password: &str,
        d: &Draft,
    ) -> Result<FoundDraft, ActionRefusal> {
        let (account_id, folder_id) = (account.id, d.folder_id);
        let folder = match folder_id {
            Some(id) => {
                self.read(move |c| lookup::own_folder(c, account_id, id))
                    .await?
            }
            None => None,
        }
        .ok_or(ActionRefusal::DraftGone)?;
        let uidvalidity = folder.uidvalidity.ok_or(ActionRefusal::DraftsNotSynced)?;
        let mut conn = self.connect(account, password).await?;
        let found = conn
            .search_message_id(&folder.path, uidvalidity, &d.message_id_header)
            .await;
        conn.logout().await;
        match found.map_err(|e| self.refuse(account_id, e))?.as_slice() {
            [] => Err(ActionRefusal::DraftGone),
            [uid] => Ok(FoundDraft {
                uid: *uid,
                folder,
                uidvalidity,
            }),
            _ => Err(ActionRefusal::DraftAmbiguous),
        }
    }

    /// Sent copy and removal of the sent draft (`Err` carries why it stayed). Nothing here
    /// turns the completed send into a failure.
    async fn after_send(
        &self,
        account: &Account,
        password: &str,
        composed: &Composed,
        draft: Option<&FoundDraft>,
    ) -> (
        SentCopy,
        Option<AgentKeyword>,
        Option<Result<(), &'static str>>,
    ) {
        let gmail_host = account.imap_host.eq_ignore_ascii_case("imap.gmail.com");
        if gmail_host && draft.is_none() {
            return (SentCopy::NotNeeded, None, None);
        }
        let account_id = account.id;
        let sent = self
            .read(move |c| lookup::role_folder(c, account_id, FolderRole::Sent))
            .await
            .unwrap_or(None);
        let mut conn = match self.connect(account, password).await {
            Ok(conn) => conn,
            Err(_) => {
                let copy = if gmail_host {
                    SentCopy::NotNeeded
                } else {
                    SentCopy::Failed
                };
                return (copy, None, draft.map(|_| Err(KEPT_FAILED)));
            }
        };
        let caps = conn.capabilities().await.unwrap_or_default();
        let mut keyword = None;
        let copy = if gmail_host || caps.gmail {
            SentCopy::NotNeeded
        } else if let Some(sent) = &sent {
            let (r, k) =
                append_agent_mail(&mut *conn, account, &sent.path, &[SEEN], &composed.bytes).await;
            match r {
                Ok(_) => {
                    keyword = k;
                    SentCopy::Saved
                }
                Err(_) => SentCopy::Failed,
            }
        } else {
            SentCopy::Failed
        };
        let removal = match draft {
            None => None,
            Some(_) if !caps.uidplus => Some(Err(KEPT_NO_UIDPLUS)),
            Some(d) => Some(
                conn.remove_uid(&d.folder.path, d.uidvalidity, d.uid)
                    .await
                    .map_err(|_| KEPT_FAILED),
            ),
        };
        conn.logout().await;
        (copy, keyword, removal)
    }
}
