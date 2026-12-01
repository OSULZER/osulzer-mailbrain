//! SMTP submission through lettre (rustls + platform verifier). Sends the exact bytes the
//! compose step produced with an explicit envelope. Error texts carry at most 200 characters
//! of server text, never the password or mail content.

use std::time::Duration;

use lettre::address::Envelope;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::Error as SmtpError;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

use super::compose::Composed;
use super::imap_actions::ActionError;
use crate::db::accounts::{Account, SmtpSecurity, SmtpSettings};
use crate::sync::imap_source::{cap, is_loopback};

const TIMEOUT: Duration = Duration::from_secs(30);

#[async_trait::async_trait]
pub trait SmtpSender: Send + Sync {
    /// Submits `composed` for all of its envelope recipients.
    async fn send(
        &self,
        account: &Account,
        password: &str,
        composed: &Composed,
    ) -> Result<(), ActionError>;
}

pub struct LettreSender;

#[async_trait::async_trait]
impl SmtpSender for LettreSender {
    async fn send(
        &self,
        account: &Account,
        password: &str,
        composed: &Composed,
    ) -> Result<(), ActionError> {
        let settings = account
            .smtp
            .as_ref()
            .ok_or_else(|| ActionError::Rejected("SMTP settings are missing".into()))?;
        let transport = build_transport(settings, &account.username, password)?;
        let from = parse_address(&ascii_domain(&account.address))?;
        let to = composed
            .envelope_recipients
            .iter()
            .map(|r| parse_address(&ascii_domain(r)))
            .collect::<Result<Vec<_>, _>>()?;
        let envelope = Envelope::new(Some(from), to)
            .map_err(|_| ActionError::Rejected("invalid envelope".into()))?;
        transport
            .send_raw(&envelope, &composed.bytes)
            .await
            .map(|_| ())
            .map_err(map_error)
    }
}

/// Connects, authenticates and quits; for the settings dialog.
pub async fn test_smtp(
    settings: &SmtpSettings,
    username: &str,
    password: &str,
) -> Result<(), ActionError> {
    let transport = build_transport(settings, username, password)?;
    match transport.test_connection().await {
        Ok(true) => Ok(()),
        Ok(false) => Err(ActionError::Connection("server does not answer".into())),
        Err(e) => Err(map_error(e)),
    }
}

fn parse_address(a: &str) -> Result<Address, ActionError> {
    a.parse()
        .map_err(|_| ActionError::Rejected("invalid address".into()))
}

/// Converts the domain of `local@domain` to punycode so `RCPT TO` works on servers without
/// SMTPUTF8. A non-ASCII local part stays as is (lettre then refuses it without SMTPUTF8).
pub(crate) fn ascii_domain(addr: &str) -> String {
    match addr.rsplit_once('@') {
        Some((local, domain)) => match idna::domain_to_ascii(domain) {
            Ok(d) => format!("{local}@{d}"),
            Err(_) => addr.to_string(),
        },
        None => addr.to_string(),
    }
}

fn build_transport(
    s: &SmtpSettings,
    username: &str,
    password: &str,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, ActionError> {
    let tls_params = || {
        TlsParameters::builder(s.host.clone())
            .build_rustls()
            .map_err(|_| ActionError::Connection("TLS configuration failed".into()))
    };
    let tls = match s.security {
        SmtpSecurity::Tls => Tls::Wrapper(tls_params()?),
        SmtpSecurity::StartTls => Tls::Required(tls_params()?),
        SmtpSecurity::Plain if is_loopback(&s.host) => Tls::None,
        SmtpSecurity::Plain => {
            return Err(ActionError::Rejected(
                "unencrypted connections are only allowed to a local server".into(),
            ))
        }
    };
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(s.host.as_str())
            .port(s.port)
            .tls(tls)
            .timeout(Some(TIMEOUT))
            .credentials(Credentials::new(username.to_string(), password.to_string()))
            .build(),
    )
}

fn map_error(e: SmtpError) -> ActionError {
    if let Some(code) = e.status() {
        let code = code.to_string();
        if matches!(code.as_str(), "530" | "534" | "535" | "538") {
            return ActionError::Auth;
        }
        if e.is_permanent() && size_exceeded(&code, &e.to_string()) {
            return ActionError::TooLarge(text(&e));
        }
        if e.is_permanent() {
            return ActionError::Rejected(text(&e));
        }
    }
    if e.is_client() {
        // e.g. non-ASCII envelope without SMTPUTF8: the mail was never offered to the server
        return ActionError::Rejected(text(&e));
    }
    ActionError::Connection(if e.is_timeout() {
        "timed out".into()
    } else {
        text(&e)
    })
}

/// A permanent rejection for the message size: reply code 552 (RFC 5321: exceeded storage
/// allocation) or the enhanced status 5.3.4 (message too big for system).
fn size_exceeded(code: &str, message: &str) -> bool {
    code == "552" || message.contains("5.3.4")
}

fn text(e: &SmtpError) -> String {
    cap(e.to_string().replace(['\r', '\n'], " "))
}

#[cfg(test)]
#[path = "smtp_tests.rs"]
mod tests;
