//! Typed results of `send`, `forward` and `mark_processed`: the tool answer's JSON fields.
//! The field order is the JSON key order agents see and is part of the contract.

use serde::Serialize;

/// Why a mail was not sent (agent-facing).
pub const NOT_ALLOWED_REASON: &str = "recipients not on the allowed list";

/// What became of the copy in the Sent folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SentCopy {
    Saved,
    Failed,
    /// The server files sent mail itself (Gmail).
    NotNeeded,
}

/// Whether the mailbox's agent keyword reached the server. `None` in a result: the mailbox has
/// no keyword, or nothing was appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKeyword {
    /// The server accepted the append with the keyword. Servers may still drop an unknown
    /// keyword silently (RFC 3501 only says they SHOULD accept it), so this is not proof.
    Set,
    /// The server refused the keyword; the mail was stored without it.
    Failed,
}

/// A sent mail.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MailSent {
    pub recipients: usize,
    pub sent_copy: SentCopy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_keyword: Option<AgentKeyword>,
    /// Set when a saved draft was sent.
    #[serde(flatten)]
    pub draft: Option<SentDraft>,
}

/// The saved draft a send went out from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SentDraft {
    pub draft_id: i64,
    pub draft_removed: bool,
    /// Why the draft stayed in the drafts folder (static English text).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_note: Option<&'static str>,
    pub draft_marked_sent: bool,
    /// Set for a forward draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarded_message_id: Option<i64>,
}

/// A forwarded mail.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Forwarded {
    pub recipients: usize,
    pub attachments: usize,
    pub forwarded_message_id: i64,
    pub sent_copy: SentCopy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_keyword: Option<AgentKeyword>,
    /// Inline images (signature logos and the like) are never forwarded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_images_skipped: Option<usize>,
}

/// Blocked recipients: nothing sent, a draft saved (or kept) instead.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NotSent {
    pub blocked_recipients: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarded_message_id: Option<i64>,
    /// Always written; `None` (null) when the draft is saved but has no local id yet.
    pub draft_id: Option<i64>,
    /// Why there is no local draft id (local state pending).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether the saved draft got the agent keyword.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_keyword: Option<AgentKeyword>,
}

/// What `send` did.
#[derive(Debug, Clone, PartialEq)]
pub enum SendResult {
    Sent(MailSent),
    NotSent(NotSent),
}

/// What `forward` did.
#[derive(Debug, Clone, PartialEq)]
pub enum ForwardResult {
    Forwarded(Forwarded),
    NotSent(NotSent),
}

/// `sent` and, when not sent, `reason` ahead of the variant's own fields.
#[derive(Serialize)]
struct Tagged<'a, T> {
    sent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(flatten)]
    fields: &'a T,
}

fn sent<T: Serialize, S: serde::Serializer>(fields: &T, s: S) -> Result<S::Ok, S::Error> {
    Tagged {
        sent: true,
        reason: None,
        fields,
    }
    .serialize(s)
}

fn not_sent<S: serde::Serializer>(fields: &NotSent, s: S) -> Result<S::Ok, S::Error> {
    Tagged {
        sent: false,
        reason: Some(NOT_ALLOWED_REASON),
        fields,
    }
    .serialize(s)
}

impl Serialize for SendResult {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            SendResult::Sent(r) => sent(r, s),
            SendResult::NotSent(r) => not_sent(r, s),
        }
    }
}

impl Serialize for ForwardResult {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            ForwardResult::Forwarded(r) => sent(r, s),
            ForwardResult::NotSent(r) => not_sent(r, s),
        }
    }
}

/// How far the `$Bearbeitet` keyword got on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKeyword {
    /// Set on every location that still exists.
    Set,
    /// Removed from every location that still exists.
    Removed,
    /// At least one location got the change and at least one failed.
    Partial,
    Failed,
    /// The mail has no location left on the server in this account.
    NoLocation,
    /// The account did not opt in.
    Off,
}

/// What `mark_processed` did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Processed {
    pub message_id: i64,
    pub processed: bool,
    pub server_keyword: ServerKeyword,
    /// Only when removing the mark: whether there was one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_removed: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_results_keep_todays_key_order() {
        let s = |r: &SendResult| serde_json::to_string(r).unwrap();
        assert_eq!(
            s(&SendResult::Sent(MailSent {
                recipients: 2,
                sent_copy: SentCopy::Saved,
                agent_keyword: None,
                draft: None
            })),
            r#"{"sent":true,"recipients":2,"sent_copy":"saved"}"#
        );
        assert_eq!(
            s(&SendResult::Sent(MailSent {
                recipients: 1,
                sent_copy: SentCopy::Failed,
                agent_keyword: None,
                draft: Some(SentDraft {
                    draft_id: 5,
                    draft_removed: false,
                    draft_note: Some("kept"),
                    draft_marked_sent: true,
                    forwarded_message_id: Some(9)
                }),
            })),
            r#"{"sent":true,"recipients":1,"sent_copy":"failed","draft_id":5,"draft_removed":false,"draft_note":"kept","draft_marked_sent":true,"forwarded_message_id":9}"#
        );
        assert_eq!(
            s(&SendResult::NotSent(NotSent {
                blocked_recipients: vec!["m@evil.example".into()],
                forwarded_message_id: Some(3),
                draft_id: None,
                note: Some("n".into()),
                agent_keyword: None
            })),
            r#"{"sent":false,"reason":"recipients not on the allowed list","blocked_recipients":["m@evil.example"],"forwarded_message_id":3,"draft_id":null,"note":"n"}"#
        );
        assert_eq!(
            s(&SendResult::NotSent(NotSent {
                blocked_recipients: vec!["m@evil.example".into()],
                forwarded_message_id: None,
                draft_id: Some(4),
                note: None,
                agent_keyword: None
            })),
            r#"{"sent":false,"reason":"recipients not on the allowed list","blocked_recipients":["m@evil.example"],"draft_id":4}"#
        );
    }

    #[test]
    fn forward_and_processed_results_keep_todays_key_order() {
        assert_eq!(
            serde_json::to_string(&ForwardResult::Forwarded(Forwarded {
                recipients: 1,
                attachments: 2,
                forwarded_message_id: 7,
                sent_copy: SentCopy::NotNeeded,
                agent_keyword: None,
                inline_images_skipped: Some(1)
            }))
            .unwrap(),
            r#"{"sent":true,"recipients":1,"attachments":2,"forwarded_message_id":7,"sent_copy":"not_needed","inline_images_skipped":1}"#
        );
        assert_eq!(
            serde_json::to_string(&Processed {
                message_id: 7,
                processed: false,
                server_keyword: ServerKeyword::NoLocation,
                mark_removed: Some(true)
            })
            .unwrap(),
            r#"{"message_id":7,"processed":false,"server_keyword":"no_location","mark_removed":true}"#
        );
        assert_eq!(
            serde_json::to_string(&Processed {
                message_id: 7,
                processed: true,
                server_keyword: ServerKeyword::Set,
                mark_removed: None
            })
            .unwrap(),
            r#"{"message_id":7,"processed":true,"server_keyword":"set"}"#
        );
    }

    #[test]
    fn agent_keyword_sits_behind_sent_copy_and_is_left_out_when_none() {
        assert_eq!(
            serde_json::to_string(&SendResult::Sent(MailSent {
                recipients: 1,
                sent_copy: SentCopy::Saved,
                agent_keyword: Some(AgentKeyword::Failed),
                draft: None
            }))
            .unwrap(),
            r#"{"sent":true,"recipients":1,"sent_copy":"saved","agent_keyword":"failed"}"#
        );
        assert_eq!(
            serde_json::to_string(&ForwardResult::Forwarded(Forwarded {
                recipients: 1,
                attachments: 0,
                forwarded_message_id: 7,
                sent_copy: SentCopy::Saved,
                agent_keyword: Some(AgentKeyword::Set),
                inline_images_skipped: None
            }))
            .unwrap(),
            r#"{"sent":true,"recipients":1,"attachments":0,"forwarded_message_id":7,"sent_copy":"saved","agent_keyword":"set"}"#
        );
        assert_eq!(
            serde_json::to_string(&SendResult::NotSent(NotSent {
                blocked_recipients: vec!["m@evil.example".into()],
                forwarded_message_id: None,
                draft_id: Some(4),
                note: None,
                agent_keyword: Some(AgentKeyword::Failed)
            }))
            .unwrap(),
            r#"{"sent":false,"reason":"recipients not on the allowed list","blocked_recipients":["m@evil.example"],"draft_id":4,"agent_keyword":"failed"}"#
        );
    }
}
