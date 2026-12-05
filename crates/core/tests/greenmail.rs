//! Integration tests against a real IMAP server (GreenMail).
//!
//! Start it with `docker compose -f docker-compose.test.yml up -d`, then run
//! `cargo test -p mailbrain-core --test greenmail -- --ignored --test-threads=1`.
//! Host ports default to 3143 (IMAP) / 3025 (SMTP); override with
//! `MAILBRAIN_TEST_IMAP_PORT` / `MAILBRAIN_TEST_SMTP_PORT` (same variables as the compose file).
//!
//! Every test creates its own mailbox user (GreenMail creates one on first delivery, login and
//! password are the address), so the tests are independent and can be re-run on a used container.

use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lettre::address::Envelope;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use mail_parser::MimeHeaders;
use mailbrain_core::access::Grants;
use mailbrain_core::actions::imap_actions::{connect_actions, ActionError, ImapActions};
use mailbrain_core::actions::testing::result_json;
use mailbrain_core::db::accounts::{self, ImapSecurity, NewAccount};
use mailbrain_core::db::folders::FolderRole;
use mailbrain_core::mail::model::PartInfo;
use mailbrain_core::sync::imap_source::{ImapConfig, ImapSource};
use mailbrain_core::sync::{CycleReport, MailSource, SyncEngine, SyncError};
use mailbrain_core::Db;
use tokio_util::sync::CancellationToken;

const HINT: &str =
    "GreenMail not reachable; start it with: docker compose -f docker-compose.test.yml up -d";

fn port(var: &str, default: u16) -> u16 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn imap_port() -> u16 {
    port("MAILBRAIN_TEST_IMAP_PORT", 3143)
}

fn smtp_port() -> u16 {
    port("MAILBRAIN_TEST_SMTP_PORT", 3025)
}

/// A fresh mailbox user per call: unique across tests and across runs.
fn unique_address() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "u{nanos}-{}-{}@example.com",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn config(user: &str, password: &str) -> ImapConfig {
    ImapConfig {
        host: "127.0.0.1".into(),
        port: imap_port(),
        security: ImapSecurity::Plain,
        username: user.into(),
        password: password.into(),
    }
}

fn require_server() {
    for p in [imap_port(), smtp_port()] {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], p));
        TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("{HINT} (127.0.0.1:{p}: {e})"));
    }
}

/// Delivers a raw RFC 5322 message via SMTP; GreenMail creates the recipient on first delivery.
async fn deliver(to: &str, raw: &str) {
    let smtp = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
        .port(smtp_port())
        .build();
    let env = Envelope::new(
        Some("sender@example.org".parse().unwrap()),
        vec![to.parse().unwrap()],
    )
    .unwrap();
    smtp.send_raw(&env, raw.replace('\n', "\r\n").as_bytes())
        .await
        .expect("SMTP delivery");
}

fn mail_plain(to: &str) -> String {
    format!(
        "From: =?UTF-8?Q?J=C3=BCrgen_M=C3=BCller?= <juergen@example.org>\n\
         To: {to}\n\
         Subject: =?UTF-8?Q?Gr=C3=BC=C3=9Fe_aus_K=C3=B6ln?=\n\
         Date: Mon, 03 Mar 2025 10:00:00 +0000\n\
         Message-ID: <plain-{to}>\n\
         MIME-Version: 1.0\n\
         Content-Type: text/plain; charset=utf-8\n\
         Content-Transfer-Encoding: quoted-printable\n\
         \n\
         Gr=C3=BC=C3=9Fe aus K=C3=B6ln, schoenes Wetter heute.\n"
    )
}

fn mail_alternative(to: &str) -> String {
    format!(
        "From: alice@example.org\n\
         To: {to}\n\
         Subject: Alternative\n\
         Date: Tue, 04 Mar 2025 10:00:00 +0000\n\
         Message-ID: <alt-{to}>\n\
         MIME-Version: 1.0\n\
         Content-Type: multipart/alternative; boundary=\"b1\"\n\
         \n\
         --b1\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         Plain version\n\
         --b1\n\
         Content-Type: text/html; charset=utf-8\n\
         \n\
         <p>HTML version</p>\n\
         --b1--\n"
    )
}

fn mail_pdf(to: &str) -> String {
    format!(
        "From: bob@example.org\n\
         To: {to}\n\
         Subject: Rechnung\n\
         Date: Wed, 05 Mar 2025 10:00:00 +0000\n\
         Message-ID: <pdf-{to}>\n\
         MIME-Version: 1.0\n\
         Content-Type: multipart/mixed; boundary=\"b2\"\n\
         \n\
         --b2\n\
         Content-Type: text/html; charset=utf-8\n\
         \n\
         <p>Rechnung im Anhang</p>\n\
         --b2\n\
         Content-Type: application/pdf; name=\"rechnung.pdf\"\n\
         Content-Disposition: attachment; filename=\"rechnung.pdf\"\n\
         Content-Transfer-Encoding: base64\n\
         \n\
         JVBERi0xLjQKJSVFT0YK\n\
         --b2--\n"
    )
}

fn engine(db: &Db, src: ImapSource, addr: &str) -> SyncEngine<ImapSource> {
    let id = db
        .write(|c| {
            accounts::insert(
                c,
                &NewAccount {
                    address: addr.into(),
                    imap_host: "127.0.0.1".into(),
                    imap_port: imap_port(),
                    imap_security: ImapSecurity::Plain,
                    username: addr.into(),
                    smtp: None,
                },
                1,
            )
        })
        .unwrap();
    SyncEngine::new(db.clone(), src, id)
}

async fn cycle(e: &mut SyncEngine<ImapSource>) -> CycleReport {
    e.run_cycle(&CancellationToken::new(), &|| {})
        .await
        .expect("sync cycle")
}

#[tokio::test]
#[ignore]
async fn wrong_password_is_auth_error() {
    require_server();
    let user = unique_address();
    deliver(&user, &mail_plain(&user)).await;
    let err = ImapSource::connect(&config(&user, "wrong"))
        .await
        .err()
        .expect("login must fail");
    assert!(matches!(err, SyncError::Auth), "got {err:?}");
    assert!(!format!("{err:?}{err}").contains("wrong"));
}

#[tokio::test]
#[ignore]
async fn plain_to_non_loopback_is_refused() {
    // No server needed: the refusal happens before any network access.
    let cfg = ImapConfig {
        host: "example.com".into(),
        port: 143,
        security: ImapSecurity::Plain,
        username: "u".into(),
        password: "p".into(),
    };
    let err = ImapSource::connect(&cfg).await.err().expect("must refuse");
    assert!(matches!(&err, SyncError::Connection(m) if m.contains("unencrypted")));
}

#[tokio::test]
#[ignore]
async fn lists_inbox() {
    require_server();
    let user = unique_address();
    deliver(&user, &mail_plain(&user)).await;
    let mut src = ImapSource::connect(&config(&user, &user)).await.unwrap();
    let folders = src.list_folders().await.unwrap();
    let inbox = folders
        .iter()
        .find(|f| f.path == "INBOX")
        .unwrap_or_else(|| panic!("no INBOX in {folders:?}"));
    assert_eq!(inbox.role, Some(FolderRole::Inbox));
    assert!(inbox.selectable);
    let state = src.examine("INBOX").await.unwrap();
    assert_eq!(state.exists, 1);
    assert!(state.uidnext >= 2 && state.uidvalidity > 0);
    src.logout().await;
}

#[tokio::test]
#[ignore]
async fn full_cycle_against_real_server() {
    require_server();
    let user = unique_address();
    deliver(&user, &mail_plain(&user)).await;
    deliver(&user, &mail_alternative(&user)).await;
    deliver(&user, &mail_pdf(&user)).await;

    let db = Db::open_in_memory().unwrap();
    let src = ImapSource::connect(&config(&user, &user)).await.unwrap();
    let mut e = engine(&db, src, &user);
    let report = cycle(&mut e).await;
    assert_eq!(report.headers_fetched, 3);
    assert_eq!(report.texts_fetched, 3);
    assert_eq!(report.text_failures, 0);

    let n: i64 = db
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 3);

    let row = |subject_like: &str| -> (String, Option<String>, Option<String>, String) {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT m.subject, m.body_text, m.from_name, l.text_parts FROM messages m \
                 JOIN message_locations l ON l.message_id = m.id WHERE m.subject LIKE ?1",
                [subject_like],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?)
        })
        .unwrap()
    };

    let (subject, body, from_name, _) = row("Gr%");
    assert_eq!(subject, "Grüße aus Köln");
    assert_eq!(from_name.as_deref(), Some("Jürgen Müller"));
    assert!(
        body.unwrap().contains("Grüße aus Köln"),
        "body_text must carry the umlaut text"
    );

    let (_, body, _, parts) = row("Alternative");
    let parts: Vec<PartInfo> = serde_json::from_str(&parts).unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].mime_type, "text/plain");
    assert!(body.unwrap().contains("Plain version"));

    let (_, body, _, parts) = row("Rechnung");
    let parts: Vec<PartInfo> = serde_json::from_str(&parts).unwrap();
    assert_eq!(parts.len(), 1, "exactly the HTML part: {parts:?}");
    assert_eq!(parts[0].mime_type, "text/html");
    assert!(parts.iter().all(|p| p.mime_type != "application/pdf"));
    assert!(body.unwrap().contains("Rechnung im Anhang"));
}

/// Creates a folder with a plain async-imap session (the clients under test cannot create).
async fn create_folder(user: &str, name: &str) {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", imap_port()))
        .await
        .unwrap();
    let mut client = async_imap::Client::new(tcp);
    client.read_response().await.unwrap();
    let mut session = client.login(user, user).await.map_err(|(e, _)| e).unwrap();
    session.create(name).await.unwrap();
    session.logout().await.unwrap();
}

#[tokio::test]
#[ignore]
async fn write_actions_append_move_flags_remove() {
    require_server();
    let user = unique_address();
    deliver(&user, &mail_plain(&user)).await;
    create_folder(&user, "Archiv").await;

    let mut c = connect_actions(&config(&user, &user)).await.unwrap();
    let caps = c.capabilities().await.unwrap();
    assert!(caps.uidplus, "GreenMail announces UIDPLUS: {caps:?}");
    assert!(!caps.gmail);

    let mid = format!("<append-{user}>");
    let raw = format!(
        "From: {user}\r\nTo: {user}\r\nSubject: Entwurf\r\nMessage-ID: {mid}\r\n\
         Date: Mon, 03 Mar 2025 10:00:00 +0000\r\n\r\nHallo\r\n"
    );
    let (inbox_v, uid) = c
        .append("INBOX", &["\\Seen"], raw.as_bytes())
        .await
        .unwrap()
        .expect("APPENDUID");
    assert!(c.exists("INBOX", inbox_v, uid).await.unwrap());
    assert_eq!(
        c.search_message_id("INBOX", inbox_v, &mid).await.unwrap(),
        vec![uid]
    );
    // A stale UIDVALIDITY stops before anything is changed.
    assert!(matches!(
        c.move_uid("INBOX", inbox_v + 1, uid, "Archiv").await,
        Err(ActionError::UidValidityChanged)
    ));

    let (archiv_v, new) = c
        .move_uid("INBOX", inbox_v, uid, "Archiv")
        .await
        .unwrap()
        .expect("COPYUID");
    assert!(!c.exists("INBOX", inbox_v, uid).await.unwrap());
    assert!(c.exists("Archiv", archiv_v, new).await.unwrap());
    assert_eq!(
        c.search_message_id("Archiv", archiv_v, &mid).await.unwrap(),
        vec![new]
    );
    assert!(matches!(
        c.move_uid("INBOX", inbox_v, uid, "Archiv").await,
        Err(ActionError::Gone)
    ));

    c.set_flags("Archiv", archiv_v, new, &["\\Flagged"], &["\\Seen"])
        .await
        .unwrap();
    let mut src = ImapSource::connect(&config(&user, &user)).await.unwrap();
    src.list_folders().await.unwrap();
    assert_eq!(src.examine("Archiv").await.unwrap().uidvalidity, archiv_v);
    let flags = src.fetch_flags(new, new).await.unwrap();
    assert_eq!(flags.len(), 1);
    assert!(flags[0].1.contains(&"\\Flagged".to_string()), "{flags:?}");
    assert!(!flags[0].1.contains(&"\\Seen".to_string()), "{flags:?}");
    src.logout().await;

    c.remove_uid("Archiv", archiv_v, new).await.unwrap();
    assert!(!c.exists("Archiv", archiv_v, new).await.unwrap());
    assert_eq!(
        c.search_message_id("Archiv", archiv_v, &mid).await.unwrap(),
        Vec::<u32>::new()
    );

    // The delivered mail in INBOX is untouched.
    assert!(c.exists("INBOX", inbox_v, 1).await.unwrap());
    assert!(matches!(
        c.append("Gibt es nicht", &[], b"x").await,
        Err(ActionError::Rejected(_))
    ));
    c.logout().await;
}

#[tokio::test]
#[ignore]
async fn second_cycle_is_incremental() {
    require_server();
    let user = unique_address();
    deliver(&user, &mail_plain(&user)).await;
    deliver(&user, &mail_alternative(&user)).await;

    let db = Db::open_in_memory().unwrap();
    let src = ImapSource::connect(&config(&user, &user)).await.unwrap();
    let mut e = engine(&db, src, &user);
    assert_eq!(cycle(&mut e).await.headers_fetched, 2);

    deliver(&user, &mail_pdf(&user)).await;
    let report = cycle(&mut e).await;
    assert_eq!(report.headers_fetched, 1);
    assert_eq!(report.texts_fetched, 1);
}

#[tokio::test]
#[ignore]
async fn smtp_sender_delivers_composed_mail() {
    use mailbrain_core::actions::compose::{compose, Outgoing};
    use mailbrain_core::actions::smtp::{test_smtp, LettreSender, SmtpSender};
    use mailbrain_core::db::accounts::{SmtpSecurity, SmtpSettings};
    use mailbrain_core::mail::model::Address;

    require_server();
    let sender = unique_address();
    let rcpt = unique_address();
    let settings = SmtpSettings {
        host: "127.0.0.1".into(),
        port: smtp_port(),
        security: SmtpSecurity::Plain,
    };
    // GreenMail authenticates against existing users; delivery creates them.
    deliver(&sender, &mail_plain(&sender)).await;
    test_smtp(&settings, &sender, &sender).await.unwrap();

    let db = Db::open_in_memory().unwrap();
    let id = db
        .write(|c| {
            accounts::insert(
                c,
                &NewAccount {
                    address: sender.clone(),
                    imap_host: "127.0.0.1".into(),
                    imap_port: imap_port(),
                    imap_security: ImapSecurity::Plain,
                    username: sender.clone(),
                    smtp: Some(settings),
                },
                1,
            )
        })
        .unwrap();
    let account = db.read(|c| accounts::get(c, id)).unwrap();
    let addr = |a: &str| Address {
        name: None,
        addr: a.into(),
    };
    let composed = compose(
        Outgoing {
            from: addr(&sender),
            to: vec![addr(&rcpt)],
            cc: vec![],
            bcc: vec![],
            subject: "Grüße per SMTP".into(),
            text: "Hallo aus dem Test".into(),
            signature: None,
            reply: None,
            forward: None,
            attachments: vec![],
            lang: mailbrain_core::i18n::Lang::De,
        },
        1_700_000_000,
    )
    .unwrap();
    LettreSender
        .send(&account, &sender, &composed)
        .await
        .expect("send");

    let mut src = ImapSource::connect(&config(&rcpt, &rcpt)).await.unwrap();
    let inbox_v = src.examine("INBOX").await.unwrap().uidvalidity;
    src.logout().await;
    let mut c = connect_actions(&config(&rcpt, &rcpt)).await.unwrap();
    let uid = c
        .search_message_id("INBOX", inbox_v, &composed.message_id_header)
        .await
        .unwrap();
    assert_eq!(uid.len(), 1, "mail not delivered: {uid:?}");
}

// ------------------------------------------------------------------ stage 3: write actions

mod write {
    use std::sync::Arc;

    use mailbrain_core::actions::service::{
        ActionOutcome, ActionService, ImapActionConnector, NewMail, SignatureChoice,
    };
    use mailbrain_core::actions::smtp::LettreSender;
    use mailbrain_core::db::accounts::{SmtpSecurity, SmtpSettings};
    use mailbrain_core::db::activity::{self, Kind, NewActivity};
    use mailbrain_core::db::{drafts, folders, recipients, signatures};
    use mailbrain_core::mail::model::RemoteHeader;
    use mailbrain_core::secrets::{MemoryStore, SecretStore};

    use super::*;

    pub struct Fx {
        pub svc: ActionService,
        pub db: Db,
        pub user: String,
        pub acc: i64,
    }

    /// A fresh user with one delivered mail in INBOX, the four folders, a synced database,
    /// permission level 3 and a real `ActionService` (real IMAP connector and SMTP sender).
    pub async fn setup() -> Fx {
        require_server();
        let user = unique_address();
        deliver(&user, &mail_plain(&user)).await;
        for name in ["Drafts", "Sent", "Trash", "Archive"] {
            create_folder(&user, name).await;
        }
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| {
                let id = accounts::insert(
                    c,
                    &NewAccount {
                        address: user.clone(),
                        imap_host: "127.0.0.1".into(),
                        imap_port: imap_port(),
                        imap_security: ImapSecurity::Plain,
                        username: user.clone(),
                        smtp: Some(SmtpSettings {
                            host: "127.0.0.1".into(),
                            port: smtp_port(),
                            security: SmtpSecurity::Plain,
                        }),
                    },
                    1,
                )?;
                accounts::set_permission_level(c, id, 3)?;
                Ok(id)
            })
            .unwrap();
        let src = ImapSource::connect(&config(&user, &user)).await.unwrap();
        let mut e = SyncEngine::new(db.clone(), src, acc);
        let report = cycle(&mut e).await;
        assert_eq!(report.headers_fetched, 1);
        // GreenMail announces no SPECIAL-USE: the roles come from the folder names.
        let roles: Vec<(String, Option<FolderRole>, bool)> = db
            .read(|c| folders::list(c, acc))
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.role, f.role_by_name))
            .collect();
        assert_eq!(
            roles,
            [
                ("Archive".to_string(), Some(FolderRole::Archive), true),
                ("Drafts".to_string(), Some(FolderRole::Drafts), true),
                ("INBOX".to_string(), Some(FolderRole::Inbox), false),
                ("Sent".to_string(), Some(FolderRole::Sent), true),
                ("Trash".to_string(), Some(FolderRole::Trash), true),
            ]
        );
        let secrets = Arc::new(MemoryStore::default());
        secrets.set_password(acc, &user).unwrap();
        let svc = ActionService::new(
            db.clone(),
            secrets,
            Arc::new(ImapActionConnector),
            Arc::new(LettreSender),
            Arc::new(|_| {}),
        );
        Fx { svc, db, user, acc }
    }

    impl Fx {
        pub fn folder_id(&self, path: &str) -> i64 {
            let (acc, path) = (self.acc, path.to_string());
            self.db
                .read(|c| {
                    Ok(folders::list(c, acc)?
                        .into_iter()
                        .find(|f| f.path == path)
                        .unwrap_or_else(|| panic!("no folder {path}"))
                        .id)
                })
                .unwrap()
        }

        /// The synced INBOX mail.
        pub fn inbox_message(&self) -> i64 {
            self.db
                .read(|c| Ok(c.query_row("SELECT id FROM messages", [], |r| r.get(0))?))
                .unwrap()
        }

        /// `(folder path, uid, flags)` of every stored location of the message.
        pub fn locations(&self, message_id: i64) -> Vec<(String, u32, Vec<String>)> {
            self.db
                .read(|c| {
                    let mut st = c.prepare(
                        "SELECT f.path, l.uid, l.flags FROM message_locations l \
                         JOIN folders f ON f.id = l.folder_id WHERE l.message_id = ?1",
                    )?;
                    let rows = st
                        .query_map([message_id], |r| {
                            let flags: String = r.get(2)?;
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                serde_json::from_str(&flags).unwrap_or_default(),
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .unwrap()
        }

        pub fn allow(&self, entry: &str) {
            let (acc, entry) = (self.acc, entry.to_string());
            self.db
                .write(|c| recipients::add(c, acc, &entry, 1))
                .unwrap();
        }

        pub fn mail(&self, to: &[&str], subject: &str) -> NewMail {
            NewMail {
                account_id: self.acc,
                to: to.iter().map(|s| s.to_string()).collect(),
                cc: vec![],
                bcc: vec![],
                subject: subject.into(),
                text: "Hallo aus dem Test".into(),
                signature: SignatureChoice::Default,
            }
        }

        /// Logs the outcome the way the MCP layer does; returns the activity id.
        pub fn log<R>(&self, tool: &str, o: &ActionOutcome<R>) -> i64 {
            self.db
                .write(|c| {
                    activity::append(
                        c,
                        &NewActivity {
                            ts: now_secs(),
                            client_id: None,
                            client_name: "agent",
                            tool,
                            kind: Kind::Write,
                            account_id: Some(o.account_id),
                            message_id: o.message_id,
                            params: &serde_json::json!({}),
                            ok: true,
                            result: &o.summary,
                            undo: o.undo.as_ref(),
                        },
                    )
                })
                .unwrap()
        }

        pub fn sign(&self) {
            let acc = self.acc;
            self.db
                .write(|c| signatures::create(c, acc, "Standard", "Viele Grüße\nTest", None, 1))
                .unwrap();
        }
    }

    pub fn now_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    /// Headers of every mail in `folder` as the server has them now.
    pub async fn server_headers(user: &str, folder: &str) -> Vec<RemoteHeader> {
        let mut src = ImapSource::connect(&config(user, user)).await.unwrap();
        src.list_folders().await.unwrap();
        let state = src.examine(folder).await.unwrap();
        let headers = if state.exists == 0 {
            vec![]
        } else {
            src.fetch_headers(1, state.uidnext.max(1)).await.unwrap()
        };
        src.logout().await;
        headers
    }

    pub async fn subjects(user: &str, folder: &str) -> Vec<String> {
        server_headers(user, folder)
            .await
            .into_iter()
            .filter_map(|h| h.subject)
            .collect()
    }

    pub fn draft_row(db: &Db, id: i64) -> drafts::Draft {
        db.read(|c| drafts::get(c, id)).unwrap()
    }
}

use mailbrain_core::actions::service::{ActionRefusal, SendRequest};

#[tokio::test]
#[ignore]
async fn e2e_create_draft_lands_in_drafts() {
    let f = write::setup().await;
    f.sign();
    let o = f
        .svc
        .create_draft(
            f.mail(&["someone@example.org"], "Entwurf Ä"),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    let id = o.result["draft_id"].as_i64().expect("draft id");

    let headers = write::server_headers(&f.user, "Drafts").await;
    assert_eq!(headers.len(), 1, "{headers:?}");
    assert_eq!(headers[0].subject.as_deref(), Some("Entwurf Ä"));
    assert!(
        headers[0].flags.iter().any(|x| x == "\\Draft"),
        "{headers:?}"
    );
    assert!(
        !headers[0].flags.iter().any(|x| x == "\\Seen"),
        "{headers:?}"
    );

    let d = write::draft_row(&f.db, id);
    assert_eq!(d.folder_id, Some(f.folder_id("Drafts")));
    assert_eq!(d.uid, Some(headers[0].uid));
    assert_eq!(
        Some(d.message_id_header.as_str()),
        headers[0].message_id.as_deref()
    );
    // Nothing was sent.
    assert!(write::subjects(&f.user, "Sent").await.is_empty());
}

#[tokio::test]
#[ignore]
async fn e2e_agent_keyword_never_costs_the_draft() {
    let f = write::setup().await;
    f.sign();
    f.db.write(|c| accounts::set_agent_keyword(c, f.acc, Some("MailbrainAgent")))
        .unwrap();
    let o = f
        .svc
        .create_draft(
            f.mail(&["someone@example.org"], "Entwurf mit Schlagwort"),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    let headers = write::server_headers(&f.user, "Drafts").await;
    assert_eq!(headers.len(), 1, "{headers:?}");
    let flags = &headers[0].flags;
    assert!(flags.iter().any(|x| x == "\\Draft"), "{headers:?}");
    assert!(!flags.iter().any(|x| x == "\\Seen"), "{headers:?}");
    match o.result["agent_keyword"].as_str() {
        Some("set") => assert!(flags.iter().any(|x| x == "MailbrainAgent"), "{headers:?}"),
        Some("failed") => assert!(!flags.iter().any(|x| x == "MailbrainAgent"), "{headers:?}"),
        other => panic!("agent_keyword: {other:?}"),
    }
}

#[tokio::test]
#[ignore]
async fn e2e_send_to_allowed_recipient_delivers_and_files_sent_copy() {
    let f = write::setup().await;
    f.sign();
    let rcpt = unique_address();
    deliver(&rcpt, &mail_plain(&rcpt)).await; // the recipient mailbox must exist
    f.allow(&rcpt);

    let o = f
        .svc
        .send(
            SendRequest::New(f.mail(&[&rcpt], "Rechnung März")),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], true, "{:?}", o.result);
    assert_eq!(
        result_json(&o.result)["sent_copy"],
        "saved",
        "{:?}",
        o.result
    );

    // Delivered: the recipient has the original plus the new mail.
    let inbox = write::server_headers(&rcpt, "INBOX").await;
    let got = inbox
        .iter()
        .find(|h| h.subject.as_deref() == Some("Rechnung März"))
        .unwrap_or_else(|| panic!("not delivered: {inbox:?}"));
    assert_eq!(got.from.as_ref().unwrap().addr, f.user);
    // The Sent copy carries the same Message-ID.
    let sent = write::server_headers(&f.user, "Sent").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].message_id, got.message_id);
    // No stray draft.
    assert!(write::subjects(&f.user, "Drafts").await.is_empty());
}

#[tokio::test]
#[ignore]
async fn e2e_send_to_disallowed_recipient_saves_draft_only() {
    let f = write::setup().await;
    let allowed = unique_address();
    let stranger = unique_address();
    deliver(&stranger, &mail_plain(&stranger)).await;
    f.allow(&allowed);

    let o = f
        .svc
        .send(
            SendRequest::New(f.mail(&[&allowed, &stranger], "Vertraulich")),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    assert_ne!(result_json(&o.result)["sent"], true, "{:?}", o.result);

    // Nothing reached the stranger; the mail is a draft; nothing in Sent.
    let theirs = write::subjects(&stranger, "INBOX").await;
    assert!(!theirs.contains(&"Vertraulich".to_string()), "{theirs:?}");
    assert_eq!(write::subjects(&f.user, "Drafts").await, ["Vertraulich"]);
    assert!(write::subjects(&f.user, "Sent").await.is_empty());
    let n: i64 =
        f.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM drafts", [], |r| r.get(0))?))
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
#[ignore]
async fn e2e_send_saved_draft_removes_it_from_drafts() {
    let f = write::setup().await;
    let rcpt = unique_address();
    deliver(&rcpt, &mail_plain(&rcpt)).await;
    f.allow(&rcpt);
    let o = f
        .svc
        .create_draft(f.mail(&[&rcpt], "Aus Entwurf"), &Grants::Unrestricted)
        .await
        .unwrap();
    let id = o.result["draft_id"].as_i64().unwrap();
    assert_eq!(write::subjects(&f.user, "Drafts").await, ["Aus Entwurf"]);

    let o = f
        .svc
        .send(SendRequest::DraftId(id), &Grants::Unrestricted)
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], true, "{:?}", o.result);
    assert!(write::subjects(&f.user, "Drafts").await.is_empty());
    assert_eq!(write::subjects(&f.user, "Sent").await, ["Aus Entwurf"]);
    assert!(write::subjects(&rcpt, "INBOX")
        .await
        .contains(&"Aus Entwurf".to_string()));
}

#[tokio::test]
#[ignore]
async fn e2e_agent_level_below_needed_changes_nothing() {
    let f = write::setup().await;
    let grants = Grants::Client {
        client_id: 1,
        levels: [(f.acc, 2)].into(),
    };
    let r = f.svc.archive(f.inbox_message(), None, &grants).await;
    assert!(
        matches!(r, Err(ActionRefusal::Permission { needed: 3, have: 2 })),
        "{r:?}"
    );
    assert_eq!(write::subjects(&f.user, "Archive").await.len(), 0);
    assert_eq!(write::subjects(&f.user, "INBOX").await.len(), 1);
}

#[tokio::test]
#[ignore]
async fn e2e_move_archive_trash_and_undo() {
    let f = write::setup().await;
    let msg = f.inbox_message();
    let subject = "Grüße aus Köln";

    // Archive, then undo.
    let o = f
        .svc
        .archive(msg, None, &Grants::Unrestricted)
        .await
        .unwrap();
    assert_eq!(write::subjects(&f.user, "INBOX").await.len(), 0);
    assert_eq!(write::subjects(&f.user, "Archive").await, [subject]);
    let locs = f.locations(msg);
    assert_eq!(locs.len(), 1, "{locs:?}");
    assert_eq!(locs[0].0, "Archive");
    let id = f.log("archive_email", &o);
    f.svc.undo(id, write::now_secs()).await.unwrap();
    assert_eq!(write::subjects(&f.user, "INBOX").await, [subject]);
    assert_eq!(write::subjects(&f.user, "Archive").await.len(), 0);
    assert_eq!(f.locations(msg)[0].0, "INBOX");

    // Trash, then undo.
    let o = f.svc.trash(msg, None, &Grants::Unrestricted).await.unwrap();
    assert_eq!(write::subjects(&f.user, "Trash").await, [subject]);
    assert_eq!(write::subjects(&f.user, "INBOX").await.len(), 0);
    let id = f.log("delete_email", &o);
    f.svc.undo(id, write::now_secs()).await.unwrap();
    assert_eq!(write::subjects(&f.user, "INBOX").await, [subject]);
    assert_eq!(write::subjects(&f.user, "Trash").await.len(), 0);

    // Move to a folder by id, then undo.
    let target = f.folder_id("Sent");
    let o = f
        .svc
        .move_to(msg, None, target, &Grants::Unrestricted)
        .await
        .unwrap();
    assert_eq!(write::subjects(&f.user, "Sent").await, [subject]);
    let id = f.log("move_email", &o);
    f.svc.undo(id, write::now_secs()).await.unwrap();
    assert_eq!(write::subjects(&f.user, "INBOX").await, [subject]);
    assert_eq!(write::subjects(&f.user, "Sent").await.len(), 0);
}

#[tokio::test]
#[ignore]
async fn e2e_undo_after_mail_moved_again_is_refused() {
    let f = write::setup().await;
    let msg = f.inbox_message();
    let o = f
        .svc
        .archive(msg, None, &Grants::Unrestricted)
        .await
        .unwrap();
    let id = f.log("archive_email", &o);
    // Someone else (here: us) moves it on.
    let trash = f.folder_id("Trash");
    f.svc
        .move_to(msg, None, trash, &Grants::Unrestricted)
        .await
        .unwrap();
    let r = f.svc.undo(id, write::now_secs()).await;
    assert!(r.is_err(), "{r:?}");
    assert_eq!(write::subjects(&f.user, "Trash").await.len(), 1);
    assert_eq!(write::subjects(&f.user, "INBOX").await.len(), 0);
}

#[tokio::test]
#[ignore]
async fn e2e_flags_and_undo() {
    let f = write::setup().await;
    let msg = f.inbox_message();
    let has = |flags: &[String], n: &str| flags.iter().any(|x| x == n);

    let o = f
        .svc
        .set_flags(msg, Some(true), Some(true), &Grants::Unrestricted)
        .await
        .unwrap();
    let server = write::server_headers(&f.user, "INBOX").await;
    assert!(
        has(&server[0].flags, "\\Seen") && has(&server[0].flags, "\\Flagged"),
        "{server:?}"
    );
    let locs = f.locations(msg);
    assert!(
        has(&locs[0].2, "\\Seen") && has(&locs[0].2, "\\Flagged"),
        "{locs:?}"
    );

    let id = f.log("set_flags", &o);
    f.svc.undo(id, write::now_secs()).await.unwrap();
    let server = write::server_headers(&f.user, "INBOX").await;
    assert!(
        !has(&server[0].flags, "\\Seen") && !has(&server[0].flags, "\\Flagged"),
        "{server:?}"
    );
    let locs = f.locations(msg);
    assert!(
        !has(&locs[0].2, "\\Seen") && !has(&locs[0].2, "\\Flagged"),
        "{locs:?}"
    );
}

#[tokio::test]
#[ignore]
async fn e2e_trash_survives_a_sync_and_undo_still_works() {
    let f = write::setup().await;
    let msg = f.inbox_message();
    let o = f.svc.trash(msg, None, &Grants::Unrestricted).await.unwrap();
    let id = f.log("delete_email", &o);

    // A sync in between: the trash folder is examined but its mails are not stored.
    let src = ImapSource::connect(&config(&f.user, &f.user))
        .await
        .unwrap();
    let mut e = SyncEngine::new(f.db.clone(), src, f.acc);
    cycle(&mut e).await;
    let trash = f.folder_id("Trash");
    let row =
        f.db.read(|c| mailbrain_core::db::folders::get(c, trash))
            .unwrap()
            .unwrap();
    assert!(row.uidvalidity.is_some());
    assert_eq!(row.total, 1);
    let locations: i64 =
        f.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM message_locations", [], |r| r.get(0))?))
            .unwrap();
    assert_eq!(locations, 0);

    f.svc.undo(id, write::now_secs()).await.unwrap();
    assert_eq!(write::subjects(&f.user, "INBOX").await, ["Grüße aus Köln"]);
    assert_eq!(write::subjects(&f.user, "Trash").await.len(), 0);
}

/// Raw bytes of every mail in `folder` (plain async-imap session, BODY.PEEK[]).
async fn raw_messages(user: &str, folder: &str) -> Vec<Vec<u8>> {
    use futures_util::TryStreamExt;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", imap_port()))
        .await
        .unwrap();
    let mut client = async_imap::Client::new(tcp);
    client.read_response().await.unwrap();
    let mut session = client.login(user, user).await.map_err(|(e, _)| e).unwrap();
    session.select(folder).await.unwrap();
    let fetched: Vec<_> = session
        .fetch("1:*", "BODY.PEEK[]")
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let raws = fetched
        .iter()
        .filter_map(|f| f.body().map(<[u8]>::to_vec))
        .collect();
    session.logout().await.unwrap();
    raws
}

const TEST_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 255, 254, 13, 10, 1,
];

fn assert_inline_logo(raw: &[u8]) {
    let m = mail_parser::MessageParser::default().parse(raw).unwrap();
    assert!(
        m.body_html(0).unwrap().contains("cid:logo"),
        "html must reference the image"
    );
    let logo = m
        .attachments()
        .find(|p| p.content_id() == Some("<logo>") || p.content_id() == Some("logo"))
        .unwrap_or_else(|| panic!("no inline part: {}", String::from_utf8_lossy(raw)));
    assert_eq!(logo.contents(), TEST_PNG);
    assert!(logo.content_disposition().is_some_and(|d| d.is_inline()));
}

#[tokio::test]
#[ignore]
async fn e2e_signature_image_is_sent_inline_and_kept_in_drafts() {
    use mailbrain_core::db::signatures;

    let f = write::setup().await;
    let acc = f.acc;
    f.db.write(|c| {
        let s = signatures::create(
            c,
            acc,
            "Logo",
            "Viele Grüße\nTest",
            Some("<b>Test</b><br><img src=\"cid:logo\">"),
            1,
        )?;
        signatures::add_image(c, s, "logo", "image/png", TEST_PNG)
    })
    .unwrap();
    let rcpt = unique_address();
    deliver(&rcpt, &mail_plain(&rcpt)).await;
    f.allow(&rcpt);

    let o = f
        .svc
        .send(
            SendRequest::New(f.mail(&[&rcpt], "Mit Logo")),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], true, "{:?}", o.result);
    let got = raw_messages(&rcpt, "INBOX").await;
    assert_eq!(got.len(), 2, "original plus the new mail");
    assert_inline_logo(&got[1]);

    f.svc
        .create_draft(
            f.mail(&["someone@example.org"], "Entwurf mit Logo"),
            &Grants::Unrestricted,
        )
        .await
        .unwrap();
    let drafts = raw_messages(&f.user, "Drafts").await;
    assert_eq!(drafts.len(), 1);
    assert_inline_logo(&drafts[0]);
}

// ---------------------------------------------------------------------------------------------
// Stage 4: attachments end to end
// ---------------------------------------------------------------------------------------------

mod attachments_e2e {
    use std::io::{Cursor, Write};
    use std::sync::Arc;

    use mailbrain_core::actions::service::{ActionService, ImapActionConnector};
    use mailbrain_core::actions::smtp::LettreSender;
    use mailbrain_core::attachments::cache::AttachmentCache;
    use mailbrain_core::attachments::service::AttachmentService;
    use mailbrain_core::index::embed::{FakeProvider, SharedEmbedder};
    use mailbrain_core::index::service::{run_embed_stage, run_index_stage};
    use mailbrain_core::index::vectors::MemoryStore;
    use mailbrain_core::query::search::{search, SearchRequest};
    use mailbrain_core::secrets::{MemoryStore as Secrets, SecretStore};

    use super::*;

    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len() * 4 / 3 + data.len() / 57 + 8);
        let mut line = 0;
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
            line += 4;
            if line == 76 {
                out.push('\n');
                line = 0;
            }
        }
        out.push('\n');
        out
    }

    fn pdf(text: &str) -> Vec<u8> {
        let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn docx() -> Vec<u8> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Vertragsentwurf Hallo Welt</w:t></w:r></w:p></w:body></w:document>"#;
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("word/document.xml", opts).unwrap();
        zw.write_all(xml.as_bytes()).unwrap();
        zw.finish().unwrap().into_inner()
    }

    /// About 5 MB of text lines; the last line carries a unique word.
    fn big_text() -> Vec<u8> {
        let mut s = String::new();
        while s.len() < 5 * 1024 * 1024 {
            s.push_str("Lorem ipsum dolor sit amet, consectetur adipiscing elit.\r\n");
        }
        s.push_str("Schlusswort\r\n");
        s.into_bytes()
    }

    fn mail(to: &str, files: &[(&str, &str, &[u8])]) -> String {
        let mut m = format!(
            "From: bob@example.org\nTo: {to}\nSubject: Unterlagen\n\
             Date: Wed, 05 Mar 2025 10:00:00 +0000\nMessage-ID: <att-{to}>\n\
             MIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"bx\"\n\n\
             --bx\nContent-Type: text/plain; charset=utf-8\n\nAnbei die Unterlagen.\n"
        );
        for (name, mime, data) in files {
            m.push_str(&format!(
                "--bx\nContent-Type: {mime}; name=\"{name}\"\n\
                 Content-Transfer-Encoding: base64\n\
                 Content-Disposition: attachment; filename=\"{name}\"\n\n{}",
                b64(data)
            ));
        }
        m.push_str("--bx--\n");
        m
    }

    /// Moves every message of INBOX to `target` with a plain IMAP session, bypassing the app.
    async fn move_all(user: &str, target: &str) {
        use futures_util::TryStreamExt;
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", imap_port()))
            .await
            .unwrap();
        let mut client = async_imap::Client::new(tcp);
        client.read_response().await.unwrap();
        let mut s = client.login(user, user).await.map_err(|(e, _)| e).unwrap();
        s.select("INBOX").await.unwrap();
        s.copy("1:*", target).await.unwrap();
        let _: Vec<_> = s
            .store("1:*", "+FLAGS (\\Deleted)")
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let _: Vec<_> = s.expunge().await.unwrap().try_collect().await.unwrap();
        s.logout().await.unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn e2e_attachments_extract_search_get_text_and_save() {
        require_server();
        let user = unique_address();
        let pdf_bytes = pdf("Rechnung 4711");
        let png = [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 255, 254, 13, 10, 1,
        ];
        let big = big_text();
        deliver(
            &user,
            &mail(
                &user,
                &[
                    ("Beleg.pdf", "application/pdf", &pdf_bytes),
                    (
                        "Vertrag.docx",
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                        &docx(),
                    ),
                    ("logo.png", "image/png", &png),
                    ("gross.txt", "text/plain", &big),
                ],
            ),
        )
        .await;
        create_folder(&user, "Moved").await;

        let db = Db::open_in_memory().unwrap();
        let src = ImapSource::connect(&config(&user, &user)).await.unwrap();
        let mut e = engine(&db, src, &user);
        let acc: i64 = db
            .read(|c| Ok(c.query_row("SELECT id FROM accounts", [], |r| r.get(0))?))
            .unwrap();
        let report = cycle(&mut e).await;
        assert_eq!(report.attachment_failures, 0);
        assert_eq!(
            report.attachments_extracted, 3,
            "pdf, docx, txt: {report:?}"
        );

        let status = |name: &str| -> (i64, String) {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT id, status FROM attachments WHERE filename = ?1",
                    [name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap()
        };
        assert_eq!(status("Beleg.pdf").1, "done");
        assert_eq!(status("Vertrag.docx").1, "done");
        assert_eq!(status("gross.txt").1, "done");
        assert_eq!(status("logo.png").1, "skipped_type");

        // Index and embed stages with the fake embedder.
        while run_index_stage(&db, 0).unwrap() > 0 {}
        let embedder = SharedEmbedder::new(Arc::new(FakeProvider::new("fake-model")));
        let store = Arc::new(MemoryStore::default());
        run_embed_stage(&db, &embedder, store.as_ref(), 1000)
            .await
            .unwrap();

        let hits = search(
            &db,
            &embedder,
            store.as_ref(),
            SearchRequest {
                query: "4711".into(),
                has_attachment: Some(true),
                ..SearchRequest::default()
            },
        )
        .await
        .unwrap()
        .hits;
        assert_eq!(hits.len(), 1, "{hits:?}");
        let a = hits[0].attachment.as_ref().expect("hit comes from the pdf");
        assert_eq!(a.filename.as_deref(), Some("Beleg.pdf"));
        assert!(hits[0].snippet.contains("4711"), "{:?}", hits[0].snippet);

        // Services with the real IMAP connector, a temp cache and a temp save dir.
        let secrets = Arc::new(Secrets::default());
        secrets.set_password(acc, &user).unwrap();
        db.write(|c| accounts::set_permission_level(c, acc, 2))
            .unwrap();
        let actions = Arc::new(ActionService::new(
            db.clone(),
            secrets,
            Arc::new(ImapActionConnector),
            Arc::new(LettreSender),
            Arc::new(|_| {}),
        ));
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(
            tmp.path().join("attachment-cache"),
            Arc::new(|| 500_000_000),
        );
        let save_dir = tmp.path().join("Downloads").join("Mailbrain");
        let sd = save_dir.clone();
        let svc = AttachmentService::new(db.clone(), actions, cache, Arc::new(move || sd.clone()));

        let docx_id = status("Vertrag.docx").0;
        let t = svc
            .get_text(docx_id, 0, 10_000, &Grants::Unrestricted)
            .await
            .unwrap();
        assert!(t.text.unwrap().contains("Vertragsentwurf Hallo Welt"));

        // The 5 MB file went through a real IMAP literal and was stored (capped at 1 MiB).
        let big_id = status("gross.txt").0;
        let t = svc
            .get_text(big_id, 0, 100, &Grants::Unrestricted)
            .await
            .unwrap();
        assert!(t.total_chars >= 1_000_000, "{}", t.total_chars);

        let pdf_id = status("Beleg.pdf").0;
        let p = svc.save(pdf_id, &Grants::Unrestricted).await.unwrap().path;
        assert!(
            p.starts_with(std::path::absolute(&save_dir).unwrap()),
            "{p:?}"
        );
        assert_eq!(std::fs::read(&p).unwrap(), pdf_bytes);

        // The mail moves on the server without a sync cycle: found again via Message-ID.
        move_all(&user, "Moved").await;
        let png_id = status("logo.png").0;
        let p2 = svc.save(png_id, &Grants::Unrestricted).await.unwrap().path;
        assert_eq!(std::fs::read(&p2).unwrap(), png);
        // The pdf is cached by now and saves again under a new name, never overwriting.
        let p3 = svc.save(pdf_id, &Grants::Unrestricted).await.unwrap().path;
        assert_ne!(p3, p);
        assert_eq!(std::fs::read(&p3).unwrap(), pdf_bytes);
    }
}

// ---------------------------------------------------------------------------------------------
// Stage 5: forwarding and the processed status end to end
// ---------------------------------------------------------------------------------------------

mod automation_e2e {
    use std::sync::{Arc, Weak};

    use mailbrain_core::actions::service::{
        ActionService, AttachmentSource, ForwardRequest, ImapActionConnector, SendRequest,
        SignatureChoice,
    };
    use mailbrain_core::actions::smtp::LettreSender;
    use mailbrain_core::actions::testing::result_json;
    use mailbrain_core::attachments::cache::AttachmentCache;
    use mailbrain_core::attachments::service::AttachmentService;
    use mailbrain_core::db::accounts::{SmtpSecurity, SmtpSettings};
    use mailbrain_core::db::recipients;
    use mailbrain_core::query::read::{list_emails, ListRequest};
    use mailbrain_core::secrets::{MemoryStore, SecretStore};

    use super::*;

    /// The decoded bytes of the PDF in `mail_pdf` (`JVBERi0xLjQKJSVFT0YK`).
    const PDF_BYTES: &[u8] = b"%PDF-1.4\n%%EOF\n";

    /// Flags of every mail in `folder` via a plain `UID FETCH 1:* FLAGS`.
    async fn server_flags(user: &str, folder: &str) -> Vec<Vec<String>> {
        use futures_util::TryStreamExt;
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", imap_port()))
            .await
            .unwrap();
        let mut client = async_imap::Client::new(tcp);
        client.read_response().await.unwrap();
        let mut s = client.login(user, user).await.map_err(|(e, _)| e).unwrap();
        s.select(folder).await.unwrap();
        let fetched: Vec<_> = s
            .uid_fetch("1:*", "FLAGS")
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let flags = fetched
            .iter()
            .map(|f| f.flags().map(|x| format!("{x:?}")).collect())
            .collect();
        s.logout().await.unwrap();
        flags
    }

    fn assert_has_pdf(raw: &[u8]) {
        let m = mail_parser::MessageParser::default().parse(raw).unwrap();
        let pdf = m
            .attachments()
            .find(|p| p.attachment_name() == Some("rechnung.pdf"))
            .unwrap_or_else(|| panic!("no pdf: {}", String::from_utf8_lossy(raw)));
        assert_eq!(pdf.contents(), PDF_BYTES);
    }

    fn unprocessed(db: &Db) -> usize {
        db.read(|c| {
            list_emails(
                c,
                &ListRequest {
                    unprocessed_only: true,
                    ..ListRequest::default()
                },
            )
        })
        .unwrap()
        .items
        .len()
    }

    #[tokio::test]
    #[ignore]
    async fn e2e_forward_draft_fallback_and_processed_status() {
        require_server();
        let user = unique_address();
        deliver(&user, &mail_pdf(&user)).await;
        for name in ["Drafts", "Sent", "Trash", "Archive"] {
            create_folder(&user, name).await;
        }
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .write(|c| {
                let id = accounts::insert(
                    c,
                    &NewAccount {
                        address: user.clone(),
                        imap_host: "127.0.0.1".into(),
                        imap_port: imap_port(),
                        imap_security: ImapSecurity::Plain,
                        username: user.clone(),
                        smtp: Some(SmtpSettings {
                            host: "127.0.0.1".into(),
                            port: smtp_port(),
                            security: SmtpSecurity::Plain,
                        }),
                    },
                    1,
                )?;
                accounts::set_permission_level(c, id, 3)?;
                accounts::set_processed_keyword(c, id, true)?;
                // The forward header follows the UI language by default: pin it.
                mailbrain_core::db::settings::set_ui_language(
                    c,
                    mailbrain_core::i18n::UiLanguage::De,
                )?;
                Ok(id)
            })
            .unwrap();
        let src = ImapSource::connect(&config(&user, &user)).await.unwrap();
        let mut e = SyncEngine::new(db.clone(), src, acc);
        cycle(&mut e).await;
        let mid: i64 = db
            .read(|c| Ok(c.query_row("SELECT id FROM messages", [], |r| r.get(0))?))
            .unwrap();

        let secrets = Arc::new(MemoryStore::default());
        secrets.set_password(acc, &user).unwrap();
        let actions = Arc::new(ActionService::new(
            db.clone(),
            secrets,
            Arc::new(ImapActionConnector),
            Arc::new(LettreSender),
            Arc::new(|_| {}),
        ));
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(tmp.path().join("cache"), Arc::new(|| 500_000_000));
        let save_dir = tmp.path().join("save");
        let attachments = Arc::new(AttachmentService::new(
            db.clone(),
            actions.clone(),
            cache,
            Arc::new(move || save_dir.clone()),
        ));
        actions.set_attachment_source(Arc::downgrade(&attachments) as Weak<dyn AttachmentSource>);

        let allowed = unique_address();
        let stranger = unique_address();
        for a in [&allowed, &stranger] {
            deliver(a, &mail_plain(a)).await; // the mailbox must exist
        }
        db.write(|c| recipients::add(c, acc, &allowed, 1)).unwrap();

        let fwd = |to: &str| ForwardRequest {
            message_id: mid,
            to: vec![to.to_string()],
            cc: vec![],
            bcc: vec![],
            text: "Bitte prüfen".into(),
            signature: SignatureChoice::None,
            include_attachments: true,
            language: None,
        };

        // 2. Allowed recipient: delivered with the PDF, and a Sent copy.
        let o = actions
            .forward(fwd(&allowed), &Grants::Unrestricted)
            .await
            .unwrap();
        assert_eq!(result_json(&o.result)["sent"], true, "{:?}", o.result);
        assert_eq!(result_json(&o.result)["attachments"], 1, "{:?}", o.result);
        let got = raw_messages(&allowed, "INBOX").await;
        assert_eq!(got.len(), 2, "original plus the forward");
        assert_has_pdf(&got[1]);
        let parsed = mail_parser::MessageParser::default()
            .parse(&got[1])
            .unwrap();
        assert_eq!(parsed.subject(), Some("WG: Rechnung"));
        let sent = raw_messages(&user, "Sent").await;
        assert_eq!(sent.len(), 1);
        assert_has_pdf(&sent[0]);

        // 3. Disallowed recipient: only a draft (with the PDF).
        let o = actions
            .forward(fwd(&stranger), &Grants::Unrestricted)
            .await
            .unwrap();
        assert_ne!(result_json(&o.result)["sent"], true, "{:?}", o.result);
        let draft_id = result_json(&o.result)["draft_id"]
            .as_i64()
            .expect("draft id");
        assert_eq!(
            raw_messages(&stranger, "INBOX").await.len(),
            1,
            "nothing reached the stranger"
        );
        let drafts = raw_messages(&user, "Drafts").await;
        assert_eq!(drafts.len(), 1);
        assert_has_pdf(&drafts[0]);
        let (of, with): (Option<i64>, bool) = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT forward_of, forward_attachments FROM drafts WHERE id = ?1",
                    [draft_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!((of, with), (Some(mid), true));

        // The user allows the recipient; sending the draft delivers it with the PDF.
        db.write(|c| recipients::add(c, acc, &stranger, 1)).unwrap();
        let o = actions
            .send(SendRequest::DraftId(draft_id), &Grants::Unrestricted)
            .await
            .unwrap();
        assert_eq!(result_json(&o.result)["sent"], true, "{:?}", o.result);
        let got = raw_messages(&stranger, "INBOX").await;
        assert_eq!(got.len(), 2, "original plus the sent draft");
        assert_has_pdf(&got[1]);
        assert!(raw_messages(&user, "Drafts").await.is_empty());

        // 4. Processed mark with the server keyword.
        assert_eq!(unprocessed(&db), 1);
        let o = actions
            .mark_processed(
                mid,
                Some("weitergeleitet".into()),
                true,
                "agent",
                &Grants::Unrestricted,
            )
            .await
            .unwrap();
        let kw = result_json(&o.result)["server_keyword"]
            .as_str()
            .unwrap()
            .to_string();
        println!("server_keyword = {kw}");
        if kw == "set" {
            let flags = server_flags(&user, "INBOX").await;
            assert!(
                flags
                    .iter()
                    .any(|f| f.iter().any(|x| x.contains("Bearbeitet"))),
                "{flags:?}"
            );
        } else {
            assert_eq!(kw, "failed", "{:?}", o.result);
        }

        // 5. The local mark keeps the mail out of the unprocessed list.
        assert_eq!(unprocessed(&db), 0);
        let all = db
            .read(|c| list_emails(c, &ListRequest::default()))
            .unwrap();
        assert!(all.items.iter().any(|i| i.message_id == mid && i.processed));
    }
}
