//! The SMTP settings of an account: validation, the optional connection test and saving.

use std::sync::Arc;

use mailbrain_core::actions::imap_actions::ActionError;
use mailbrain_core::actions::smtp::test_smtp;
use mailbrain_core::db::accounts::{self, SmtpSecurity, SmtpSettings};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::secrets::SecretStore;
use mailbrain_core::sync::imap_source::is_loopback;
use mailbrain_core::Db;
use tauri::State;

use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

fn smtp_port_error() -> UiMessage {
    UiMessage::new(Code::SmtpPort)
        .with("min", 1)
        .with("max", u16::MAX)
}

/// Host trimmed and non-empty, port 1–65535, `plain` only for loopback hosts.
fn validate_smtp(host: &str, port: u32, security: SmtpSecurity) -> Result<SmtpSettings, UiMessage> {
    let host = host.trim();
    if host.is_empty() {
        return Err(UiMessage::new(Code::SmtpHost));
    }
    let port = u16::try_from(port)
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(smtp_port_error)?;
    if security == SmtpSecurity::Plain && !is_loopback(host) {
        return Err(UiMessage::new(Code::SmtpPlain));
    }
    Ok(SmtpSettings {
        host: host.to_string(),
        port,
        security,
    })
}

/// The optional SMTP fields of a new account: all empty = none; otherwise validated like
/// `save_smtp` (security defaults to implicit TLS).
pub(crate) fn optional_smtp(
    host: Option<&str>,
    port: Option<u32>,
    security: Option<SmtpSecurity>,
) -> Result<Option<SmtpSettings>, UiMessage> {
    if host.is_none_or(|h| h.trim().is_empty()) && port.is_none() && security.is_none() {
        return Ok(None);
    }
    validate_smtp(
        host.unwrap_or_default(),
        port.unwrap_or(0),
        security.unwrap_or(SmtpSecurity::Tls),
    )
    .map(Some)
}

fn smtp_test_error(e: &ActionError) -> UiMessage {
    UiMessage::new(match e {
        ActionError::Auth => Code::SmtpAuth,
        ActionError::Connection(_) => Code::SmtpUnreachable,
        _ => Code::SmtpRejected,
    })
}

/// Validates, optionally tests the connection with the account's username and keyring
/// password, and only then stores the settings.
async fn save_smtp_settings(
    db: Db,
    secrets: Arc<dyn SecretStore>,
    account_id: i64,
    host: String,
    port: u32,
    security: SmtpSecurity,
    test: bool,
) -> Result<AccountSettings, UiMessage> {
    let settings = validate_smtp(&host, port, security)?;
    if test {
        let d = db.clone();
        let (username, password) = blocking_msg(move || {
            let a = d
                .read(|c| accounts::get(c, account_id))
                .map_err(|e| user_error(&e))?;
            let password = secrets
                .get_password(account_id)
                .map_err(|_| UiMessage::new(Code::KeyringRead))?
                .ok_or_else(|| UiMessage::new(Code::NoStoredPassword))?;
            Ok((a.username, password))
        })
        .await?;
        test_smtp(&settings, &username, &password)
            .await
            .map_err(|e| smtp_test_error(&e))?;
    }
    blocking_msg(move || {
        db.write(|tx| accounts::set_smtp(tx, account_id, &settings))
            .map_err(|e| user_error(&e))?;
        account_settings(&db, account_id)
    })
    .await
}

#[tauri::command]
pub async fn save_smtp(
    account_id: i64,
    host: String,
    port: u32,
    security: SmtpSecurity,
    test: bool,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    save_smtp_settings(
        state.db.clone(),
        state.secrets.clone(),
        account_id,
        host,
        port,
        security,
        test,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mailbrain_core::secrets::MemoryStore;

    use super::super::test_support::*;
    use super::*;

    fn port_error() -> UiMessage {
        UiMessage::new(Code::SmtpPort)
            .with("min", 1)
            .with("max", 65535)
    }

    #[test]
    fn smtp_validation_has_coded_errors() {
        assert_eq!(
            validate_smtp("  ", 465, SmtpSecurity::Tls).unwrap_err(),
            UiMessage::new(Code::SmtpHost)
        );
        for port in [0, 65536, 70000] {
            assert_eq!(
                validate_smtp("smtp.firma.at", port, SmtpSecurity::Tls).unwrap_err(),
                port_error(),
                "{port}"
            );
        }
        assert_eq!(
            validate_smtp("smtp.firma.at", 25, SmtpSecurity::Plain).unwrap_err(),
            UiMessage::new(Code::SmtpPlain)
        );
        let ok = validate_smtp(" smtp.firma.at ", 587, SmtpSecurity::StartTls).unwrap();
        assert_eq!(
            (ok.host.as_str(), ok.port, ok.security),
            ("smtp.firma.at", 587, SmtpSecurity::StartTls)
        );
        for host in ["127.0.0.1", "localhost", "::1"] {
            assert!(
                validate_smtp(host, 13025, SmtpSecurity::Plain).is_ok(),
                "{host}"
            );
        }
    }

    #[test]
    fn optional_smtp_for_new_accounts() {
        assert_eq!(optional_smtp(None, None, None).unwrap(), None);
        assert_eq!(optional_smtp(Some("  "), None, None).unwrap(), None);
        let s = optional_smtp(Some("smtp.firma.at"), Some(465), None)
            .unwrap()
            .unwrap();
        assert_eq!((s.port, s.security), (465, SmtpSecurity::Tls));
        assert_eq!(
            optional_smtp(Some("smtp.firma.at"), None, None).unwrap_err(),
            port_error()
        );
        assert_eq!(
            optional_smtp(None, Some(465), Some(SmtpSecurity::Tls)).unwrap_err(),
            UiMessage::new(Code::SmtpHost)
        );
        assert_eq!(
            optional_smtp(Some("smtp.firma.at"), Some(25), Some(SmtpSecurity::Plain)).unwrap_err(),
            UiMessage::new(Code::SmtpPlain)
        );
    }

    #[test]
    fn smtp_test_errors_have_codes() {
        assert_eq!(
            smtp_test_error(&ActionError::Auth),
            UiMessage::new(Code::SmtpAuth)
        );
        assert_eq!(
            smtp_test_error(&ActionError::Connection("x".into())),
            UiMessage::new(Code::SmtpUnreachable)
        );
        assert_eq!(
            smtp_test_error(&ActionError::Rejected("x".into())),
            UiMessage::new(Code::SmtpRejected)
        );
    }

    #[test]
    fn save_smtp_without_test_stores_and_validates() {
        let (db, id) = setup();
        let secrets = store_with_password(id);
        tauri::async_runtime::block_on(async {
            let e = save_smtp_settings(
                db.clone(),
                secrets.clone(),
                id,
                "smtp.firma.at".into(),
                25,
                SmtpSecurity::Plain,
                false,
            )
            .await
            .unwrap_err();
            assert_eq!(e, UiMessage::new(Code::SmtpPlain));
            assert_eq!(account_settings(&db, id).unwrap().smtp, None);

            let s = save_smtp_settings(
                db.clone(),
                secrets.clone(),
                id,
                "smtp.firma.at".into(),
                465,
                SmtpSecurity::Tls,
                false,
            )
            .await
            .unwrap();
            assert_eq!(s.smtp.unwrap().host, "smtp.firma.at");

            let e = save_smtp_settings(
                db.clone(),
                secrets,
                999,
                "smtp.firma.at".into(),
                465,
                SmtpSecurity::Tls,
                false,
            )
            .await
            .unwrap_err();
            assert_eq!(e, UiMessage::new(Code::NotFound));
        });
    }

    #[test]
    fn save_smtp_with_failing_test_saves_nothing() {
        let (db, id) = setup();
        // A port nothing listens on.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        tauri::async_runtime::block_on(async {
            let e = save_smtp_settings(
                db.clone(),
                store_with_password(id),
                id,
                "127.0.0.1".into(),
                port as u32,
                SmtpSecurity::Plain,
                true,
            )
            .await
            .unwrap_err();
            assert_eq!(e, UiMessage::new(Code::SmtpUnreachable));
            assert_eq!(account_settings(&db, id).unwrap().smtp, None);

            let e = save_smtp_settings(
                db.clone(),
                Arc::new(MemoryStore::default()),
                id,
                "127.0.0.1".into(),
                port as u32,
                SmtpSecurity::Plain,
                true,
            )
            .await
            .unwrap_err();
            assert_eq!(e, UiMessage::new(Code::NoStoredPassword));
        });
    }
}
