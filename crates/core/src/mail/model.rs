use crate::db::folders::FolderRole;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    pub addr: String,
}

/// `Name <addr>`, or whichever part exists, or `None`. An empty string counts as absent.
pub fn name_and_address(name: Option<&str>, addr: Option<&str>) -> Option<String> {
    match (
        name.filter(|n| !n.is_empty()),
        addr.filter(|a| !a.is_empty()),
    ) {
        (Some(n), Some(a)) => Some(format!("{n} <{a}>")),
        (Some(s), None) | (None, Some(s)) => Some(s.to_string()),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartInfo {
    pub part: String,
    pub mime_type: String,
    pub charset: Option<String>,
    pub encoding: Option<String>,
    pub size: u32,
    pub filename: Option<String>,
    pub is_attachment: bool,
    /// Content-Disposition type, lowercased (`inline`, `attachment`); `None` without the
    /// header. Missing in structures stored before schema 6.
    #[serde(default)]
    pub disposition: Option<String>,
}

impl PartInfo {
    /// An image shown inside the mail (signature logo, embedded picture): `image/*` without
    /// `Content-Disposition: attachment`. Kept as an attachment row, but not counted or
    /// listed as an attachment.
    pub fn is_inline_image(&self) -> bool {
        self.mime_type.starts_with("image/") && self.disposition.as_deref() != Some("attachment")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteFolder {
    pub path: String,
    /// From LIST: the special-use role (`inbox` for INBOX). After
    /// `imap_map::resolve_roles` the effective role, possibly derived from the name.
    pub role: Option<FolderRole>,
    pub selectable: bool,
    /// Hierarchy delimiter from LIST, if the server sent one.
    #[serde(default)]
    pub delimiter: Option<char>,
    /// The role was derived from the folder name, not announced by the server.
    #[serde(default)]
    pub role_by_name: bool,
    /// The sync stores no mails of this folder (Gmail's virtual views).
    #[serde(default)]
    pub skip_sync: bool,
    /// The folder is synced after all others (Gmail's "All Mail", which holds every mail).
    #[serde(default)]
    pub sync_last: bool,
    /// A special-use flag that only Gmail gives a meaning (see `imap_map::gmail_folder_rules`);
    /// other servers' folders keep their roles whatever they announce.
    #[serde(default)]
    pub special: Option<SpecialUse>,
}

/// The special-use flags `\All`, `\Important` and `\Flagged` of a LIST entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecialUse {
    All,
    Important,
    Flagged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderState {
    pub uidvalidity: u32,
    pub uidnext: u32,
    pub exists: u32,
    pub highestmodseq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteHeader {
    pub uid: u32,
    pub flags: Vec<String>,
    pub size: u32,
    pub message_id: Option<String>,
    pub subject: Option<String>,
    pub date: Option<i64>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub parts: Vec<PartInfo>,
    /// `In-Reply-To` in the stored form of `mail::refs::stored_ids`; `None` when absent.
    pub in_reply_to: Option<String>,
    /// `References` in the stored form of `mail::refs::stored_ids`; `None` when absent or
    /// not delivered (a server that refuses the item).
    pub references: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_and_address_uses_the_parts_that_exist() {
        assert_eq!(
            name_and_address(Some("Eva"), Some("e@x.de")).as_deref(),
            Some("Eva <e@x.de>")
        );
        assert_eq!(
            name_and_address(Some(""), Some("e@x.de")).as_deref(),
            Some("e@x.de")
        );
        assert_eq!(name_and_address(Some("Eva"), None).as_deref(), Some("Eva"));
        assert_eq!(name_and_address(None, Some("")), None);
    }
}
