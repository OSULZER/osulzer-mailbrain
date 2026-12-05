//! Forwarding: the original inline with its attachments, through the same allowed-recipient
//! gate, SMTP submission, Sent copy and draft fallback as `send`.

use rusqlite::OptionalExtension;

use super::send::Submitted;
use super::*;
use crate::actions::prepare::{mail_lang, missing_text, prepare_forward};
use crate::actions::results::{AgentKeyword, ForwardResult, Forwarded, SentCopy};
use crate::db::attachments::{self, estimated_size};
use crate::i18n::Lang;
use crate::util::unix_now;

impl ActionService {
    /// Level 3. Forwards the mail (its location chosen by `lookup::pick`) from that account:
    /// the accompanying text, the signature, the original inline and (unless
    /// `include_attachments` is false) the original's non-inline attachments. Sent only when
    /// every envelope recipient is allowed; otherwise saved as a draft that remembers the
    /// forward. An attachment that cannot be fetched refuses the whole forward.
    pub async fn forward(
        &self,
        req: ForwardRequest,
        grants: &Grants,
    ) -> Result<ActionOutcome<ForwardResult>, ActionRefusal> {
        let message_id = req.message_id;
        let account_id = self.account_of(message_id, None, None, 3, grants).await?;
        let _guard = self.lock(account_id).await;
        let account = self.account(account_id, 3, grants).await?;
        // Without the original's text nothing is fetched, sent or saved.
        self.text_ready(message_id).await?;
        let language = req.language;
        let lang = self
            .read(move |c| mail_lang(c, account_id, language))
            .await?;
        let files = if req.include_attachments {
            self.forward_files(account_id, message_id, lang).await?
        } else {
            vec![]
        };
        let k = files.len();
        let inline = self
            .read(move |c| attachments::inline_count(c, message_id))
            .await?;
        let acc = account.clone();
        let now = unix_now();
        let (composed, draft) = self
            .read(move |c| Ok(prepare_forward(c, &acc, &req, files, lang, now)))
            .await
            .and_then(|r| r)
            .map_err(|e| match e {
                ActionRefusal::NotFound => ActionRefusal::Gone,
                e => e,
            })?;

        let (copy, keyword) = match self
            .submit(&account, &composed, Some(draft), None, now)
            .await?
        {
            Submitted::Blocked(mut outcome) => {
                outcome.message_id = Some(message_id);
                return Ok(outcome.map(ForwardResult::NotSent));
            }
            Submitted::Sent { copy, keyword, .. } => (copy, keyword),
        };

        let n = composed.envelope_recipients.len();
        let mut summary = UiMessage::new(Code::Forwarded).with("n", n);
        if k > 0 {
            summary = with_attachments(summary, k);
        }
        if copy == SentCopy::Failed {
            summary = with_note(summary, Code::SentCopyFailed);
        }
        if keyword == Some(AgentKeyword::Failed) {
            summary = with_note(summary, Code::AgentKeywordFailed);
        }
        Ok(ActionOutcome {
            summary,
            result: ForwardResult::Forwarded(Forwarded {
                recipients: n,
                attachments: k,
                forwarded_message_id: message_id,
                sent_copy: copy,
                agent_keyword: keyword,
                // inline images (signature logos and the like) are never forwarded: say so
                inline_images_skipped: (inline > 0).then_some(inline as usize),
            }),
            undo: None,
            account_id,
            message_id: Some(message_id),
        })
    }

    /// Refuses (`TextPending`/`TextUnavailable`) while the message has no decoded text, so
    /// nothing is fetched for a forward that cannot go out.
    pub(super) async fn text_ready(&self, message_id: i64) -> Result<(), ActionRefusal> {
        let missing = self
            .read(move |c| {
                let has_text: Option<bool> = c
                    .query_row(
                        "SELECT body_text IS NOT NULL FROM messages WHERE id = ?1",
                        [message_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match has_text {
                    Some(false) => missing_text(c, message_id).map(Some),
                    _ => Ok(None),
                }
            })
            .await?;
        missing.map_or(Ok(()), Err)
    }

    /// The message's non-inline attachments for a forward: refused as `TooLarge` above
    /// `FORWARD_MAX_BYTES`, judged on the estimated sizes before anything is fetched and
    /// again on the decoded bytes. A message without such attachments needs no source.
    pub(super) async fn forward_files(
        &self,
        account_id: i64,
        message_id: i64,
        lang: Lang,
    ) -> Result<Vec<FileAttachment>, ActionRefusal> {
        let rows = self
            .read(move |c| attachments::forwardable(c, message_id))
            .await?;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        let estimated: u64 = rows
            .iter()
            .map(|a| estimated_size(a.size, a.encoding.as_deref()))
            .sum();
        if estimated > FORWARD_MAX_BYTES {
            return Err(ActionRefusal::TooLarge { draft: false });
        }
        let source = self
            .attachments
            .get()
            .and_then(Weak::upgrade)
            .ok_or(ActionRefusal::AttachmentsUnavailable)?;
        let files = source.forward_files(account_id, message_id, lang).await?;
        // Never fewer files than the user sees on the mail.
        if files.len() < rows.len() {
            return Err(ActionRefusal::AttachmentNotFetched);
        }
        let total: u64 = files.iter().map(|f| f.data.len() as u64).sum();
        if total > FORWARD_MAX_BYTES {
            return Err(ActionRefusal::TooLarge { draft: false });
        }
        Ok(files)
    }
}
