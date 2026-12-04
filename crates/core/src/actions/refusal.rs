//! Why an action was not carried out, in English (agents) and German (app).

use super::service::FORWARD_MAX_BYTES;
use crate::db::activity::UNDO_WINDOW_SECS;
use crate::db::style_guides::STYLE_GUIDE_MAX_CHARS;
use crate::i18n::message::{Code, UiMessage};
use crate::Error;

/// Why an action was not carried out. `Display` is the English text for agents, `message`
/// the text for the app.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActionRefusal {
    #[error("the agent's level for this mailbox is {have}; this action needs level {needed}")]
    Permission { needed: u8, have: u8 },
    #[error("the account has no SMTP settings; the user must add them in Mailbrain")]
    NoSmtp,
    #[error("the account has no {0} folder")]
    NoFolder(&'static str),
    #[error("not found")]
    NotFound,
    #[error("the email is no longer where it was expected on the server; nothing was changed")]
    Gone,
    #[error("the folder changed on the server; Mailbrain is re-reading it")]
    FolderChanged,
    /// send_email(draft_id): the draft is no longer in the drafts folder; nothing was sent.
    #[error(
        "The draft no longer exists in the drafts folder (it was deleted or changed there). Create a new draft."
    )]
    DraftGone,
    #[error("the mail server does not support this ({0})")]
    NotSupported(&'static str),
    /// A move target whose mails the sync skips (Gmail's Important/Starred views).
    #[error("That folder is a Gmail view (Important/Starred) and cannot be used as a target.")]
    ViewFolder,
    /// Input the core rejected (`Error::Invalid`); the English detail is for agents.
    #[error("{0}")]
    Invalid(String),
    #[error("the mail server rejected the login, or no password is stored")]
    Auth,
    #[error("the mail server could not be reached")]
    Connection,
    /// forward_email (or sending a forward draft, `draft`): the original's attachments
    /// exceed `FORWARD_MAX_BYTES`; nothing was sent.
    #[error(
        "The attachments are too large to forward (over 18 MB); forward without attachments (include_attachments: false) or save them with save_attachment."
    )]
    TooLarge { draft: bool },
    /// send_email / forward_email: the SMTP server refused the message for its size.
    #[error("The mail server refused the message because it is too large.")]
    MessageTooLarge,
    /// forward_email (or sending a forward draft): the original's text is still waiting in
    /// the text stage; nothing was sent or saved.
    #[error(
        "The original email's text has not been downloaded yet; try again in a moment. Nothing was sent."
    )]
    TextPending,
    /// forward_email (or sending a forward draft): the original's text could not be
    /// downloaded (the text stage failed for good); nothing was sent or saved.
    #[error(
        "The original email's text could not be downloaded, so it cannot be forwarded. Nothing was sent."
    )]
    TextUnavailable,
    /// undo: the activity entry does not exist.
    #[error("this activity entry was not found")]
    UndoEntryUnknown,
    /// undo: the action was undone before.
    #[error("this action was already undone")]
    AlreadyUndone,
    /// undo: the action is older than the undo window.
    #[error("this action is too old to be undone")]
    UndoExpired,
    /// undo: the entry failed or carries no undo data.
    #[error("this action cannot be undone")]
    NotUndoable,
    /// undo: the stored undo data cannot be read.
    #[error("the undo data is damaged")]
    UndoDataDamaged,
    /// undo of a move: the folder the mail came from is gone.
    #[error("the original folder no longer exists")]
    OriginalFolderGone,
    /// undo: the server change is done, but its activity row could not be written.
    #[error("undone on the server, but the activity log could not be written")]
    UndoNotLogged,
    /// A failed background task or an unexpected database error.
    #[error("internal error")]
    Internal,
    /// The password could not be read from the OS keyring.
    #[error("the password store is not available")]
    Keyring,
    /// The mail server refused the command; the server's text is for agents.
    #[error("the mail server refused the action: {0}")]
    Rejected(String),
    /// A fallback move copied the mail but could not remove the original.
    #[error(
        "the move was only partly done: the email may now be in both folders; Mailbrain is re-reading them"
    )]
    PartialMove,
    /// forward_email: no attachment source is available.
    #[error("the original's attachments cannot be fetched right now; nothing was sent")]
    AttachmentsUnavailable,
    /// forward_email: one of the original's attachments could not be fetched.
    #[error("an attachment of the original could not be fetched; nothing was sent")]
    AttachmentNotFetched,
    /// send_email(draft_id): the drafts folder has no UIDVALIDITY yet.
    #[error("the drafts folder has not been synced yet; nothing was sent, try again later")]
    DraftsNotSynced,
    /// send_email(draft_id): several mails in the drafts folder carry the draft's Message-ID.
    #[error("several emails in the drafts folder carry this draft's Message-ID; nothing was sent")]
    DraftAmbiguous,
    /// send_email: recipients outside the allowed list, and the fallback draft failed too.
    #[error(
        "Not sent: {} not allowed; the draft could not be saved either: {reason}",
        list_with_verb(.blocked)
    )]
    BlockedDraftNotSaved {
        blocked: Vec<String>,
        reason: Box<ActionRefusal>,
    },
    /// move_email: the mail is already in the target folder.
    #[error("the email is already in that folder")]
    AlreadyInFolder,
    /// set_flags: neither seen nor flagged was given.
    #[error("set at least one of seen or flagged")]
    NoFlagChange,
    /// send_email(draft_id): the draft was sent before.
    #[error("this draft was already sent")]
    DraftAlreadySent,
    /// mark_processed: a note with `processed: false`.
    #[error("A note can only be given when marking an email as processed.")]
    NoteWithoutMark,
    /// save_style_guide: the text is empty after trimming.
    #[error("The style guide is empty.")]
    StyleGuideEmpty,
    /// save_style_guide: the text exceeds `STYLE_GUIDE_MAX_CHARS`.
    #[error("The style guide is longer than 10000 characters.")]
    StyleGuideTooLong,
    /// save_style_guide: the user edited the guide by hand; it is not overwritten.
    #[error(
        "The user edited this style guide by hand. They can replace it in Mailbrain with „Regenerate“ („Neu erzeugen“ in the German UI)."
    )]
    StyleGuideEditedByUser,
}

/// `"a@x is"` / `"a@x, b@y are"`.
fn list_with_verb(blocked: &[String]) -> String {
    let verb = if blocked.len() == 1 { "is" } else { "are" };
    format!("{} {verb}", blocked.join(", "))
}

impl ActionRefusal {
    /// What the app shows, in the language of the window.
    pub fn message(&self) -> UiMessage {
        let m = UiMessage::new;
        match self {
            ActionRefusal::Permission { needed, have } => m(Code::RefusalPermission)
                .with("needed", *needed)
                .with("have", *have),
            ActionRefusal::NoSmtp => m(Code::RefusalNoSmtp),
            // The role (`archive`, `trash`, `drafts`, `sent`) is translated by the window.
            ActionRefusal::NoFolder(role) => m(Code::RefusalNoFolder).with("role", *role),
            ActionRefusal::NotFound => m(Code::RefusalNotFound),
            ActionRefusal::Gone => m(Code::RefusalGone),
            ActionRefusal::FolderChanged => m(Code::RefusalFolderChanged),
            ActionRefusal::DraftGone => m(Code::RefusalDraftGone),
            ActionRefusal::NotSupported(_) => m(Code::RefusalNotSupported),
            ActionRefusal::ViewFolder => m(Code::RefusalViewFolder),
            ActionRefusal::Invalid(_) => m(Code::RefusalInvalid),
            ActionRefusal::Auth => m(Code::RefusalAuth),
            ActionRefusal::Connection => m(Code::RefusalConnection),
            ActionRefusal::TooLarge { draft: false } => {
                m(Code::RefusalTooLargeForward).with("mb", FORWARD_MAX_BYTES / 1_000_000)
            }
            ActionRefusal::TooLarge { draft: true } => {
                m(Code::RefusalTooLargeSend).with("mb", FORWARD_MAX_BYTES / 1_000_000)
            }
            ActionRefusal::MessageTooLarge => m(Code::RefusalMessageTooLarge),
            ActionRefusal::TextPending => m(Code::RefusalTextPending),
            ActionRefusal::TextUnavailable => m(Code::RefusalTextUnavailable),
            ActionRefusal::UndoEntryUnknown => m(Code::UndoEntryUnknown),
            ActionRefusal::AlreadyUndone => m(Code::UndoAlreadyUndone),
            ActionRefusal::UndoExpired => {
                m(Code::UndoExpired).with("days", UNDO_WINDOW_SECS / (24 * 3600))
            }
            ActionRefusal::NotUndoable => m(Code::UndoNotUndoable),
            ActionRefusal::UndoDataDamaged => m(Code::UndoDataDamaged),
            ActionRefusal::OriginalFolderGone => m(Code::UndoOriginalFolderGone),
            ActionRefusal::UndoNotLogged => m(Code::UndoNotLogged),
            ActionRefusal::Internal => m(Code::Internal),
            ActionRefusal::Keyring => m(Code::KeyringRead),
            ActionRefusal::Rejected(_) => m(Code::RefusalRejected),
            ActionRefusal::PartialMove => m(Code::RefusalPartialMove),
            ActionRefusal::AttachmentsUnavailable => m(Code::RefusalAttachmentsUnavailable),
            ActionRefusal::AttachmentNotFetched => m(Code::RefusalAttachmentNotFetched),
            ActionRefusal::DraftsNotSynced => m(Code::RefusalDraftsNotSynced),
            ActionRefusal::DraftAmbiguous => m(Code::RefusalDraftAmbiguous),
            ActionRefusal::BlockedDraftNotSaved { reason, .. } => {
                m(Code::RefusalBlockedDraftNotSaved).with_message("reason", reason.message())
            }
            ActionRefusal::AlreadyInFolder => m(Code::RefusalAlreadyInFolder),
            ActionRefusal::NoFlagChange => m(Code::RefusalNoFlagChange),
            ActionRefusal::DraftAlreadySent => m(Code::RefusalDraftAlreadySent),
            ActionRefusal::NoteWithoutMark => m(Code::RefusalNoteWithoutMark),
            ActionRefusal::StyleGuideEmpty => m(Code::RefusalStyleGuideEmpty),
            ActionRefusal::StyleGuideTooLong => {
                m(Code::RefusalStyleGuideTooLong).with("max", STYLE_GUIDE_MAX_CHARS)
            }
            ActionRefusal::StyleGuideEditedByUser => m(Code::RefusalStyleGuideEdited),
        }
    }
}

pub(crate) fn core_refusal(e: Error) -> ActionRefusal {
    match e {
        Error::NotFound => ActionRefusal::NotFound,
        Error::Invalid(t) => ActionRefusal::Invalid(t),
        _ => ActionRefusal::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_variants_keep_their_english_text() {
        let cases = [
            (
                ActionRefusal::UndoEntryUnknown,
                "this activity entry was not found",
            ),
            (
                ActionRefusal::AlreadyUndone,
                "this action was already undone",
            ),
            (
                ActionRefusal::UndoExpired,
                "this action is too old to be undone",
            ),
            (ActionRefusal::NotUndoable, "this action cannot be undone"),
            (ActionRefusal::UndoDataDamaged, "the undo data is damaged"),
            (
                ActionRefusal::OriginalFolderGone,
                "the original folder no longer exists",
            ),
            (
                ActionRefusal::UndoNotLogged,
                "undone on the server, but the activity log could not be written",
            ),
        ];
        for (refusal, text) in cases {
            assert_eq!(refusal.to_string(), text);
        }
    }

    #[test]
    fn failed_variants_keep_their_english_text() {
        let cases = [
            (ActionRefusal::Internal, "internal error"),
            (ActionRefusal::Keyring, "the password store is not available"),
            (
                ActionRefusal::PartialMove,
                "the move was only partly done: the email may now be in both folders; Mailbrain is re-reading them",
            ),
            (
                ActionRefusal::AttachmentsUnavailable,
                "the original's attachments cannot be fetched right now; nothing was sent",
            ),
            (
                ActionRefusal::AttachmentNotFetched,
                "an attachment of the original could not be fetched; nothing was sent",
            ),
            (
                ActionRefusal::DraftsNotSynced,
                "the drafts folder has not been synced yet; nothing was sent, try again later",
            ),
            (
                ActionRefusal::DraftAmbiguous,
                "several emails in the drafts folder carry this draft's Message-ID; nothing was sent",
            ),
        ];
        for (refusal, text) in cases {
            assert_eq!(refusal.to_string(), text);
        }
        assert_eq!(
            ActionRefusal::Rejected("nope".into()).to_string(),
            "the mail server refused the action: nope"
        );
        let blocked = |list: &[&str]| ActionRefusal::BlockedDraftNotSaved {
            blocked: list.iter().map(|s| s.to_string()).collect(),
            reason: Box::new(ActionRefusal::NoFolder("drafts")),
        };
        assert_eq!(
            blocked(&["evil@x.com"]).to_string(),
            "Not sent: evil@x.com is not allowed; the draft could not be saved either: the account has no drafts folder"
        );
        assert_eq!(
            blocked(&["a@x", "b@y"]).to_string(),
            "Not sent: a@x, b@y are not allowed; the draft could not be saved either: the account has no drafts folder"
        );
    }

    #[test]
    fn invalid_variants_keep_their_english_text() {
        let cases = [
            (
                ActionRefusal::AlreadyInFolder,
                "the email is already in that folder",
            ),
            (
                ActionRefusal::NoFlagChange,
                "set at least one of seen or flagged",
            ),
            (ActionRefusal::DraftAlreadySent, "this draft was already sent"),
            (
                ActionRefusal::NoteWithoutMark,
                "A note can only be given when marking an email as processed.",
            ),
            (ActionRefusal::StyleGuideEmpty, "The style guide is empty."),
            (
                ActionRefusal::StyleGuideTooLong,
                "The style guide is longer than 10000 characters.",
            ),
            (
                ActionRefusal::StyleGuideEditedByUser,
                "The user edited this style guide by hand. They can replace it in Mailbrain with „Regenerate“ („Neu erzeugen“ in the German UI).",
            ),
        ];
        for (refusal, text) in cases {
            assert_eq!(refusal.to_string(), text);
        }
    }

    #[test]
    fn blocked_draft_not_saved_carries_the_cause_as_a_message() {
        let refusal = ActionRefusal::BlockedDraftNotSaved {
            blocked: vec!["evil@x.com".into()],
            reason: Box::new(ActionRefusal::NoFolder("drafts")),
        };
        assert_eq!(
            refusal.message(),
            UiMessage::new(Code::RefusalBlockedDraftNotSaved).with_message(
                "reason",
                UiMessage::new(Code::RefusalNoFolder).with("role", "drafts")
            )
        );
    }

    #[test]
    fn core_input_errors_carry_no_detail() {
        assert_eq!(
            ActionRefusal::Invalid("invalid address: x".into()).message(),
            UiMessage::new(Code::RefusalInvalid)
        );
        assert_eq!(
            ActionRefusal::Rejected("server text".into()).message(),
            UiMessage::new(Code::RefusalRejected)
        );
    }

    #[test]
    fn messages_carry_numbers_and_roles_as_params() {
        assert_eq!(
            ActionRefusal::Permission { needed: 3, have: 1 }.message(),
            UiMessage::new(Code::RefusalPermission)
                .with("needed", 3)
                .with("have", 1)
        );
        assert_eq!(
            ActionRefusal::NoFolder("archive").message(),
            UiMessage::new(Code::RefusalNoFolder).with("role", "archive")
        );
        assert_eq!(
            ActionRefusal::TooLarge { draft: true }.message(),
            UiMessage::new(Code::RefusalTooLargeSend).with("mb", 18)
        );
        assert_eq!(
            ActionRefusal::TooLarge { draft: false }.message(),
            UiMessage::new(Code::RefusalTooLargeForward).with("mb", 18)
        );
        assert_eq!(
            ActionRefusal::UndoExpired.message(),
            UiMessage::new(Code::UndoExpired).with("days", 7)
        );
        assert_eq!(
            ActionRefusal::StyleGuideTooLong.message(),
            UiMessage::new(Code::RefusalStyleGuideTooLong).with("max", 10_000)
        );
        assert_eq!(
            ActionRefusal::Internal.message(),
            UiMessage::new(Code::Internal)
        );
        assert_eq!(
            ActionRefusal::Keyring.message(),
            UiMessage::new(Code::KeyringRead)
        );
    }

    #[test]
    fn a_gone_draft_has_its_own_message() {
        assert_ne!(ActionRefusal::DraftGone.message().code, Code::Internal);
    }
}
