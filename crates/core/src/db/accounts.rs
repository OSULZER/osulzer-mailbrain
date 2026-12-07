//! Mail accounts. The password never lives here (see `secrets`).

use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::db::messages;
use crate::db::settings::normalize_instructions;
use crate::i18n::message::UiMessage;
use crate::i18n::Lang;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImapSecurity {
    Tls,
    Plain,
}

impl ImapSecurity {
    pub fn as_str(self) -> &'static str {
        match self {
            ImapSecurity::Tls => "tls",
            ImapSecurity::Plain => "plain",
        }
    }
}

impl std::str::FromStr for ImapSecurity {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "tls" => Ok(ImapSecurity::Tls),
            "plain" => Ok(ImapSecurity::Plain),
            other => Err(Error::Invalid(format!("imap_security: {other}"))),
        }
    }
}

/// How the SMTP connection is secured: `Tls` = implicit TLS, `StartTls` = upgrade, `Plain`
/// only for loopback hosts (tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SmtpSecurity {
    Tls,
    StartTls,
    Plain,
}

impl SmtpSecurity {
    pub fn as_str(self) -> &'static str {
        match self {
            SmtpSecurity::Tls => "tls",
            SmtpSecurity::StartTls => "starttls",
            SmtpSecurity::Plain => "plain",
        }
    }
}

impl std::str::FromStr for SmtpSecurity {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "tls" => Ok(SmtpSecurity::Tls),
            "starttls" => Ok(SmtpSecurity::StartTls),
            "plain" => Ok(SmtpSecurity::Plain),
            other => Err(Error::Invalid(format!("smtp_security: {other}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub security: SmtpSecurity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Idle,
    Syncing,
    Error,
    AuthFailed,
}

impl SyncState {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncState::Idle => "idle",
            SyncState::Syncing => "syncing",
            SyncState::Error => "error",
            SyncState::AuthFailed => "auth_failed",
        }
    }
}

impl std::str::FromStr for SyncState {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "idle" => Ok(SyncState::Idle),
            "syncing" => Ok(SyncState::Syncing),
            "error" => Ok(SyncState::Error),
            "auth_failed" => Ok(SyncState::AuthFailed),
            other => Err(Error::Invalid(format!("sync_state: {other}"))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewAccount {
    pub address: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: ImapSecurity,
    pub username: String,
    pub smtp: Option<SmtpSettings>,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: i64,
    pub address: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: ImapSecurity,
    pub username: String,
    pub auth_type: String,
    pub permission_level: u8,
    pub sync_state: SyncState,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub smtp: Option<SmtpSettings>,
    pub display_name: Option<String>,
    /// The user's instructions for agents on this account.
    pub instructions: Option<String>,
    /// `mark_processed` also sets the IMAP keyword `$Bearbeitet` on the server.
    pub processed_keyword: bool,
}

const COLUMNS: &str = "id, address, imap_host, imap_port, imap_security, username, auth_type, \
                       permission_level, sync_state, last_sync_at, last_error, created_at, \
                       smtp_host, smtp_port, smtp_security, display_name, instructions, \
                       processed_keyword";

fn from_row(r: &Row) -> Result<Account> {
    let smtp = match (
        r.get::<_, Option<String>>(12)?,
        r.get::<_, Option<u16>>(13)?,
        r.get::<_, Option<String>>(14)?,
    ) {
        (Some(host), Some(port), Some(security)) => Some(SmtpSettings {
            host,
            port,
            security: SmtpSecurity::from_str(&security)?,
        }),
        _ => None,
    };
    Ok(Account {
        id: r.get(0)?,
        address: r.get(1)?,
        imap_host: r.get(2)?,
        imap_port: r.get(3)?,
        imap_security: ImapSecurity::from_str(&r.get::<_, String>(4)?)?,
        username: r.get(5)?,
        auth_type: r.get(6)?,
        permission_level: r.get(7)?,
        sync_state: SyncState::from_str(&r.get::<_, String>(8)?)?,
        last_sync_at: r.get(9)?,
        last_error: r.get(10)?,
        created_at: r.get(11)?,
        smtp,
        display_name: r.get(15)?,
        instructions: r.get(16)?,
        processed_keyword: r.get(17)?,
    })
}

pub fn insert(c: &Connection, a: &NewAccount, now: i64) -> Result<i64> {
    c.execute(
        "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username, created_at,
                               smtp_host, smtp_port, smtp_security)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            a.address,
            a.imap_host,
            a.imap_port,
            a.imap_security.as_str(),
            a.username,
            now,
            a.smtp.as_ref().map(|s| &s.host),
            a.smtp.as_ref().map(|s| s.port),
            a.smtp.as_ref().map(|s| s.security.as_str()),
        ],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn get(c: &Connection, id: i64) -> Result<Account> {
    let sql = format!("SELECT {COLUMNS} FROM accounts WHERE id = ?1");
    c.query_row(&sql, [id], |r| Ok(from_row(r)))
        .optional()?
        .ok_or(Error::NotFound)?
}

pub fn list(c: &Connection) -> Result<Vec<Account>> {
    let sql = format!("SELECT {COLUMNS} FROM accounts ORDER BY id");
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map([], |r| Ok(from_row(r)))?;
    rows.map(|r| r?).collect()
}

/// Sets the sync state; `err` is stored as a message (`UiMessage::to_stored`).
pub fn set_state(c: &Connection, id: i64, s: SyncState, err: Option<&UiMessage>) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET sync_state = ?1, last_error = ?2 WHERE id = ?3",
        params![s.as_str(), err.map(UiMessage::to_stored), id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn set_synced(c: &Connection, id: i64, now: i64) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET sync_state = 'idle', last_error = NULL, last_sync_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Sets the permission level (1 read only, 2 + drafts, 3 + send/move/flags/trash).
pub fn set_permission_level(c: &Connection, id: i64, level: u8) -> Result<()> {
    if !(1..=3).contains(&level) {
        return Err(Error::Invalid(format!("permission level: {level}")));
    }
    let n = c.execute(
        "UPDATE accounts SET permission_level = ?1 WHERE id = ?2",
        params![level, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn set_smtp(c: &Connection, id: i64, s: &SmtpSettings) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET smtp_host = ?1, smtp_port = ?2, smtp_security = ?3 WHERE id = ?4",
        params![s.host, s.port, s.security.as_str(), id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn set_display_name(c: &Connection, id: i64, name: Option<&str>) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET display_name = ?1 WHERE id = ?2",
        params![name, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Sets the per-account instructions: trimmed, empty becomes NULL, over the limit is refused.
pub fn set_instructions(c: &Connection, id: i64, text: Option<&str>) -> Result<()> {
    let text = normalize_instructions(text)?;
    let n = c.execute(
        "UPDATE accounts SET instructions = ?1 WHERE id = ?2",
        params![text, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The language of the mail texts for the account; `None` = like the UI.
pub fn get_mail_language(c: &Connection, account_id: i64) -> Result<Option<Lang>> {
    let v: Option<String> = c
        .query_row(
            "SELECT mail_language FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    Ok(v.and_then(|s| Lang::parse(&s)))
}

pub fn set_mail_language(c: &Connection, account_id: i64, l: Option<Lang>) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET mail_language = ?1 WHERE id = ?2",
        params![l.map(Lang::as_str), account_id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn set_processed_keyword(c: &Connection, id: i64, on: bool) -> Result<()> {
    let n = c.execute(
        "UPDATE accounts SET processed_keyword = ?1 WHERE id = ?2",
        params![on, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// How drafts are stored on the server: without `\Seen` (unread) and with an optional IMAP
/// keyword, so a mail client can tell agent drafts apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct DraftMarking {
    pub unread: bool,
    pub keyword: Option<String>,
}

/// At most this many characters for a draft keyword.
pub const DRAFT_KEYWORD_MAX: usize = 40;

/// A usable IMAP keyword (RFC 3501 atom, no system flag): printable ASCII without spaces and
/// without `(){%*"\]`, not starting with `\`. `None` when it is not.
pub fn check_draft_keyword(k: &str) -> Option<String> {
    let k = k.trim();
    let ok = !k.is_empty()
        && k.chars().count() <= DRAFT_KEYWORD_MAX
        && !k.starts_with('\\')
        && k.bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && !b"(){%*\"\\]".contains(&b));
    ok.then(|| k.to_string())
}

pub fn get_draft_marking(c: &Connection, account_id: i64) -> Result<DraftMarking> {
    c.query_row(
        "SELECT draft_unread, draft_keyword FROM accounts WHERE id = ?1",
        [account_id],
        |r| {
            Ok(DraftMarking {
                unread: r.get(0)?,
                keyword: r.get(1)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// The keyword must pass `check_draft_keyword`; a blank one clears it.
pub fn set_draft_marking(c: &Connection, account_id: i64, m: &DraftMarking) -> Result<()> {
    let keyword = match m.keyword.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(k) => Some(
            check_draft_keyword(k).ok_or_else(|| Error::Invalid("draft keyword".to_string()))?,
        ),
    };
    let n = c.execute(
        "UPDATE accounts SET draft_unread = ?1, draft_keyword = ?2 WHERE id = ?3",
        params![m.unread, keyword, account_id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Startup cleanup: a `syncing` state left behind by a crash becomes `idle`.
pub fn reset_syncing(c: &Connection) -> Result<()> {
    c.execute(
        "UPDATE accounts SET sync_state = 'idle' WHERE sync_state = 'syncing'",
        [],
    )?;
    Ok(())
}

/// Deletes the account (folders and locations cascade), then messages left
/// without any location. Messages shared with other accounts stay.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    c.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
    c.execute(
        "DELETE FROM meta WHERE key = ?1",
        [super::settings::style_generator_key(id)],
    )?;
    messages::delete_orphans(c)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::settings::INSTRUCTIONS_MAX_CHARS;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{folders, queue};
    use crate::Db;

    #[test]
    fn mail_language_round_trips() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        assert_eq!(db.read(|c| get_mail_language(c, id)).unwrap(), None);
        db.write(|tx| set_mail_language(tx, id, Some(Lang::En)))
            .unwrap();
        assert_eq!(
            db.read(|c| get_mail_language(c, id)).unwrap(),
            Some(Lang::En)
        );
        db.write(|tx| set_mail_language(tx, id, None)).unwrap();
        assert_eq!(db.read(|c| get_mail_language(c, id)).unwrap(), None);
        assert!(matches!(
            db.write(|tx| set_mail_language(tx, 999, Some(Lang::De))),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            db.read(|c| get_mail_language(c, 999)),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn insert_defaults() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 10)).unwrap();
        let a = db.read(|c| get(c, id)).unwrap();
        assert_eq!(a.address, "a@x.de");
        assert_eq!(a.imap_port, 993);
        assert_eq!(a.imap_security, ImapSecurity::Tls);
        assert_eq!(a.permission_level, 1);
        assert_eq!(a.sync_state, SyncState::Idle);
        assert_eq!(a.last_error, None);
        assert_eq!(a.last_sync_at, None);
        assert_eq!(a.created_at, 10);
        assert!(matches!(
            db.read(|c| get(c, 999)),
            Err(crate::Error::NotFound)
        ));
    }

    #[test]
    fn new_account_has_no_smtp_and_no_display_name() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        let a = db.read(|c| get(c, id)).unwrap();
        assert_eq!((a.smtp, a.display_name), (None, None));
    }

    #[test]
    fn insert_stores_smtp_settings() {
        let db = Db::open_in_memory().unwrap();
        let mut n = new_account("a@x.de");
        n.smtp = Some(SmtpSettings {
            host: "smtp.x.de".into(),
            port: 587,
            security: SmtpSecurity::StartTls,
        });
        let id = db.read(|c| insert(c, &n, 1)).unwrap();
        assert_eq!(db.read(|c| get(c, id)).unwrap().smtp, n.smtp);
    }

    #[test]
    fn permission_level_is_validated_and_stored() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        for level in [2, 3, 1] {
            db.read(|c| set_permission_level(c, id, level)).unwrap();
            assert_eq!(db.read(|c| get(c, id)).unwrap().permission_level, level);
        }
        for bad in [0, 4, 255] {
            let r = db.read(|c| set_permission_level(c, id, bad));
            assert!(matches!(r, Err(crate::Error::Invalid(_))), "{bad}");
        }
        assert_eq!(db.read(|c| get(c, id)).unwrap().permission_level, 1);
        assert!(matches!(
            db.read(|c| set_permission_level(c, 999, 2)),
            Err(crate::Error::NotFound)
        ));
    }

    #[test]
    fn smtp_and_display_name_setters() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        for (host, port, security) in [
            ("smtp.x.de", 465, SmtpSecurity::Tls),
            ("127.0.0.1", 13025, SmtpSecurity::Plain),
            ("smtp.x.de", 587, SmtpSecurity::StartTls),
        ] {
            let s = SmtpSettings {
                host: host.into(),
                port,
                security,
            };
            db.read(|c| set_smtp(c, id, &s)).unwrap();
            assert_eq!(db.read(|c| get(c, id)).unwrap().smtp, Some(s));
        }
        db.read(|c| set_display_name(c, id, Some("Anna Muster")))
            .unwrap();
        let a = db.read(|c| get(c, id)).unwrap();
        assert_eq!(a.display_name.as_deref(), Some("Anna Muster"));
        db.read(|c| set_display_name(c, id, None)).unwrap();
        assert_eq!(db.read(|c| get(c, id)).unwrap().display_name, None);
        let s = SmtpSettings {
            host: "h".into(),
            port: 1,
            security: SmtpSecurity::Tls,
        };
        assert!(matches!(
            db.read(|c| set_smtp(c, 999, &s)),
            Err(crate::Error::NotFound)
        ));
        assert!(matches!(
            db.read(|c| set_display_name(c, 999, None)),
            Err(crate::Error::NotFound)
        ));
    }

    #[test]
    fn smtp_security_round_trips() {
        for s in [
            SmtpSecurity::Tls,
            SmtpSecurity::StartTls,
            SmtpSecurity::Plain,
        ] {
            assert_eq!(s.as_str().parse::<SmtpSecurity>().unwrap(), s);
        }
        assert!("ssl".parse::<SmtpSecurity>().is_err());
    }

    #[test]
    fn duplicate_address_is_error() {
        let db = Db::open_in_memory().unwrap();
        db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        assert!(db.read(|c| insert(c, &new_account("a@x.de"), 2)).is_err());
    }

    #[test]
    fn state_transitions() {
        let db = Db::open_in_memory().unwrap();
        let id = db.read(|c| insert(c, &new_account("a@x.de"), 1)).unwrap();
        let boom =
            UiMessage::new(crate::i18n::message::Code::SyncConnection).with("detail", "boom");
        db.read(|c| set_state(c, id, SyncState::Error, Some(&boom)))
            .unwrap();
        let a = db.read(|c| get(c, id)).unwrap();
        assert_eq!(a.sync_state, SyncState::Error);
        assert_eq!(
            a.last_error.as_deref(),
            Some(r#"{"code":"sync_connection","params":{"detail":"boom"}}"#)
        );
        db.read(|c| set_synced(c, id, 50)).unwrap();
        let a = db.read(|c| get(c, id)).unwrap();
        assert_eq!(a.sync_state, SyncState::Idle);
        assert_eq!(a.last_error, None);
        assert_eq!(a.last_sync_at, Some(50));
        assert_eq!(db.read(list).unwrap().len(), 1);
        assert!(matches!(
            db.read(|c| set_state(c, 999, SyncState::Idle, None)),
            Err(crate::Error::NotFound)
        ));
    }

    #[test]
    fn delete_removes_orphan_messages_but_keeps_shared() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let a1 = insert(c, &new_account("a@x.de"), 1)?;
            let a2 = insert(c, &new_account("b@x.de"), 1)?;
            let f1 = folders::upsert(c, a1, "INBOX", None)?;
            let f2 = folders::upsert(c, a2, "INBOX", None)?;
            let ma = add_msg(c, "A", 1, f1, 1);
            let mb = add_msg(c, "B", 1, f1, 2);
            crate::db::messages::upsert_location(c, mb, f2, 1, &[], &[])?;
            queue::enqueue(c, "message", ma, queue::STAGE_TEXT)?;
            queue::enqueue(c, "message", mb, queue::STAGE_TEXT)?;
            delete(c, a1)?;
            let msgs: i64 = c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            let locs: i64 =
                c.query_row("SELECT COUNT(*) FROM message_locations", [], |r| r.get(0))?;
            let key: String = c.query_row("SELECT message_key FROM messages", [], |r| r.get(0))?;
            let q: i64 = c.query_row("SELECT COUNT(*) FROM index_queue", [], |r| r.get(0))?;
            assert_eq!((msgs, locs, key.as_str(), q), (1, 1, "B", 1));
            assert!(matches!(get(c, a1), Err(crate::Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn instructions_and_keyword_setters() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let id = insert(c, &new_account("a@x.de"), 1)?;
            let other = insert(c, &new_account("b@x.de"), 1)?;
            set_instructions(c, id, Some("  Rechnungen ablegen \n"))?;
            assert_eq!(
                get(c, id)?.instructions.as_deref(),
                Some("Rechnungen ablegen")
            );
            assert_eq!(get(c, other)?.instructions, None);
            set_instructions(c, id, Some("  \n "))?;
            assert_eq!(get(c, id)?.instructions, None);
            set_instructions(c, id, Some("x"))?;
            set_instructions(c, id, None)?;
            assert_eq!(get(c, id)?.instructions, None);
            let max = "ä".repeat(INSTRUCTIONS_MAX_CHARS);
            set_instructions(c, id, Some(&max))?;
            let over = "ä".repeat(INSTRUCTIONS_MAX_CHARS + 1);
            assert!(matches!(
                set_instructions(c, id, Some(&over)),
                Err(Error::Invalid(_))
            ));
            assert_eq!(
                get(c, id)?.instructions.unwrap().chars().count(),
                INSTRUCTIONS_MAX_CHARS
            );
            assert!(matches!(
                set_instructions(c, 999, Some("x")),
                Err(Error::NotFound)
            ));
            assert!(!get(c, id)?.processed_keyword);
            set_processed_keyword(c, id, true)?;
            assert!(get(c, id)?.processed_keyword);
            assert!(!get(c, other)?.processed_keyword);
            set_processed_keyword(c, id, false)?;
            assert!(!get(c, id)?.processed_keyword);
            assert!(matches!(
                set_processed_keyword(c, 999, true),
                Err(Error::NotFound)
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn draft_marking_defaults_set_and_checks() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let id = insert(c, &new_account("a@x.de"), 1)?;
            let other = insert(c, &new_account("b@x.de"), 1)?;
            assert_eq!(get_draft_marking(c, id)?, DraftMarking::default());
            let m = DraftMarking {
                unread: true,
                keyword: Some(" mailbrain ".into()),
            };
            set_draft_marking(c, id, &m)?;
            assert_eq!(
                get_draft_marking(c, id)?,
                DraftMarking {
                    unread: true,
                    keyword: Some("mailbrain".into())
                }
            );
            assert_eq!(get_draft_marking(c, other)?, DraftMarking::default());
            // Blank clears the keyword.
            set_draft_marking(
                c,
                id,
                &DraftMarking {
                    unread: true,
                    keyword: Some("  ".into()),
                },
            )?;
            assert_eq!(get_draft_marking(c, id)?.keyword, None);
            for bad in ["zu prüfen", "a b", "\\Seen", "x(y", "a*", &"k".repeat(41)] {
                assert!(
                    matches!(
                        set_draft_marking(
                            c,
                            id,
                            &DraftMarking {
                                unread: false,
                                keyword: Some(bad.to_string())
                            }
                        ),
                        Err(Error::Invalid(_))
                    ),
                    "{bad}"
                );
            }
            assert_eq!(check_draft_keyword("$label4").as_deref(), Some("$label4"));
            assert!(matches!(get_draft_marking(c, 999), Err(Error::NotFound)));
            assert!(matches!(
                set_draft_marking(c, 999, &DraftMarking::default()),
                Err(Error::NotFound)
            ));
            Ok(())
        })
        .unwrap();
    }
}
