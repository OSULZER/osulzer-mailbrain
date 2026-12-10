//! Messages stored by the backend and rendered by the UI in the current language.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What a message says. The UI keeps one text per code and language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Internal,
    /// A text stored before messages had codes; shown as it is (`params.text`).
    LegacyText,
    Duplicate,
    Auth,
    Keyring,
    NotFound,
    NoName,
    NameTooLong,
    ClientNotFound,
    MailGone,
    UnknownFilter,
    McpFailed,
    Vectors,
    PortInUse,
    ThreadsRange,
    InvalidAddress,
    NoImapHost,
    InvalidPort,
    NoUsername,
    NoPassword,
    ServerUnreachable,
    ServerUnexpected,
    Level,
    DisplayNameChars,
    DisplayNameLong,
    AttachmentMb,
    SaveDir,
    CacheClear,
    FolderRole,
    FolderGone,
    FolderNotChoosable,
    InstructionsLong,
    Recipient,
    RecipientGone,
    SignatureGone,
    SignatureText,
    SignatureTextLong,
    SignatureHtmlLong,
    SignatureFile,
    CandidateGone,
    ImageTooBig,
    ImportFailed,
    ImageUnreadable,
    SmtpHost,
    SmtpPort,
    SmtpPlain,
    SmtpAuth,
    SmtpUnreachable,
    SmtpRejected,
    NoStoredPassword,
    KeyringRead,
    SkipUnsupportedType,
    SkipFileNotFound,
    SkipNotAFile,
    SkipTooLarge,
    SkipTotalTooLarge,
    SkipOutsideImageFolder,
    SkipImageFolderNotFound,
    SkipNotLocalDrive,
    SkipRelativePath,
    SkipParentDirectory,
    RefusalPermission,
    RefusalNoSmtp,
    RefusalNoFolder,
    RefusalNotFound,
    RefusalGone,
    RefusalFolderChanged,
    RefusalDraftGone,
    RefusalNotSupported,
    RefusalViewFolder,
    RefusalInvalid,
    RefusalAuth,
    RefusalConnection,
    RefusalTooLargeForward,
    RefusalTooLargeSend,
    RefusalMessageTooLarge,
    RefusalTextPending,
    RefusalTextUnavailable,
    UndoEntryUnknown,
    UndoAlreadyUndone,
    UndoExpired,
    UndoNotUndoable,
    UndoDataDamaged,
    UndoOriginalFolderGone,
    UndoNotLogged,
    UndoFailed,
    RefusalRejected,
    RefusalPartialMove,
    RefusalAttachmentsUnavailable,
    RefusalAttachmentNotFetched,
    RefusalDraftsNotSynced,
    RefusalDraftAmbiguous,
    RefusalBlockedDraftNotSaved,
    RefusalAlreadyInFolder,
    RefusalNoFlagChange,
    RefusalDraftAlreadySent,
    RefusalNoteWithoutMark,
    RefusalStyleGuideEmpty,
    RefusalStyleGuideTooLong,
    RefusalStyleGuideEdited,
    AttachmentNotFound,
    AttachmentGone,
    AttachmentTooLarge,
    AttachmentFailed,
    AttachmentSaveFailed,
    GenerateNoSentFolder,
    GenerateTooFew,
    GenerateTooFewOne,
    GenerateTooFewMany,
    GenerateDb,
    GenerateNoEndpoint,
    GenerateTooLong,
    LlmInvalidUrl,
    LlmUnreachable,
    LlmTimeout,
    LlmConnectionLost,
    LlmAuth,
    LlmHttp,
    LlmHttpBody,
    LlmBadResponse,
    LlmEmpty,
    LlmCut,
    LlmLengthLimit,
    LlmOnlyThinking,
    LlmTooLarge,
    LlmKeyNeedsHttps,
    StyleNoEndpoint,
    SpamNoEndpoint,
    StyleRunning,
    StyleGuideLong,
    LlmUrlExample,
    LlmBudget,
    LlmNeedUrl,
    LlmKeyStore,
    LlmKeyRead,
    StyleDone,
    StyleDoneSkipped,
    StyleMailsOne,
    StyleMailsOther,
    StyleSkippedOne,
    StyleSkippedOther,
    LlmTestOk,
    LlmServerInUse,
    LlmServerNameTaken,
    LlmKeyDeleteFailed,
    LlmServerOk,
    LlmNeedModel,
    SpamThresholdRange,
    SyncAuthFailed,
    SyncInternal,
    SyncConnection,
    SyncThrottled,
    SyncProtocol,
    ErrorNotFound,
    ErrorTextPending,
    ErrorTextFailed,
    ErrorInvalidParam,
    ErrorInternal,
    ErrorNotInFolder,
    ErrorNoSentFolder,
    ErrorRefused,
    ErrorUnknownTool,
    ResultAccounts,
    ResultFolders,
    ResultHits,
    ResultMails,
    MailRead,
    AttachmentRead,
    ThreadRead,
    InstructionsRead,
    StyleSamplesRead,
    StyleSamplesTooFew,
    RecipientRegisterRead,
    StatusRead,
    AttachmentSaved,
    DraftCreated,
    ReplyDraftCreated,
    DraftKept,
    LocalPending,
    Moved,
    Archived,
    Trashed,
    MovedToSpam,
    FlagSeen,
    FlagUnseen,
    FlagMarked,
    FlagUnmarked,
    FlagsBoth,
    FlagsPartial,
    Sent,
    Forwarded,
    WithAttachments,
    WithNote,
    SentCopyFailed,
    DraftNotRemoved,
    DraftNotMarkedSent,
    NotSentBlocked,
    ProcessedMarked,
    ProcessedUnmarked,
    ProcessedWasNot,
    KeywordFailed,
    KeywordPartial,
    AgentKeywordFailed,
    AgentKeywordInvalid,
    StyleSavedFormal,
    StyleSavedPersonal,
    Undone,
    ProcessedAll,
    UpdateCheckFailed,
    UpdateInstallFailed,
    OpenFailed,
    AutostartFailed,
}

impl Code {
    /// Every variant once, in the order of `ui/src/i18n/codes.ts`.
    pub const ALL: &'static [Code] = &[
        Code::Internal,
        Code::LegacyText,
        Code::Duplicate,
        Code::Auth,
        Code::Keyring,
        Code::NotFound,
        Code::NoName,
        Code::NameTooLong,
        Code::ClientNotFound,
        Code::MailGone,
        Code::UnknownFilter,
        Code::McpFailed,
        Code::Vectors,
        Code::PortInUse,
        Code::ThreadsRange,
        Code::InvalidAddress,
        Code::NoImapHost,
        Code::InvalidPort,
        Code::NoUsername,
        Code::NoPassword,
        Code::ServerUnreachable,
        Code::ServerUnexpected,
        Code::Level,
        Code::DisplayNameChars,
        Code::DisplayNameLong,
        Code::AttachmentMb,
        Code::SaveDir,
        Code::CacheClear,
        Code::FolderRole,
        Code::FolderGone,
        Code::FolderNotChoosable,
        Code::InstructionsLong,
        Code::Recipient,
        Code::RecipientGone,
        Code::SignatureGone,
        Code::SignatureText,
        Code::SignatureTextLong,
        Code::SignatureHtmlLong,
        Code::SignatureFile,
        Code::CandidateGone,
        Code::ImageTooBig,
        Code::ImportFailed,
        Code::ImageUnreadable,
        Code::SmtpHost,
        Code::SmtpPort,
        Code::SmtpPlain,
        Code::SmtpAuth,
        Code::SmtpUnreachable,
        Code::SmtpRejected,
        Code::NoStoredPassword,
        Code::KeyringRead,
        Code::SkipUnsupportedType,
        Code::SkipFileNotFound,
        Code::SkipNotAFile,
        Code::SkipTooLarge,
        Code::SkipTotalTooLarge,
        Code::SkipOutsideImageFolder,
        Code::SkipImageFolderNotFound,
        Code::SkipNotLocalDrive,
        Code::SkipRelativePath,
        Code::SkipParentDirectory,
        Code::RefusalPermission,
        Code::RefusalNoSmtp,
        Code::RefusalNoFolder,
        Code::RefusalNotFound,
        Code::RefusalGone,
        Code::RefusalFolderChanged,
        Code::RefusalDraftGone,
        Code::RefusalNotSupported,
        Code::RefusalViewFolder,
        Code::RefusalInvalid,
        Code::RefusalAuth,
        Code::RefusalConnection,
        Code::RefusalTooLargeForward,
        Code::RefusalTooLargeSend,
        Code::RefusalMessageTooLarge,
        Code::RefusalTextPending,
        Code::RefusalTextUnavailable,
        Code::UndoEntryUnknown,
        Code::UndoAlreadyUndone,
        Code::UndoExpired,
        Code::UndoNotUndoable,
        Code::UndoDataDamaged,
        Code::UndoOriginalFolderGone,
        Code::UndoNotLogged,
        Code::UndoFailed,
        Code::RefusalRejected,
        Code::RefusalPartialMove,
        Code::RefusalAttachmentsUnavailable,
        Code::RefusalAttachmentNotFetched,
        Code::RefusalDraftsNotSynced,
        Code::RefusalDraftAmbiguous,
        Code::RefusalBlockedDraftNotSaved,
        Code::RefusalAlreadyInFolder,
        Code::RefusalNoFlagChange,
        Code::RefusalDraftAlreadySent,
        Code::RefusalNoteWithoutMark,
        Code::RefusalStyleGuideEmpty,
        Code::RefusalStyleGuideTooLong,
        Code::RefusalStyleGuideEdited,
        Code::AttachmentNotFound,
        Code::AttachmentGone,
        Code::AttachmentTooLarge,
        Code::AttachmentFailed,
        Code::AttachmentSaveFailed,
        Code::GenerateNoSentFolder,
        Code::GenerateTooFew,
        Code::GenerateTooFewOne,
        Code::GenerateTooFewMany,
        Code::GenerateDb,
        Code::GenerateNoEndpoint,
        Code::GenerateTooLong,
        Code::LlmInvalidUrl,
        Code::LlmUnreachable,
        Code::LlmTimeout,
        Code::LlmConnectionLost,
        Code::LlmAuth,
        Code::LlmHttp,
        Code::LlmHttpBody,
        Code::LlmBadResponse,
        Code::LlmEmpty,
        Code::LlmCut,
        Code::LlmLengthLimit,
        Code::LlmOnlyThinking,
        Code::LlmTooLarge,
        Code::LlmKeyNeedsHttps,
        Code::StyleNoEndpoint,
        Code::SpamNoEndpoint,
        Code::StyleRunning,
        Code::StyleGuideLong,
        Code::LlmUrlExample,
        Code::LlmBudget,
        Code::LlmNeedUrl,
        Code::LlmKeyStore,
        Code::LlmKeyRead,
        Code::StyleDone,
        Code::StyleDoneSkipped,
        Code::StyleMailsOne,
        Code::StyleMailsOther,
        Code::StyleSkippedOne,
        Code::StyleSkippedOther,
        Code::LlmTestOk,
        Code::LlmServerInUse,
        Code::LlmServerNameTaken,
        Code::LlmKeyDeleteFailed,
        Code::LlmServerOk,
        Code::LlmNeedModel,
        Code::SpamThresholdRange,
        Code::SyncAuthFailed,
        Code::SyncInternal,
        Code::SyncConnection,
        Code::SyncThrottled,
        Code::SyncProtocol,
        Code::ErrorNotFound,
        Code::ErrorTextPending,
        Code::ErrorTextFailed,
        Code::ErrorInvalidParam,
        Code::ErrorInternal,
        Code::ErrorNotInFolder,
        Code::ErrorNoSentFolder,
        Code::ErrorRefused,
        Code::ErrorUnknownTool,
        Code::ResultAccounts,
        Code::ResultFolders,
        Code::ResultHits,
        Code::ResultMails,
        Code::MailRead,
        Code::AttachmentRead,
        Code::ThreadRead,
        Code::InstructionsRead,
        Code::StyleSamplesRead,
        Code::StyleSamplesTooFew,
        Code::RecipientRegisterRead,
        Code::StatusRead,
        Code::AttachmentSaved,
        Code::DraftCreated,
        Code::ReplyDraftCreated,
        Code::DraftKept,
        Code::LocalPending,
        Code::Moved,
        Code::Archived,
        Code::Trashed,
        Code::MovedToSpam,
        Code::FlagSeen,
        Code::FlagUnseen,
        Code::FlagMarked,
        Code::FlagUnmarked,
        Code::FlagsBoth,
        Code::FlagsPartial,
        Code::Sent,
        Code::Forwarded,
        Code::WithAttachments,
        Code::WithNote,
        Code::SentCopyFailed,
        Code::DraftNotRemoved,
        Code::DraftNotMarkedSent,
        Code::NotSentBlocked,
        Code::ProcessedMarked,
        Code::ProcessedUnmarked,
        Code::ProcessedWasNot,
        Code::KeywordFailed,
        Code::KeywordPartial,
        Code::AgentKeywordFailed,
        Code::AgentKeywordInvalid,
        Code::StyleSavedFormal,
        Code::StyleSavedPersonal,
        Code::Undone,
        Code::ProcessedAll,
        Code::UpdateCheckFailed,
        Code::UpdateInstallFailed,
        Code::OpenFailed,
        Code::AutostartFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Code::Internal => "internal",
            Code::LegacyText => "legacy_text",
            Code::Duplicate => "duplicate",
            Code::Auth => "auth",
            Code::Keyring => "keyring",
            Code::NotFound => "not_found",
            Code::NoName => "no_name",
            Code::NameTooLong => "name_too_long",
            Code::ClientNotFound => "client_not_found",
            Code::MailGone => "mail_gone",
            Code::UnknownFilter => "unknown_filter",
            Code::McpFailed => "mcp_failed",
            Code::Vectors => "vectors",
            Code::PortInUse => "port_in_use",
            Code::ThreadsRange => "threads_range",
            Code::InvalidAddress => "invalid_address",
            Code::NoImapHost => "no_imap_host",
            Code::InvalidPort => "invalid_port",
            Code::NoUsername => "no_username",
            Code::NoPassword => "no_password",
            Code::ServerUnreachable => "server_unreachable",
            Code::ServerUnexpected => "server_unexpected",
            Code::Level => "level",
            Code::DisplayNameChars => "display_name_chars",
            Code::DisplayNameLong => "display_name_long",
            Code::AttachmentMb => "attachment_mb",
            Code::SaveDir => "save_dir",
            Code::CacheClear => "cache_clear",
            Code::FolderRole => "folder_role",
            Code::FolderGone => "folder_gone",
            Code::FolderNotChoosable => "folder_not_choosable",
            Code::InstructionsLong => "instructions_long",
            Code::Recipient => "recipient",
            Code::RecipientGone => "recipient_gone",
            Code::SignatureGone => "signature_gone",
            Code::SignatureText => "signature_text",
            Code::SignatureTextLong => "signature_text_long",
            Code::SignatureHtmlLong => "signature_html_long",
            Code::SignatureFile => "signature_file",
            Code::CandidateGone => "candidate_gone",
            Code::ImageTooBig => "image_too_big",
            Code::ImportFailed => "import_failed",
            Code::ImageUnreadable => "image_unreadable",
            Code::SmtpHost => "smtp_host",
            Code::SmtpPort => "smtp_port",
            Code::SmtpPlain => "smtp_plain",
            Code::SmtpAuth => "smtp_auth",
            Code::SmtpUnreachable => "smtp_unreachable",
            Code::SmtpRejected => "smtp_rejected",
            Code::NoStoredPassword => "no_stored_password",
            Code::KeyringRead => "keyring_read",
            Code::SkipUnsupportedType => "skip_unsupported_type",
            Code::SkipFileNotFound => "skip_file_not_found",
            Code::SkipNotAFile => "skip_not_a_file",
            Code::SkipTooLarge => "skip_too_large",
            Code::SkipTotalTooLarge => "skip_total_too_large",
            Code::SkipOutsideImageFolder => "skip_outside_image_folder",
            Code::SkipImageFolderNotFound => "skip_image_folder_not_found",
            Code::SkipNotLocalDrive => "skip_not_local_drive",
            Code::SkipRelativePath => "skip_relative_path",
            Code::SkipParentDirectory => "skip_parent_directory",
            Code::RefusalPermission => "refusal_permission",
            Code::RefusalNoSmtp => "refusal_no_smtp",
            Code::RefusalNoFolder => "refusal_no_folder",
            Code::RefusalNotFound => "refusal_not_found",
            Code::RefusalGone => "refusal_gone",
            Code::RefusalFolderChanged => "refusal_folder_changed",
            Code::RefusalDraftGone => "refusal_draft_gone",
            Code::RefusalNotSupported => "refusal_not_supported",
            Code::RefusalViewFolder => "refusal_view_folder",
            Code::RefusalInvalid => "refusal_invalid",
            Code::RefusalAuth => "refusal_auth",
            Code::RefusalConnection => "refusal_connection",
            Code::RefusalTooLargeForward => "refusal_too_large_forward",
            Code::RefusalTooLargeSend => "refusal_too_large_send",
            Code::RefusalMessageTooLarge => "refusal_message_too_large",
            Code::RefusalTextPending => "refusal_text_pending",
            Code::RefusalTextUnavailable => "refusal_text_unavailable",
            Code::UndoEntryUnknown => "undo_entry_unknown",
            Code::UndoAlreadyUndone => "undo_already_undone",
            Code::UndoExpired => "undo_expired",
            Code::UndoNotUndoable => "undo_not_undoable",
            Code::UndoDataDamaged => "undo_data_damaged",
            Code::UndoOriginalFolderGone => "undo_original_folder_gone",
            Code::UndoNotLogged => "undo_not_logged",
            Code::UndoFailed => "undo_failed",
            Code::RefusalRejected => "refusal_rejected",
            Code::RefusalPartialMove => "refusal_partial_move",
            Code::RefusalAttachmentsUnavailable => "refusal_attachments_unavailable",
            Code::RefusalAttachmentNotFetched => "refusal_attachment_not_fetched",
            Code::RefusalDraftsNotSynced => "refusal_drafts_not_synced",
            Code::RefusalDraftAmbiguous => "refusal_draft_ambiguous",
            Code::RefusalBlockedDraftNotSaved => "refusal_blocked_draft_not_saved",
            Code::RefusalAlreadyInFolder => "refusal_already_in_folder",
            Code::RefusalNoFlagChange => "refusal_no_flag_change",
            Code::RefusalDraftAlreadySent => "refusal_draft_already_sent",
            Code::RefusalNoteWithoutMark => "refusal_note_without_mark",
            Code::RefusalStyleGuideEmpty => "refusal_style_guide_empty",
            Code::RefusalStyleGuideTooLong => "refusal_style_guide_too_long",
            Code::RefusalStyleGuideEdited => "refusal_style_guide_edited",
            Code::AttachmentNotFound => "attachment_not_found",
            Code::AttachmentGone => "attachment_gone",
            Code::AttachmentTooLarge => "attachment_too_large",
            Code::AttachmentFailed => "attachment_failed",
            Code::AttachmentSaveFailed => "attachment_save_failed",
            Code::GenerateNoSentFolder => "generate_no_sent_folder",
            Code::GenerateTooFew => "generate_too_few",
            Code::GenerateTooFewOne => "generate_too_few_one",
            Code::GenerateTooFewMany => "generate_too_few_many",
            Code::GenerateDb => "generate_db",
            Code::GenerateNoEndpoint => "generate_no_endpoint",
            Code::GenerateTooLong => "generate_too_long",
            Code::LlmInvalidUrl => "llm_invalid_url",
            Code::LlmUnreachable => "llm_unreachable",
            Code::LlmTimeout => "llm_timeout",
            Code::LlmConnectionLost => "llm_connection_lost",
            Code::LlmAuth => "llm_auth",
            Code::LlmHttp => "llm_http",
            Code::LlmHttpBody => "llm_http_body",
            Code::LlmBadResponse => "llm_bad_response",
            Code::LlmEmpty => "llm_empty",
            Code::LlmCut => "llm_cut",
            Code::LlmLengthLimit => "llm_length_limit",
            Code::LlmOnlyThinking => "llm_only_thinking",
            Code::LlmTooLarge => "llm_too_large",
            Code::LlmKeyNeedsHttps => "llm_key_needs_https",
            Code::StyleNoEndpoint => "style_no_endpoint",
            Code::SpamNoEndpoint => "spam_no_endpoint",
            Code::StyleRunning => "style_running",
            Code::StyleGuideLong => "style_guide_long",
            Code::LlmUrlExample => "llm_url_example",
            Code::LlmBudget => "llm_budget",
            Code::LlmNeedUrl => "llm_need_url",
            Code::LlmKeyStore => "llm_key_store",
            Code::LlmKeyRead => "llm_key_read",
            Code::StyleDone => "style_done",
            Code::StyleDoneSkipped => "style_done_skipped",
            Code::StyleMailsOne => "style_mails_one",
            Code::StyleMailsOther => "style_mails_other",
            Code::StyleSkippedOne => "style_skipped_one",
            Code::StyleSkippedOther => "style_skipped_other",
            Code::LlmTestOk => "llm_test_ok",
            Code::LlmServerInUse => "llm_server_in_use",
            Code::LlmServerNameTaken => "llm_server_name_taken",
            Code::LlmKeyDeleteFailed => "llm_key_delete_failed",
            Code::LlmServerOk => "llm_server_ok",
            Code::LlmNeedModel => "llm_need_model",
            Code::SpamThresholdRange => "spam_threshold_range",
            Code::SyncAuthFailed => "sync_auth_failed",
            Code::SyncInternal => "sync_internal",
            Code::SyncConnection => "sync_connection",
            Code::SyncThrottled => "sync_throttled",
            Code::SyncProtocol => "sync_protocol",
            Code::ErrorNotFound => "error_not_found",
            Code::ErrorTextPending => "error_text_pending",
            Code::ErrorTextFailed => "error_text_failed",
            Code::ErrorInvalidParam => "error_invalid_param",
            Code::ErrorInternal => "error_internal",
            Code::ErrorNotInFolder => "error_not_in_folder",
            Code::ErrorNoSentFolder => "error_no_sent_folder",
            Code::ErrorRefused => "error_refused",
            Code::ErrorUnknownTool => "error_unknown_tool",
            Code::ResultAccounts => "result_accounts",
            Code::ResultFolders => "result_folders",
            Code::ResultHits => "result_hits",
            Code::ResultMails => "result_mails",
            Code::MailRead => "mail_read",
            Code::AttachmentRead => "attachment_read",
            Code::ThreadRead => "thread_read",
            Code::InstructionsRead => "instructions_read",
            Code::StyleSamplesRead => "style_samples_read",
            Code::StyleSamplesTooFew => "style_samples_too_few",
            Code::RecipientRegisterRead => "recipient_register_read",
            Code::StatusRead => "status_read",
            Code::AttachmentSaved => "attachment_saved",
            Code::DraftCreated => "draft_created",
            Code::ReplyDraftCreated => "reply_draft_created",
            Code::DraftKept => "draft_kept",
            Code::LocalPending => "local_pending",
            Code::Moved => "moved",
            Code::Archived => "archived",
            Code::Trashed => "trashed",
            Code::MovedToSpam => "moved_to_spam",
            Code::FlagSeen => "flag_seen",
            Code::FlagUnseen => "flag_unseen",
            Code::FlagMarked => "flag_marked",
            Code::FlagUnmarked => "flag_unmarked",
            Code::FlagsBoth => "flags_both",
            Code::FlagsPartial => "flags_partial",
            Code::Sent => "sent",
            Code::Forwarded => "forwarded",
            Code::WithAttachments => "with_attachments",
            Code::WithNote => "with_note",
            Code::SentCopyFailed => "sent_copy_failed",
            Code::DraftNotRemoved => "draft_not_removed",
            Code::DraftNotMarkedSent => "draft_not_marked_sent",
            Code::NotSentBlocked => "not_sent_blocked",
            Code::ProcessedMarked => "processed_marked",
            Code::ProcessedUnmarked => "processed_unmarked",
            Code::ProcessedWasNot => "processed_was_not",
            Code::KeywordFailed => "keyword_failed",
            Code::KeywordPartial => "keyword_partial",
            Code::AgentKeywordFailed => "agent_keyword_failed",
            Code::AgentKeywordInvalid => "agent_keyword_invalid",
            Code::StyleSavedFormal => "style_saved_formal",
            Code::StyleSavedPersonal => "style_saved_personal",
            Code::Undone => "undone",
            Code::ProcessedAll => "processed_all",
            Code::UpdateCheckFailed => "update_check_failed",
            Code::UpdateInstallFailed => "update_install_failed",
            Code::OpenFailed => "open_failed",
            Code::AutostartFailed => "autostart_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiMessage {
    pub code: Code,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, serde_json::Value>,
}

impl UiMessage {
    pub fn new(code: Code) -> Self {
        UiMessage {
            code,
            params: BTreeMap::new(),
        }
    }

    pub fn with(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.params.insert(key.to_string(), value.into());
        self
    }

    /// Adds a message as a parameter; the window renders it where the placeholder stands
    /// (a cause inside a message, a counted noun).
    pub fn with_message(self, key: &str, inner: UiMessage) -> Self {
        self.with(
            key,
            serde_json::to_value(inner).expect("a message serializes"),
        )
    }

    /// A plain text from before codes existed, or one no code describes.
    pub fn legacy(text: impl Into<String>) -> Self {
        UiMessage::new(Code::LegacyText).with("text", text.into())
    }

    /// The form kept in the database.
    pub fn to_stored(&self) -> String {
        serde_json::to_string(self).expect("a message serializes")
    }

    /// Reads the stored form. Old plain text and broken JSON become a legacy text; a valid
    /// message object whose code this build does not know (from a newer build) becomes the
    /// generic internal-error message instead of raw JSON.
    pub fn from_stored(s: &str) -> UiMessage {
        if let Ok(m) = serde_json::from_str(s) {
            return m;
        }
        match serde_json::from_str::<serde_json::Value>(s) {
            Ok(serde_json::Value::Object(o)) if o.get("code").is_some_and(|c| c.is_string()) => {
                UiMessage::new(Code::Internal)
            }
            _ => UiMessage::legacy(s),
        }
    }
}

/// The English sentence for agents (MCP), only for stored sync errors (`last_error`): the
/// sync codes and legacy texts. Any other code is passed on as its code string, so it is
/// never masked.
pub fn english(m: &UiMessage) -> String {
    let text = |key: &str| m.params.get(key).and_then(serde_json::Value::as_str);
    match (m.code, text("text"), text("detail")) {
        (Code::LegacyText, Some(text), _) => text.to_string(),
        (Code::SyncAuthFailed, ..) => "Sign-in failed. Check the password.".into(),
        (Code::SyncInternal, ..) => "Internal error during synchronization.".into(),
        (Code::SyncConnection, _, Some(detail)) => format!("Connection failed: {detail}"),
        (Code::SyncConnection, ..) => "Connection failed.".into(),
        (Code::SyncThrottled, ..) => "The server is throttling requests.".into(),
        (Code::SyncProtocol, _, Some(detail)) => format!("Protocol error: {detail}"),
        (Code::SyncProtocol, ..) => "Protocol error.".into(),
        (code, ..) => code.as_str().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_covers_the_sync_codes_and_legacy_texts() {
        assert_eq!(
            english(&UiMessage::legacy("Server nicht erreichbar")),
            "Server nicht erreichbar"
        );
        assert_eq!(
            english(&UiMessage::new(Code::SyncAuthFailed)),
            "Sign-in failed. Check the password."
        );
        assert_eq!(
            english(&UiMessage::new(Code::SyncInternal)),
            "Internal error during synchronization."
        );
        assert_eq!(
            english(&UiMessage::new(Code::SyncConnection).with("detail", "boom")),
            "Connection failed: boom"
        );
        assert_eq!(
            english(&UiMessage::new(Code::SyncThrottled)),
            "The server is throttling requests."
        );
        assert_eq!(
            english(&UiMessage::new(Code::SyncProtocol).with("detail", "bad")),
            "Protocol error: bad"
        );
        // not a sync code: passed on as the code, not masked
        assert_eq!(english(&UiMessage::new(Code::Sent)), "sent");
    }

    #[test]
    fn stored_round_trip() {
        let m = UiMessage::new(Code::Internal).with("port", 47600);
        assert_eq!(UiMessage::from_stored(&m.to_stored()), m);
    }

    #[test]
    fn legacy_texts_stay_readable() {
        for s in ["Anmeldung fehlgeschlagen.", "{kein json", "{\"code\":5}"] {
            assert_eq!(UiMessage::from_stored(s), UiMessage::legacy(s), "{s}");
        }
    }

    #[test]
    fn unknown_code_becomes_the_generic_message() {
        assert_eq!(
            UiMessage::from_stored("{\"code\":\"code_from_a_newer_build\"}"),
            UiMessage::new(Code::Internal)
        );
    }

    fn render_codes() -> String {
        let list: Vec<String> = Code::ALL
            .iter()
            .map(|c| format!("'{}'", c.as_str()))
            .collect();
        format!(
            "// Generated by `codes_file_is_current` in crates/core/src/i18n/message.rs. Do not edit.\n\
             export const CODES = [{}] as const;\n\
             export type Code = (typeof CODES)[number];\n",
            list.join(", ")
        )
    }

    #[test]
    fn codes_file_is_current() {
        // Every variant once: ALL serializes to the same names as as_str.
        let mut seen = std::collections::BTreeSet::new();
        for c in Code::ALL {
            let json = serde_json::to_value(c).unwrap();
            assert_eq!(json, serde_json::Value::String(c.as_str().to_string()));
            assert!(seen.insert(c.as_str()), "{} listed twice", c.as_str());
        }
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/src/i18n/codes.ts");
        let want = render_codes();
        if std::env::var("MAILBRAIN_WRITE_CODES").as_deref() == Ok("1") {
            std::fs::write(&path, &want).unwrap();
            return;
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert_eq!(
            have, want,
            "ui/src/i18n/codes.ts is out of date; regenerate it with MAILBRAIN_WRITE_CODES=1 cargo test -p mailbrain-core --lib codes_file_is_current"
        );
    }
}
