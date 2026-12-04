//! Unit tests of the SMTP sender: policy checks, address conversion and error mapping against
//! a tiny scripted server.

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;
use crate::db::accounts::{Account, SmtpSecurity, SmtpSettings, SyncState};

fn settings(host: &str, port: u16, security: SmtpSecurity) -> SmtpSettings {
    SmtpSettings {
        host: host.into(),
        port,
        security,
    }
}

fn account(smtp: Option<SmtpSettings>) -> Account {
    Account {
        id: 1,
        address: "me@example.com".into(),
        imap_host: "imap.example.com".into(),
        imap_port: 993,
        imap_security: crate::db::accounts::ImapSecurity::Tls,
        username: "me".into(),
        auth_type: "password".into(),
        permission_level: 3,
        sync_state: SyncState::Idle,
        last_sync_at: None,
        last_error: None,
        created_at: 0,
        smtp,
        display_name: None,
        instructions: None,
        processed_keyword: false,
        agent_keyword: None,
    }
}

fn composed(to: &str) -> Composed {
    Composed {
        message_id_header: "<x@example.com>".into(),
        bytes: b"From: me@example.com\r\nTo: you@example.com\r\nSubject: Hi\r\n\r\nHello\r\n"
            .to_vec(),
        envelope_recipients: vec![to.into()],
    }
}

/// Scripted SMTP server: greets, offers AUTH PLAIN, answers AUTH with `auth_reply`, accepts
/// MAIL, answers RCPT with `rcpt_reply`.
async fn fake_smtp(auth_reply: &'static str, rcpt_reply: &'static str) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let (r, mut w) = s.into_split();
                let mut r = BufReader::new(r);
                w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                let mut line = String::new();
                loop {
                    line.clear();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let up = line.to_ascii_uppercase();
                    let out: &str = if up.starts_with("EHLO") {
                        "250-fake\r\n250-AUTH PLAIN\r\n250 8BITMIME\r\n"
                    } else if up.starts_with("AUTH") {
                        auth_reply
                    } else if up.starts_with("MAIL") {
                        "250 ok\r\n"
                    } else if up.starts_with("RCPT") {
                        rcpt_reply
                    } else if up.starts_with("QUIT") {
                        "221 bye\r\n"
                    } else {
                        "250 ok\r\n"
                    };
                    w.write_all(out.as_bytes()).await.unwrap();
                }
            });
        }
    });
    port
}

#[test]
fn ascii_recipient_domain_is_punycoded() {
    assert_eq!(ascii_domain("a@bücher.example"), "a@xn--bcher-kva.example");
    assert_eq!(ascii_domain("a@example.com"), "a@example.com");
    assert_eq!(
        ascii_domain("Üser@bücher.example"),
        "Üser@xn--bcher-kva.example"
    );
}

#[test]
fn plain_is_loopback_only() {
    let s = settings("smtp.example.com", 25, SmtpSecurity::Plain);
    let e = build_transport(&s, "u", "p").expect_err("must refuse");
    assert!(matches!(e, ActionError::Rejected(_)), "got {e:?}");
    for h in ["127.0.0.1", "localhost", "[::1]"] {
        build_transport(&settings(h, 25, SmtpSecurity::Plain), "u", "p").unwrap();
    }
    build_transport(
        &settings("smtp.example.com", 465, SmtpSecurity::Tls),
        "u",
        "p",
    )
    .unwrap();
    build_transport(
        &settings("smtp.example.com", 587, SmtpSecurity::StartTls),
        "u",
        "p",
    )
    .unwrap();
}

#[tokio::test]
async fn send_without_smtp_settings_is_rejected() {
    let e = LettreSender
        .send(&account(None), "pw", &composed("you@example.com"))
        .await
        .unwrap_err();
    assert!(matches!(e, ActionError::Rejected(_)), "got {e:?}");
}

#[tokio::test]
async fn refused_connection_is_connection_error() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let s = settings("127.0.0.1", port, SmtpSecurity::Plain);
    let e = test_smtp(&s, "u", "pw").await.unwrap_err();
    assert!(matches!(e, ActionError::Connection(_)), "got {e:?}");
    let e = LettreSender
        .send(&account(Some(s)), "pw", &composed("you@example.com"))
        .await
        .unwrap_err();
    assert!(matches!(e, ActionError::Connection(_)), "got {e:?}");
}

#[tokio::test]
async fn wrong_credentials_are_auth_error_without_password() {
    let port = fake_smtp("535 5.7.8 nope\r\n", "250 ok\r\n").await;
    let s = settings("127.0.0.1", port, SmtpSecurity::Plain);
    let e = test_smtp(&s, "u", "s3cret-pw").await.unwrap_err();
    assert!(matches!(e, ActionError::Auth), "got {e:?}");
    let e = LettreSender
        .send(&account(Some(s)), "s3cret-pw", &composed("you@example.com"))
        .await
        .unwrap_err();
    assert!(matches!(e, ActionError::Auth), "got {e:?}");
    assert!(!format!("{e:?}{e}").contains("s3cret-pw"));
}

#[tokio::test]
async fn permanent_recipient_rejection_is_rejected_and_capped() {
    let long = "x".repeat(500);
    let reply: &'static str = Box::leak(format!("550 5.1.1 {long}\r\n").into_boxed_str());
    let port = fake_smtp("235 ok\r\n", reply).await;
    let s = settings("127.0.0.1", port, SmtpSecurity::Plain);
    let e = LettreSender
        .send(&account(Some(s)), "pw", &composed("you@example.com"))
        .await
        .unwrap_err();
    match e {
        ActionError::Rejected(t) => assert!(t.chars().count() <= 200, "{}", t.len()),
        other => panic!("got {other:?}"),
    }
}

#[tokio::test]
async fn test_smtp_succeeds_against_scripted_server() {
    let port = fake_smtp("235 ok\r\n", "250 ok\r\n").await;
    test_smtp(&settings("127.0.0.1", port, SmtpSecurity::Plain), "u", "pw")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_size_rejection_is_too_large() {
    for reply in [
        "552 5.3.4 Message size exceeds fixed maximum message size\r\n",
        "554 5.3.4 Message too big for system\r\n",
    ] {
        let port = fake_smtp("235 ok\r\n", reply).await;
        let s = settings("127.0.0.1", port, SmtpSecurity::Plain);
        let e = LettreSender
            .send(&account(Some(s)), "pw", &composed("you@example.com"))
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::TooLarge(_)), "{reply}: got {e:?}");
    }
}
