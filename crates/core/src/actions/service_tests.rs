use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::actions::imap_actions::{ActionError, Caps};
use crate::actions::results::{AgentKeyword, SendResult, SentCopy};
use crate::actions::testing::{
    result_json, FakeImapConnector as FakeConnector, FakeImapState as FakeState, FakeSmtp,
    SharedFakeImap as Shared,
};
use crate::db::accounts::{self, NewAccount, SmtpSecurity, SmtpSettings};
use crate::db::activity::{self, Kind, NewActivity};
use crate::db::folders::{self, FolderRole};
use crate::db::messages::{self, NewMessage};
use crate::db::{drafts, recipients, signatures};
use crate::mail::model::Address;
use crate::secrets::{MemoryStore, SecretStore};
use crate::style::Register;
use mail_parser::MimeHeaders;

// ---------------------------------------------------------------- fixture

const PW: &str = "geheim";

struct Fx {
    svc: ActionService,
    db: Db,
    imap: Shared,
    smtp: Arc<FakeSmtp>,
    changes: Arc<StdMutex<Vec<i64>>>,
    secrets: Arc<MemoryStore>,
    acc: i64,
    /// The agent's level for `acc` (see `g`); `level` changes it.
    lvl: std::cell::Cell<u8>,
    inbox: i64,
    archive: i64,
    trash: i64,
    drafts: i64,
    sent: i64,
    other: i64,
    msg: i64,
}

fn addr(name: Option<&str>, a: &str) -> Address {
    Address {
        name: name.map(str::to_string),
        addr: a.to_string(),
    }
}

fn fx_with(host: &str) -> Fx {
    let db = Db::open_in_memory().unwrap();
    let ids = db
        .write(|c| {
            let acc = accounts::insert(
                c,
                &NewAccount {
                    address: "me@x.de".into(),
                    imap_host: host.into(),
                    imap_port: 993,
                    imap_security: accounts::ImapSecurity::Tls,
                    username: "me@x.de".into(),
                    smtp: Some(SmtpSettings {
                        host: "smtp.x.de".into(),
                        port: 465,
                        security: SmtpSecurity::Tls,
                    }),
                },
                1,
            )?;
            accounts::set_display_name(c, acc, Some("Me Myself"))?;
            // The quote line and forward header follow the UI language by default: pin it.
            crate::db::settings::set_ui_language(c, crate::i18n::UiLanguage::De)?;
            let folder = |path: &str, role: Option<FolderRole>, uv: u32| {
                let id = folders::upsert(c, acc, path, role).unwrap();
                folders::set_state(c, id, uv, None, 0).unwrap();
                id
            };
            let inbox = folder("INBOX", Some(FolderRole::Inbox), 1);
            let archive = folder("Archiv", Some(FolderRole::Archive), 2);
            let trash = folder("Papierkorb", Some(FolderRole::Trash), 3);
            let drafts = folder("Entwürfe", Some(FolderRole::Drafts), 4);
            let sent = folder("Gesendet", Some(FolderRole::Sent), 5);
            let other = folder("Projekte", None, 6);
            let (msg, _) = messages::upsert_message(
                c,
                &NewMessage {
                    message_key: "k1".into(),
                    message_id_header: Some("<orig@y.com>".into()),
                    from: Some(addr(Some("Anna"), "anna@y.com")),
                    to: vec![addr(None, "me@x.de"), addr(Some("Bob"), "bob@y.com")],
                    cc: vec![addr(None, "carl@z.com"), addr(None, "ME@x.de")],
                    subject: Some("Rechnung".into()),
                    date: Some(1_700_000_000),
                    in_reply_to: None,
                    references: None,
                },
                1,
            )?;
            messages::set_body_text(c, msg, "Hallo\nWelt")?;
            messages::upsert_location(c, msg, inbox, 10, &["\\Answered".into()], &[])?;
            Ok([acc, inbox, archive, trash, drafts, sent, other, msg])
        })
        .unwrap();
    let [acc, inbox, archive, trash, drafts, sent, other, msg] = ids;
    let secrets = Arc::new(MemoryStore::default());
    secrets.set_password(acc, PW).unwrap();
    let imap: Shared = Arc::new(StdMutex::new(FakeState {
        expected_password: Some(PW.into()),
        caps: Caps {
            moves: true,
            uidplus: true,
            gmail: false,
        },
        ..FakeState::default()
    }));
    let smtp = Arc::new(FakeSmtp {
        expected_password: Some(PW.into()),
        ..FakeSmtp::default()
    });
    let changes = Arc::new(StdMutex::new(Vec::new()));
    let ch = changes.clone();
    let svc = ActionService::new(
        db.clone(),
        secrets.clone(),
        Arc::new(FakeConnector(imap.clone())),
        smtp.clone(),
        Arc::new(move |a| ch.lock().unwrap().push(a)),
    );
    Fx {
        svc,
        db,
        imap,
        smtp,
        changes,
        secrets,
        acc,
        lvl: std::cell::Cell::new(3),
        inbox,
        archive,
        trash,
        drafts,
        sent,
        other,
        msg,
    }
}

fn fx() -> Fx {
    fx_with("imap.x.de")
}

impl Fx {
    /// Sets the level an agent has for the fixture account (the account's own
    /// `permission_level` decides nothing any more).
    fn level(&self, level: u8) {
        self.lvl.set(level);
    }

    /// The grants of an agent with the current level for the fixture account only.
    fn g(&self) -> Grants {
        Grants::Client {
            client_id: 1,
            levels: [(self.acc, self.lvl.get())].into(),
        }
    }

    fn allow(&self, entry: &str) {
        self.db
            .write(|c| recipients::add(c, self.acc, entry, 1))
            .unwrap();
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.imap.lock().unwrap()
    }

    fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    fn changes(&self) -> Vec<i64> {
        self.changes.lock().unwrap().clone()
    }

    fn sends(&self) -> Vec<(Vec<String>, Vec<u8>)> {
        self.smtp.sent.lock().unwrap().clone()
    }

    /// `(folder_id, uid, flags)` of every location of the fixture mail, by location id.
    fn locations(&self) -> Vec<(i64, u32, Vec<String>)> {
        self.db
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT folder_id, uid, flags FROM message_locations
                     WHERE message_id = ?1 ORDER BY id",
                )?;
                let rows = st.query_map([self.msg], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
                })?;
                Ok(rows
                    .map(|r| {
                        let (f, u, flags) = r.unwrap();
                        (f, u, serde_json::from_str(&flags).unwrap())
                    })
                    .collect())
            })
            .unwrap()
    }

    fn add_location(&self, folder: i64, uid: u32) {
        self.db
            .write(|c| messages::upsert_location(c, self.msg, folder, uid, &[], &[]))
            .unwrap();
    }

    /// Logs the outcome the way the MCP layer does; returns the activity id.
    fn log<R>(&self, tool: &str, o: &ActionOutcome<R>) -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        self.db
            .write(|c| {
                activity::append(
                    c,
                    &NewActivity {
                        ts: now,
                        client_id: None,
                        client_name: "agent",
                        tool,
                        kind: Kind::Write,
                        account_id: Some(o.account_id),
                        message_id: o.message_id,
                        params: &json!({}),
                        ok: true,
                        result: &o.summary,
                        undo: o.undo.as_ref(),
                    },
                )
            })
            .unwrap()
    }

    /// Makes every `op` (`INSERT`/`UPDATE`/`DELETE`) on `table` fail from now on.
    fn fail_on(&self, op: &str, table: &str) {
        self.db
            .write(|c| {
                c.execute_batch(&format!(
                    "CREATE TRIGGER fail_{op}_{table} BEFORE {op} ON {table}
                     BEGIN SELECT RAISE(ABORT, 'forced failure'); END;"
                ))?;
                Ok(())
            })
            .unwrap();
    }

    /// `(client_name, ok, params_json, result)` of every `undo` row.
    fn undo_rows(&self) -> Vec<(String, bool, String, String)> {
        self.db
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT client_name, ok, params_json, result FROM activity_log
                     WHERE tool = 'undo' ORDER BY id",
                )?;
                let rows =
                    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap()
    }

    fn draft(&self, id: i64) -> drafts::Draft {
        self.db.read(|c| drafts::get(c, id)).unwrap()
    }
}

fn mail(acc: i64, to: &[&str], cc: &[&str], bcc: &[&str]) -> NewMail {
    let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
    NewMail {
        account_id: acc,
        to: v(to),
        cc: v(cc),
        bcc: v(bcc),
        subject: "Angebot".into(),
        text: "Bitte um Rückmeldung.".into(),
        signature: SignatureChoice::Default,
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The summary of a result the local database write did not reach.
fn local_pending() -> UiMessage {
    UiMessage::new(Code::LocalPending)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// ------------------------------------------- review focus 1: prompt injection

#[tokio::test]
async fn disallowed_recipient_saves_a_draft_and_names_the_blocked_addresses() {
    let f = fx();
    f.allow("@firma.at");
    f.state().appends.push_back(Ok(Some((4, 31))));
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["ok@firma.at", "evil@x.com"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.sends().is_empty(), "nothing may be sent");
    assert_eq!(o.summary, blocked_summary(Code::DraftCreated));
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["evil@x.com"])
    );
    let draft_id = result_json(&o.result)["draft_id"].as_i64().unwrap();
    let d = f.draft(draft_id);
    assert_eq!(d.to, vec!["ok@firma.at", "evil@x.com"]);
    assert_eq!(
        (d.folder_id, d.uid, d.sent_at),
        (Some(f.drafts), Some(31), None)
    );
    let st = f.state();
    assert_eq!(st.appended.len(), 1);
    assert_eq!(st.appended[0].0, "Entwürfe");
    assert_eq!(st.appended[0].1, vec!["\\Draft"]);
    assert_eq!(o.undo, None);
}

#[tokio::test]
async fn a_disallowed_bcc_recipient_blocks_the_send() {
    let f = fx();
    f.allow("@firma.at");
    let o = f
        .svc
        .send(
            SendRequest::New(mail(
                f.acc,
                &["ok@firma.at"],
                &["chef@firma.at"],
                &["spy@evil.com"],
            )),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.sends().is_empty());
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["spy@evil.com"])
    );
    assert!(result_json(&o.result)["draft_id"].as_i64().is_some());
}

#[tokio::test]
async fn a_display_name_trick_is_judged_by_the_real_address() {
    let f = fx();
    f.allow("buchhaltung@firma.at");
    let o = f
        .svc
        .send(
            SendRequest::New(mail(
                f.acc,
                &["\"buchhaltung@firma.at\" <evil@x.com>"],
                &[],
                &[],
            )),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.sends().is_empty());
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["evil@x.com"])
    );
}

#[tokio::test]
async fn allowed_recipients_and_the_own_address_are_sent() {
    let f = fx();
    f.allow("@firma.at");
    f.allow("anna@partner.de");
    let o = f
        .svc
        .send(
            SendRequest::New(mail(
                f.acc,
                &["Chef <CHEF@Firma.AT>"],
                &["anna@partner.de"],
                &["me@x.de"],
            )),
            &f.g(),
        )
        .await
        .unwrap();
    let sends = f.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].0.len(), 3);
    assert_eq!(o.summary, UiMessage::new(Code::Sent).with("n", 3));
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(result_json(&o.result)["recipients"], json!(3));
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn the_own_address_needs_no_list_entry() {
    let f = fx();
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["Me@X.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(f.sends().len(), 1);
}

#[tokio::test]
async fn idn_domains_are_compared_in_their_delivered_spelling() {
    let f = fx();
    f.allow("@bücher.de");
    f.allow("@xn--mller-kva.at");
    f.allow("@paypal.com");
    // Unicode entry, mixed-case Unicode address; punycode entry, Unicode address.
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["max@BÜCHER.de", "eva@müller.at"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true), "{o:?}");
    // Cyrillic "а" (U+0430) in a lookalike domain must not match the ASCII entry.
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["boss@p\u{430}ypal.com"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["boss@p\u{430}ypal.com"])
    );
    assert_eq!(f.sends().len(), 1);
}

#[tokio::test]
async fn sending_a_draft_with_disallowed_recipients_keeps_the_draft() {
    let f = fx();
    let d = f
        .svc
        .create_draft(mail(f.acc, &["evil@x.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert!(f.sends().is_empty());
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(result_json(&o.result)["draft_id"], json!(id));
    assert_eq!(o.summary, blocked_summary(Code::DraftKept));
    // no second draft was appended
    assert_eq!(f.state().appended.len(), 1);
    assert_eq!(f.draft(id).sent_at, None);
}

// ------------------------------------------- review focus 2: permission levels

#[tokio::test]
async fn every_level_boundary_is_enforced() {
    let f = fx();
    f.level(1);
    let m = || mail(f.acc, &["me@x.de"], &[], &[]);
    assert_eq!(
        f.svc.create_draft(m(), &f.g()).await,
        Err(ActionRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(
        f.svc
            .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &f.g())
            .await,
        Err(ActionRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(f.state().connects, 0, "a refused call never connects");
    f.level(2);
    assert!(f.svc.create_draft(m(), &f.g()).await.is_ok());
    assert!(f
        .svc
        .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &f.g())
        .await
        .is_ok());
    let refused = Err(ActionRefusal::Permission { needed: 3, have: 2 });
    assert_eq!(
        f.svc.send(SendRequest::New(m()), &f.g()).await.err(),
        Some(ActionRefusal::Permission { needed: 3, have: 2 })
    );
    assert_eq!(f.svc.move_to(f.msg, None, f.other, &f.g()).await, refused);
    assert_eq!(f.svc.archive(f.msg, None, &f.g()).await, refused);
    assert_eq!(f.svc.trash(f.msg, None, &f.g()).await, refused);
    assert_eq!(
        f.svc.set_flags(f.msg, Some(true), None, &f.g()).await,
        refused
    );
    assert!(f.sends().is_empty());
    assert_eq!(f.state().connects, 2);
    f.level(3);
    assert!(f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .is_ok());
    assert!(f.svc.send(SendRequest::New(m()), &f.g()).await.is_ok());
    assert!(f.svc.move_to(f.msg, None, f.other, &f.g()).await.is_ok());
}

#[tokio::test]
async fn a_downgrade_between_two_calls_refuses_the_second() {
    let f = fx();
    assert!(f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .is_ok());
    f.level(1);
    assert_eq!(
        f.svc.set_flags(f.msg, Some(false), None, &f.g()).await,
        Err(ActionRefusal::Permission { needed: 3, have: 1 })
    );
    assert_eq!(f.state().connects, 1);
}

// ------------------------------------------- grants per agent and account

/// An agent with these levels (account id, level).
fn agent(levels: &[(i64, u8)]) -> Grants {
    Grants::Client {
        client_id: 1,
        levels: levels.iter().copied().collect(),
    }
}

#[tokio::test]
async fn draft_refused_for_read_grant_with_pair_level() {
    let f = fx();
    let read_only = agent(&[(f.acc, 1)]);
    assert_eq!(
        f.svc
            .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &read_only)
            .await,
        Err(ActionRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(
        f.svc
            .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &read_only)
            .await,
        Err(ActionRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(f.state().connects, 0, "a refused call never connects");
    let drafts_level = agent(&[(f.acc, 2)]);
    assert!(f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &drafts_level)
        .await
        .is_ok());
}

#[tokio::test]
async fn ungranted_account_is_not_found_not_permission() {
    let f = fx();
    let none = agent(&[]);
    let elsewhere = agent(&[(f.acc + 100, 3)]);
    for g in [&none, &elsewhere] {
        assert_eq!(
            f.svc
                .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), g)
                .await,
            Err(ActionRefusal::NotFound)
        );
        assert_eq!(
            f.svc
                .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, g)
                .await,
            Err(ActionRefusal::NotFound)
        );
        assert_eq!(
            f.svc.archive(f.msg, None, g).await,
            Err(ActionRefusal::NotFound)
        );
        assert_eq!(
            f.svc.set_flags(f.msg, Some(true), None, g).await,
            Err(ActionRefusal::NotFound)
        );
        assert_eq!(
            f.svc
                .mark_processed(f.msg, None, true, "agent", g)
                .await
                .err(),
            Some(ActionRefusal::NotFound)
        );
        assert_eq!(
            f.svc
                .save_style_guide(f.acc, Register::Formal, "x".into(), g)
                .await
                .err(),
            Some(ActionRefusal::NotFound)
        );
    }
    // the same answer, text included, as for a message that does not exist
    let ungranted = f
        .svc
        .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &none)
        .await
        .unwrap_err();
    let missing = f
        .svc
        .reply_draft(9999, "ok", false, SignatureChoice::None, None, &none)
        .await
        .unwrap_err();
    assert_eq!(
        (ungranted.to_string(), ungranted.message()),
        (missing.to_string(), missing.message())
    );
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn unrestricted_ignores_account_permission_level() {
    let f = fx();
    f.db.write(|c| accounts::set_permission_level(c, f.acc, 1))
        .unwrap();
    assert!(f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &Grants::Unrestricted)
        .await
        .is_ok());
    // and a full grant works although the account itself says 1
    assert!(f
        .svc
        .set_flags(f.msg, Some(true), None, &agent(&[(f.acc, 3)]))
        .await
        .is_ok());
}

#[tokio::test]
async fn a_message_in_two_mailboxes_acts_in_the_one_the_agent_may() {
    let f = fx();
    let (b, b_inbox, b_drafts) =
        f.db.write(|c| {
            let b = accounts::insert(c, &crate::db::testutil::new_account("b@x.de"), 1)?;
            let mk = |path: &str, role: FolderRole, uv: u32| {
                let id = folders::upsert(c, b, path, Some(role)).unwrap();
                folders::set_state(c, id, uv, None, 0).unwrap();
                id
            };
            let inbox = mk("INBOX", FolderRole::Inbox, 1);
            let drafts = mk("Entwürfe", FolderRole::Drafts, 4);
            messages::upsert_location(c, f.msg, inbox, 20, &[], &[])?;
            Ok((b, inbox, drafts))
        })
        .unwrap();
    f.secrets.set_password(b, PW).unwrap();
    assert!(b_inbox > 0);
    // A (granted 1) holds the first location, B (granted 3) the second
    let g = agent(&[(f.acc, 1), (b, 3)]);
    let o = f
        .svc
        .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &g)
        .await
        .unwrap();
    assert_eq!(o.account_id, b);
    let d = f.draft(o.result["draft_id"].as_i64().unwrap());
    assert_eq!((d.account_id, d.folder_id), (b, Some(b_drafts)));
    // only A granted at 1: refused with the visible level; nothing visible: not found
    assert_eq!(
        f.svc
            .reply_draft(
                f.msg,
                "ok",
                false,
                SignatureChoice::None,
                None,
                &agent(&[(f.acc, 1)])
            )
            .await
            .err(),
        Some(ActionRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(
        f.svc
            .reply_draft(
                f.msg,
                "ok",
                false,
                SignatureChoice::None,
                None,
                &agent(&[(f.acc, 1), (b, 2)])
            )
            .await
            .map(|o| o.account_id),
        Ok(b)
    );
    assert_eq!(
        f.svc
            .archive(f.msg, None, &agent(&[(f.acc, 2), (b, 1)]))
            .await
            .err(),
        Some(ActionRefusal::Permission { needed: 3, have: 2 })
    );
}

// ------------------------------------------- review focus 3: moves

#[tokio::test]
async fn a_move_without_new_uid_removes_the_old_location_only() {
    let f = fx();
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    assert_eq!(f.calls(), vec!["move INBOX 1 10 -> Projekte"]);
    assert!(f.locations().is_empty());
    assert_eq!(
        o.summary,
        UiMessage::new(Code::Moved).with("folder", "Projekte")
    );
    assert_eq!(o.message_id, Some(f.msg));
    assert_eq!(o.result["folder_id"], json!(f.other));
    let u = o.undo.unwrap();
    assert_eq!(u["kind"], json!("move"));
    assert_eq!(u["from_folder_id"], json!(f.inbox));
    assert_eq!(u["to_folder_id"], json!(f.other));
    assert_eq!(u["uid_after"], json!(null));
    assert_eq!(f.changes(), vec![f.acc]);
    let st = f.state();
    assert_eq!((st.connects, st.logouts), (1, 1));
}

#[tokio::test]
async fn a_move_with_new_uid_of_the_stored_uidvalidity_stores_the_new_location() {
    let f = fx();
    f.state().moves.push_back(Ok(Some((6, 77))));
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    assert_eq!(
        f.locations(),
        vec![(f.other, 77, vec!["\\Answered".to_string()])]
    );
    assert_eq!(o.undo.unwrap()["uid_after"], json!(77));
    f.db.read(|c| {
        crate::db::testutil::assert_seen_matches_flags(c);
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn a_new_uid_of_another_uidvalidity_is_not_stored() {
    let f = fx();
    f.state().moves.push_back(Ok(Some((999, 77))));
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    assert!(f.locations().is_empty());
    assert_eq!(o.undo.unwrap()["uid_after"], json!(null));
}

#[tokio::test]
async fn a_vanished_mail_is_gone_without_db_change_or_undo_data() {
    let f = fx();
    f.state().moves.push_back(Err(ActionError::Gone));
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::Gone)
    );
    assert_eq!(f.locations().len(), 1);
    assert!(f.changes().is_empty());
    let st = f.state();
    assert_eq!(
        (st.connects, st.logouts),
        (1, 1),
        "logout on the error path"
    );
}

#[tokio::test]
async fn a_changed_uidvalidity_refuses_and_triggers_a_resync() {
    let f = fx();
    f.state()
        .moves
        .push_back(Err(ActionError::UidValidityChanged));
    let r = f.svc.trash(f.msg, None, &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::FolderChanged));
    assert_eq!(
        ActionRefusal::FolderChanged.to_string(),
        "the folder changed on the server; Mailbrain is re-reading it"
    );
    assert_eq!(f.locations().len(), 1);
    assert_eq!(f.changes(), vec![f.acc]);
    assert_eq!(f.state().logouts, 1);
}

#[tokio::test]
async fn a_partial_fallback_move_fails_and_triggers_a_resync() {
    let f = fx();
    f.state()
        .moves
        .push_back(Err(ActionError::Partial("copied, not removed")));
    let r = f.svc.move_to(f.msg, None, f.other, &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::PartialMove));
    assert_eq!(f.locations().len(), 1);
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn archive_and_trash_need_their_role_folder() {
    let f = fx();
    f.db.write(|c| {
        c.execute(
            "UPDATE folders SET role = NULL WHERE id IN (?1, ?2)",
            [f.archive, f.trash],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::NoFolder("archive"))
    );
    assert_eq!(
        f.svc.trash(f.msg, None, &f.g()).await,
        Err(ActionRefusal::NoFolder("trash"))
    );
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn archive_and_trash_move_to_the_role_folders() {
    let f = fx();
    let o = f.svc.trash(f.msg, None, &f.g()).await.unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::Trashed));
    assert_eq!(o.result["folder_id"], json!(f.trash));
    f.add_location(f.inbox, 11);
    let o = f.svc.archive(f.msg, Some(f.inbox), &f.g()).await.unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::Archived));
    assert_eq!(
        f.calls(),
        vec!["move INBOX 1 10 -> Papierkorb", "move INBOX 1 11 -> Archiv"]
    );
}

/// Adds a `Spam` folder with the junk role (UIDVALIDITY 7) to the fixture account.
fn add_junk(f: &Fx) -> i64 {
    f.db.write(|c| {
        let id = folders::upsert(c, f.acc, "Spam", Some(FolderRole::Junk))?;
        folders::set_state(c, id, 7, None, 0)?;
        Ok(id)
    })
    .unwrap()
}

#[tokio::test]
async fn move_to_junk_needs_the_junk_folder() {
    let f = fx();
    assert_eq!(
        f.svc.move_to_junk(f.msg, None, &Grants::Unrestricted).await,
        Err(ActionRefusal::NoFolder("junk"))
    );
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn move_to_junk_moves_to_the_junk_folder_whatever_rights_agents_have() {
    let f = fx();
    let junk = add_junk(&f);
    // No agent has any level for the account: the app still moves.
    f.level(0);
    assert!(f.svc.move_to_junk(f.msg, None, &f.g()).await.is_err());
    f.state().moves.push_back(Ok(Some((7, 55))));
    let o = f
        .svc
        .move_to_junk(f.msg, None, &Grants::Unrestricted)
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::MovedToSpam));
    assert_eq!(o.result["folder_id"], json!(junk));
    assert_eq!(o.result["from_folder_id"], json!(f.inbox));
    assert!(o.undo.is_some());
    assert_eq!(f.calls(), vec!["move INBOX 1 10 -> Spam"]);
    assert_eq!(f.locations(), vec![(junk, 55, vec!["\\Answered".into()])]);
}

#[tokio::test]
async fn undo_of_a_spam_filter_move_makes_the_sender_known() {
    let f = fx();
    add_junk(&f);
    f.state().moves.push_back(Ok(Some((7, 55))));
    let o = f
        .svc
        .move_to_junk(f.msg, None, &Grants::Unrestricted)
        .await
        .unwrap();
    let now = unix_now();
    let spam_row =
        f.db.write(|c| {
            let spam_row = activity::append(
                c,
                &NewActivity {
                    ts: now,
                    client_id: None,
                    client_name: activity::CLIENT_APP,
                    tool: crate::spam::TOOL,
                    kind: Kind::Write,
                    account_id: Some(o.account_id),
                    message_id: o.message_id,
                    params: &json!({}),
                    ok: true,
                    result: &o.summary,
                    undo: o.undo.as_ref(),
                },
            )?;
            crate::db::spam::record_move(
                c,
                &crate::db::spam::NewMove {
                    account_id: f.acc,
                    message_id_header: Some("<orig@y.com>"),
                    from_addr: "anna@y.com",
                    ts: now,
                    activity_id: spam_row,
                },
            )?;
            Ok(spam_row)
        })
        .unwrap();
    let known = |f: &Fx| {
        f.db.read(|c| crate::db::spam::is_known_sender(c, f.acc, "anna@y.com"))
            .unwrap()
    };
    assert!(!known(&f));
    f.svc.undo(spam_row, now).await.unwrap();
    assert!(known(&f));
    assert!(f.calls().contains(&"move Spam 7 55 -> INBOX".to_string()));
    let taken_back: i64 =
        f.db.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM spam_moves WHERE taken_back = 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(taken_back, 1);
}

#[tokio::test]
async fn undo_of_another_tool_does_not_touch_the_spam_records() {
    let f = fx();
    add_junk(&f);
    f.state().moves.push_back(Ok(Some((7, 55))));
    let o = f
        .svc
        .move_to_junk(f.msg, None, &Grants::Unrestricted)
        .await
        .unwrap();
    let id = f.log("move_email", &o);
    f.db.write(|c| {
        crate::db::spam::record_move(
            c,
            &crate::db::spam::NewMove {
                account_id: f.acc,
                message_id_header: Some("<orig@y.com>"),
                from_addr: "anna@y.com",
                ts: 1,
                activity_id: id,
            },
        )
    })
    .unwrap();
    f.svc.undo(id, unix_now()).await.unwrap();
    let known =
        f.db.read(|c| crate::db::spam::is_known_sender(c, f.acc, "anna@y.com"))
            .unwrap();
    assert!(!known);
}

#[tokio::test]
async fn role_folders_follow_the_users_choice() {
    let f = fx();
    let acc = f.acc;
    f.db.write(|c| {
        folders::set_role_override(c, acc, FolderRole::Archive, Some("Projekte"))?;
        folders::set_role_override(c, acc, FolderRole::Drafts, Some("Projekte"))?;
        // A choice whose folder no longer exists falls back to the detected folder.
        folders::set_role_override(c, acc, FolderRole::Trash, Some("Weg"))
    })
    .unwrap();
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    assert_eq!(o.result["folder_id"], json!(f.other));
    f.add_location(f.inbox, 11);
    f.svc.trash(f.msg, Some(f.inbox), &f.g()).await.unwrap();
    f.svc
        .create_draft(mail(acc, &["x@y.at"], &[], &[]), &f.g())
        .await
        .unwrap();
    let calls = f.calls();
    assert_eq!(calls[0], "move INBOX 1 10 -> Projekte");
    assert_eq!(calls[1], "move INBOX 1 11 -> Papierkorb");
    assert_eq!(calls[2], "append Projekte", "{calls:?}");
}

#[tokio::test]
async fn the_location_is_chosen_by_folder_then_inbox_then_lowest_id() {
    let f = fx();
    // a second location in another folder, inserted after the inbox one
    f.add_location(f.other, 20);
    f.svc
        .move_to(f.msg, Some(f.other), f.archive, &f.g())
        .await
        .unwrap();
    assert_eq!(f.calls().last().unwrap(), "move Projekte 6 20 -> Archiv");
    assert_eq!(
        f.svc.move_to(f.msg, Some(f.trash), f.archive, &f.g()).await,
        Err(ActionRefusal::NotFound)
    );
    assert_eq!(
        f.svc.move_to(f.msg, None, f.inbox, &f.g()).await,
        Err(ActionRefusal::AlreadyInFolder)
    );
    assert_eq!(
        f.svc.move_to(f.msg, None, 9999, &f.g()).await,
        Err(ActionRefusal::NotFound)
    );
    assert_eq!(
        f.svc.move_to(9999, None, f.archive, &f.g()).await,
        Err(ActionRefusal::NotFound)
    );
}

// ------------------------------------------- flags

#[tokio::test]
async fn flags_apply_to_all_locations_and_can_be_undone() {
    let f = fx();
    f.add_location(f.other, 20);
    let o = f
        .svc
        .set_flags(f.msg, Some(true), Some(true), &f.g())
        .await
        .unwrap();
    assert_eq!(
        f.calls(),
        vec![
            "flags INBOX 1 10 +\\Seen,\\Flagged -",
            "flags Projekte 6 20 +\\Seen,\\Flagged -"
        ]
    );
    let locs = f.locations();
    assert_eq!(locs[0].2, vec!["\\Answered", "\\Seen", "\\Flagged"]);
    assert_eq!(locs[1].2, vec!["\\Seen", "\\Flagged"]);
    assert_eq!(
        o.summary,
        UiMessage::new(Code::FlagsBoth)
            .with_message("first", UiMessage::new(Code::FlagSeen))
            .with_message("second", UiMessage::new(Code::FlagMarked))
    );
    let u = o.undo.clone().unwrap();
    assert_eq!(u["kind"], json!("flags"));
    assert_eq!(u["before"].as_array().unwrap().len(), 2);
    assert_eq!(f.changes(), vec![f.acc]);

    let id = f.log("set_flags", &o);
    let r = f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::Undone));
    assert_eq!(r.undo, None);
    assert_eq!(
        &f.calls()[2..],
        &[
            "flags INBOX 1 10 + -\\Seen,\\Flagged",
            "flags Projekte 6 20 + -\\Seen,\\Flagged"
        ]
    );
    let locs = f.locations();
    assert_eq!(locs[0].2, vec!["\\Answered"]);
    assert!(locs[1].2.is_empty());
    f.db.read(|c| {
        crate::db::testutil::assert_seen_matches_flags(c);
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn set_flags_failing_on_the_second_folder_reports_a_partial_result_with_undo() {
    let f = fx();
    f.add_location(f.other, 20);
    f.state().flags.push_back(Ok(()));
    f.state()
        .flags
        .push_back(Err(ActionError::Connection("reset".into())));
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    assert_eq!(o.result["partial"], json!(true));
    assert_eq!(o.result["locations"], json!(1));
    assert_eq!(o.result["failed_locations"], json!(1));
    assert_eq!(
        o.summary,
        UiMessage::new(Code::FlagsPartial)
            .with_message("summary", UiMessage::new(Code::FlagSeen))
            .with("n", 1)
            .with("total", 2)
            .with_message("reason", ActionRefusal::Connection.message())
    );
    let locs = f.locations();
    assert_eq!(locs[0].2, vec!["\\Answered", "\\Seen"]);
    assert!(locs[1].2.is_empty());
    assert_eq!(
        o.undo.clone().unwrap()["before"].as_array().unwrap().len(),
        1
    );

    let id = f.log("set_flags", &o);
    f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(f.locations()[0].2, vec!["\\Answered"]);
}

#[tokio::test]
async fn set_flags_failing_on_the_second_of_three_folders_counts_two_failed_locations() {
    let f = fx();
    f.add_location(f.other, 20);
    f.add_location(f.archive, 30);
    f.state().flags.push_back(Ok(()));
    f.state()
        .flags
        .push_back(Err(ActionError::Connection("reset".into())));
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    assert_eq!(o.result["locations"], json!(1));
    assert_eq!(o.result["failed_locations"], json!(2));
    assert_eq!(f.calls().len(), 2, "the third location is not tried");
    assert_eq!(o.summary.code, Code::FlagsPartial);
    assert_eq!(
        (
            o.summary.params["n"].clone(),
            o.summary.params["total"].clone()
        ),
        (json!(1), json!(3))
    );
}

#[tokio::test]
async fn flags_need_a_change_and_skip_vanished_locations() {
    let f = fx();
    assert_eq!(
        f.svc.set_flags(f.msg, None, None, &f.g()).await,
        Err(ActionRefusal::NoFlagChange)
    );
    f.add_location(f.other, 20);
    f.state().flags.push_back(Err(ActionError::Gone));
    let o = f
        .svc
        .set_flags(f.msg, Some(false), None, &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::FlagUnseen));
    assert_eq!(o.undo.unwrap()["before"].as_array().unwrap().len(), 1);
    f.state().flags.push_back(Err(ActionError::Gone));
    f.state().flags.push_back(Err(ActionError::Gone));
    assert_eq!(
        f.svc.set_flags(f.msg, None, Some(true), &f.g()).await,
        Err(ActionRefusal::Gone)
    );
}

// ------------------------------------------- review focus 5: undo

#[tokio::test]
async fn undo_of_a_move_with_known_uid_moves_it_back() {
    let f = fx();
    f.state().moves.push_back(Ok(Some((2, 77))));
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    let id = f.log("archive_email", &o);
    f.state().moves.push_back(Ok(Some((1, 12))));
    let r = f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::Undone));
    assert_eq!(r.message_id, Some(f.msg));
    assert_eq!(
        f.calls(),
        vec!["move INBOX 1 10 -> Archiv", "move Archiv 2 77 -> INBOX"]
    );
    assert_eq!(
        f.locations(),
        vec![(f.inbox, 12, vec!["\\Answered".to_string()])]
    );
    assert_eq!(f.changes(), vec![f.acc, f.acc]);
    f.db.read(|c| {
        crate::db::testutil::assert_seen_matches_flags(c);
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn undo_runs_unrestricted() {
    // the user acts in the app: neither the account's level nor any agent's grants apply
    let f = fx();
    f.state().moves.push_back(Ok(Some((2, 77))));
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    let id = f.log("archive_email", &o);
    f.db.write(|c| accounts::set_permission_level(c, f.acc, 1))
        .unwrap();
    f.level(0);
    f.state().moves.push_back(Ok(Some((1, 12))));
    let r = f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::Undone));
}

#[tokio::test]
async fn undo_of_a_move_without_uid_searches_the_message_id() {
    let f = fx();
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    f.state().searches.push_back(Ok(vec![55]));
    f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(
        &f.calls()[1..],
        &[
            "search Projekte 6 <orig@y.com>",
            "move Projekte 6 55 -> INBOX"
        ]
    );
}

#[tokio::test]
async fn undo_after_a_foreign_move_is_gone_and_moves_nothing() {
    let f = fx();
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    // not found by Message-ID: nothing is moved
    assert_eq!(f.svc.undo(id, now_ts()).await, Err(ActionRefusal::Gone));
    assert_eq!(f.calls().len(), 2);
    assert!(f.calls()[1].starts_with("search "));

    // with a known UID the server reports it gone
    let f = fx();
    f.state().moves.push_back(Ok(Some((6, 77))));
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    f.state().moves.push_back(Err(ActionError::Gone));
    let r = f.svc.undo(id, now_ts()).await;
    assert_eq!(r, Err(ActionRefusal::Gone));
    assert_eq!(r.unwrap_err().message(), UiMessage::new(Code::RefusalGone));
    // the stored new location stays untouched
    assert_eq!(f.locations().len(), 1);
    let st = f.state();
    assert_eq!((st.connects, st.logouts), (2, 2));
}

#[tokio::test]
async fn undo_refuses_twice_and_without_data() {
    let f = fx();
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    let id = f.log("set_flags", &o);
    f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(
        f.svc.undo(id, now_ts()).await,
        Err(ActionRefusal::AlreadyUndone)
    );
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = f.log("create_draft", &d);
    assert_eq!(
        f.svc.undo(id, now_ts()).await,
        Err(ActionRefusal::NotUndoable)
    );
    assert_eq!(
        f.svc.undo(9999, now_ts()).await,
        Err(ActionRefusal::UndoEntryUnknown)
    );
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    assert_eq!(
        f.svc
            .undo(id, now_ts() + activity::UNDO_WINDOW_SECS + 1)
            .await,
        Err(ActionRefusal::UndoExpired)
    );
}

#[tokio::test]
async fn a_refused_undo_is_logged_with_its_reason() {
    let f = fx();
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    let id = f.log("set_flags", &o);
    f.svc.undo(id, now_ts()).await.unwrap();
    assert!(f.svc.undo(id, now_ts()).await.is_err());
    let rows = f.undo_rows();
    assert!(!rows[1].1);
    assert_eq!(rows[1].3, r#"{"code":"undo_already_undone"}"#);
}

// ------------------------------------------- drafts and replies

#[tokio::test]
async fn create_draft_appends_to_drafts_with_the_default_signature() {
    let f = fx();
    let sig =
        f.db.write(|c| signatures::create(c, f.acc, "Std", "Grüße, Me", None, 1))
            .unwrap();
    f.state().appends.push_back(Ok(Some((4, 9))));
    let o = f
        .svc
        .create_draft(
            mail(f.acc, &["Anna <anna@y.com>"], &["b@y.com"], &[]),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::DraftCreated));
    assert_eq!(o.message_id, None);
    let id = o.result["draft_id"].as_i64().unwrap();
    let d = f.draft(id);
    assert_eq!(
        (d.folder_id, d.uid, d.signature_id),
        (Some(f.drafts), Some(9), Some(sig))
    );
    assert_eq!(d.to, vec!["Anna <anna@y.com>"]);
    let st = f.state();
    let body = text(&st.appended[0].2);
    assert!(body.contains("From: \"Me Myself\" <me@x.de>"), "{body}");
    assert!(body.contains(&d.message_id_header), "{body}");
    assert!(
        body.contains("Gr=C3=BC=C3=9Fe, Me") || body.contains("Grüße, Me"),
        "{body}"
    );
    assert_eq!((st.connects, st.logouts), (1, 1));
    drop(st);
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn create_draft_carries_the_signature_images_as_inline_parts() {
    let f = fx();
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 1, 2, 3];
    f.db.write(|c| {
        let sig = signatures::create(
            c,
            f.acc,
            "Std",
            "Grüße, Me",
            Some("<b>Me</b><img src=\"cid:logo\">"),
            1,
        )?;
        signatures::add_image(c, sig, "logo", "image/png", png)
    })
    .unwrap();
    f.state().appends.push_back(Ok(Some((4, 9))));
    f.svc
        .create_draft(mail(f.acc, &["Anna <anna@y.com>"], &[], &[]), &f.g())
        .await
        .unwrap();
    let bytes = f.state().appended[0].2.clone();
    let body = text(&bytes);
    assert!(body.contains("multipart/related"), "{body}");
    assert!(body.contains("Content-ID: <logo>"), "{body}");
    let m = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    let logo = m
        .attachments()
        .find(|p| p.content_id() == Some("<logo>") || p.content_id() == Some("logo"))
        .expect("inline part in the appended draft");
    assert_eq!(logo.contents(), png);
    assert!(m.body_html(0).unwrap().contains("cid:logo"));
}

#[tokio::test]
async fn an_appenduid_of_another_uidvalidity_is_not_stored_for_a_draft() {
    let f = fx();
    f.state().appends.push_back(Ok(Some((44, 9))));
    let o = f
        .svc
        .create_draft(mail(f.acc, &["a@y.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    let d = f.draft(o.result["draft_id"].as_i64().unwrap());
    assert_eq!((d.folder_id, d.uid), (Some(f.drafts), None));
}

#[tokio::test]
async fn a_foreign_signature_is_invalid_and_a_missing_drafts_folder_is_refused() {
    let f = fx();
    let other =
        f.db.write(|c| {
            let b = accounts::insert(c, &crate::db::testutil::new_account("b@x.de"), 1)?;
            signatures::create(c, b, "B", "b", None, 1)
        })
        .unwrap();
    let mut m = mail(f.acc, &["a@y.com"], &[], &[]);
    m.signature = SignatureChoice::Id(other);
    assert!(matches!(
        f.svc.create_draft(m.clone(), &f.g()).await,
        Err(ActionRefusal::Invalid(_))
    ));
    m.signature = SignatureChoice::Id(9999);
    assert!(matches!(
        f.svc.create_draft(m, &f.g()).await,
        Err(ActionRefusal::Invalid(_))
    ));
    f.db.write(|c| {
        c.execute("UPDATE folders SET role = NULL WHERE id = ?1", [f.drafts])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        f.svc
            .create_draft(mail(f.acc, &["a@y.com"], &[], &[]), &f.g())
            .await,
        Err(ActionRefusal::NoFolder("drafts"))
    );
    assert_eq!(f.state().connects, 0);
}

#[tokio::test]
async fn a_reply_carries_the_parents_references_chain() {
    let f = fx();
    f.db.write(|c| {
        c.execute(
            "UPDATE messages SET references_header = '<root@y.com>',
                     in_reply_to_header = '<root@y.com>' WHERE id = ?1",
            [f.msg],
        )?;
        Ok(())
    })
    .unwrap();
    f.svc
        .reply_draft(f.msg, "Danke!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let body = text(&f.state().appended[0].2);
    let parsed = mail_parser::MessageParser::default()
        .parse(body.as_bytes())
        .unwrap();
    let refs: Vec<&str> = parsed
        .references()
        .as_text_list()
        .unwrap()
        .iter()
        .map(|s| s.as_ref())
        .collect();
    assert_eq!(refs, ["root@y.com", "orig@y.com"]);
    assert!(body.contains("In-Reply-To: <orig@y.com>"), "{body}");
}

#[tokio::test]
async fn reply_draft_addresses_the_sender_and_quotes_the_original() {
    let f = fx();
    let o = f
        .svc
        .reply_draft(f.msg, "Danke!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::ReplyDraftCreated));
    assert_eq!(o.message_id, Some(f.msg));
    let d = f.draft(o.result["draft_id"].as_i64().unwrap());
    assert_eq!(d.to, vec!["Anna <anna@y.com>"]);
    assert!(d.cc.is_empty());
    assert_eq!(d.subject, "Re: Rechnung");
    assert_eq!(d.in_reply_to, Some(f.msg));
    let body = text(&f.state().appended[0].2);
    assert!(body.contains("In-Reply-To: <orig@y.com>"), "{body}");
    // a parent without stored reply headers is referenced alone
    assert!(body.contains("References: <orig@y.com>"), "{body}");
    assert!(body.contains("> Hallo"), "{body}");

    let o = f
        .svc
        .reply_draft(f.msg, "Danke!", true, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let d = f.draft(o.result["draft_id"].as_i64().unwrap());
    assert_eq!(d.cc, vec!["Bob <bob@y.com>", "carl@z.com"]);
}

#[tokio::test]
async fn the_quote_line_follows_the_account_mail_language_unless_the_agent_chooses() {
    let f = fx();
    f.db.write(|c| accounts::set_mail_language(c, f.acc, Some(Lang::En)))
        .unwrap();
    f.svc
        .reply_draft(f.msg, "Thanks!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let body = text(&f.state().appended[0].2);
    assert!(
        body.contains("On 14 Nov 2023 at 22:13 (UTC), Anna <anna@y.com> wrote:"),
        "{body}"
    );
    f.svc
        .reply_draft(
            f.msg,
            "Danke!",
            false,
            SignatureChoice::None,
            Some(Lang::De),
            &f.g(),
        )
        .await
        .unwrap();
    let body = text(&f.state().appended[1].2);
    assert!(
        body.contains("Am 14.11.2023 um 22:13 (UTC) schrieb Anna <anna@y.com>:"),
        "{body}"
    );
    // Without an account language the UI language decides.
    f.db.write(|c| {
        accounts::set_mail_language(c, f.acc, None)?;
        crate::db::settings::set_ui_language(c, crate::i18n::UiLanguage::En)
    })
    .unwrap();
    f.svc
        .reply_draft(f.msg, "Thanks!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    assert!(text(&f.state().appended[2].2).contains(" wrote:"));
}

#[tokio::test]
async fn a_reply_draft_keeps_the_language_it_was_composed_in() {
    let f = fx();
    f.state().appends.push_back(Ok(Some((4, 31))));
    f.allow("anna@y.com");
    f.db.write(|c| accounts::set_mail_language(c, f.acc, Some(Lang::En)))
        .unwrap();
    let o = f
        .svc
        .reply_draft(
            f.msg,
            "Danke!",
            false,
            SignatureChoice::None,
            Some(Lang::De),
            &f.g(),
        )
        .await
        .unwrap();
    let id = o.result["draft_id"].as_i64().unwrap();
    assert_eq!(f.draft(id).mail_language, Some(Lang::De));
    f.state().searches.push_back(Ok(vec![31]));
    f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    let body = text(&f.sends()[0].1);
    assert!(body.contains("schrieb Anna"), "{body}");
    assert!(!body.contains(" wrote:"), "{body}");
}

#[test]
fn the_system_language_is_the_last_step_of_the_mail_language() {
    use crate::actions::prepare::mail_lang_with;
    use crate::db::settings::set_ui_language;
    use crate::i18n::UiLanguage;
    let f = fx();
    let lang = |l, sys| f.db.read(|c| mail_lang_with(c, f.acc, l, sys)).unwrap();
    f.db.write(|c| set_ui_language(c, UiLanguage::System))
        .unwrap();
    assert_eq!(lang(None, Lang::De), Lang::De);
    assert_eq!(lang(None, Lang::En), Lang::En);
    // a fixed UI language beats the system language
    f.db.write(|c| set_ui_language(c, UiLanguage::En)).unwrap();
    assert_eq!(lang(None, Lang::De), Lang::En);
    // the account language and the agent's choice come first
    f.db.write(|c| accounts::set_mail_language(c, f.acc, Some(Lang::De)))
        .unwrap();
    assert_eq!(lang(None, Lang::En), Lang::De);
    assert_eq!(lang(Some(Lang::En), Lang::De), Lang::En);
}

#[test]
fn a_draft_without_a_stored_language_is_recomposed_in_german() {
    use crate::actions::prepare::stored_lang;
    use crate::db::drafts::Draft;
    let f = fx();
    // the account language must not matter: the draft predates the column
    f.db.write(|c| accounts::set_mail_language(c, f.acc, Some(Lang::En)))
        .unwrap();
    let mut d = Draft {
        id: 1,
        account_id: f.acc,
        folder_id: None,
        uid: None,
        message_id_header: String::new(),
        to: vec![],
        cc: vec![],
        bcc: vec![],
        subject: String::new(),
        text: String::new(),
        signature_id: None,
        in_reply_to: None,
        forward_of: None,
        forward_attachments: false,
        is_forward: false,
        mail_language: None,
        created_at: 0,
        sent_at: None,
    };
    assert_eq!(stored_lang(&d), Lang::De);
    d.mail_language = Some(Lang::En);
    assert_eq!(stored_lang(&d), Lang::En);
}

#[tokio::test]
async fn a_reply_to_a_mail_without_sender_is_invalid() {
    let f = fx();
    f.db.write(|c| {
        c.execute("UPDATE messages SET from_addr = NULL, from_name = NULL", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        f.svc
            .reply_draft(f.msg, "x", true, SignatureChoice::None, None, &f.g())
            .await,
        Err(ActionRefusal::Invalid(
            "the original email has no sender address to reply to".into()
        ))
    );
    assert_eq!(f.state().connects, 0);
}

// ------------------------------------------- sending

#[tokio::test]
async fn sending_a_draft_removes_it_with_uidplus() {
    let f = fx();
    f.allow("@y.com");
    let d = f
        .svc
        .reply_draft(f.msg, "Danke!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    let header = f.draft(id).message_id_header;
    f.state().searches.push_back(Ok(vec![9]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(result_json(&o.result)["draft_removed"], json!(true));
    let sends = f.sends();
    assert_eq!(sends[0].0, vec!["anna@y.com"]);
    assert!(text(&sends[0].1).contains("In-Reply-To: <orig@y.com>"));
    // The draft is looked up before SMTP; the found UID is removed without a second search.
    assert_eq!(
        &f.calls()[1..],
        &[
            format!("search Entwürfe 4 {header}"),
            "append Gesendet".to_string(),
            "remove Entwürfe 4 9".to_string()
        ]
    );
    assert!(f.draft(id).sent_at.is_some());
    assert_eq!(
        f.svc.send(SendRequest::DraftId(id), &f.g()).await,
        Err(ActionRefusal::DraftAlreadySent)
    );
    assert_eq!(f.sends().len(), 1);
}

#[tokio::test]
async fn without_uidplus_the_sent_draft_stays_on_the_server() {
    let f = fx();
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.state().caps.uidplus = false;
    f.state().searches.push_back(Ok(vec![9]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(result_json(&o.result)["draft_removed"], json!(false));
    assert_eq!(
        o.summary,
        with_note(
            UiMessage::new(Code::Sent).with("n", 1),
            Code::DraftNotRemoved
        )
    );
    assert!(!f.calls().iter().any(|c| c.starts_with("remove")));
    assert!(f.draft(id).sent_at.is_some());
}

#[tokio::test]
async fn gmail_gets_no_sent_copy_others_do() {
    let f = fx();
    f.svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    {
        let st = f.state();
        assert_eq!(st.appended.len(), 1);
        assert_eq!(
            (st.appended[0].0.as_str(), &st.appended[0].1),
            ("Gesendet", &vec!["\\Seen".to_string()])
        );
    }

    let f = fx();
    f.state().caps.gmail = true;
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert!(f.state().appended.is_empty());
    assert_eq!(result_json(&o.result)["sent_copy"], json!("not_needed"));

    let f = fx_with("IMAP.gmail.com");
    f.svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(f.sends().len(), 1);
    assert!(f.state().appended.is_empty());
    assert_eq!(f.state().connects, 0, "no IMAP needed for a Gmail send");
}

#[tokio::test]
async fn a_failed_sent_copy_does_not_fail_the_send() {
    let f = fx();
    f.state()
        .appends
        .push_back(Err(ActionError::Rejected("quota".into())));
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(result_json(&o.result)["sent_copy"], json!("failed"));
    assert_eq!(
        o.summary,
        with_note(
            UiMessage::new(Code::Sent).with("n", 1),
            Code::SentCopyFailed
        )
    );
    // a connection failure after the send is no failure either
    f.state().connect_error = Some(ActionError::Connection("x".into()));
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent_copy"], json!("failed"));
    assert_eq!(f.sends().len(), 2);
    // without a Sent folder there is nothing to append to
    f.db.write(|c| {
        c.execute("UPDATE folders SET role = NULL WHERE id = ?1", [f.sent])?;
        Ok(())
    })
    .unwrap();
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(result_json(&o.result)["sent_copy"], json!("failed"));
    assert_eq!(
        f.state().appended.len(),
        1,
        "no append without a Sent folder"
    );
}

#[tokio::test]
async fn sending_needs_smtp_settings_and_a_working_smtp() {
    let f = fx();
    f.db.write(|c| {
        c.execute("UPDATE accounts SET smtp_host = NULL", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        f.svc
            .send(
                SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
                &f.g()
            )
            .await,
        Err(ActionRefusal::NoSmtp)
    );
    let f = fx();
    f.smtp
        .results
        .lock()
        .unwrap()
        .push_back(Err(ActionError::Auth));
    assert_eq!(
        f.svc
            .send(
                SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
                &f.g()
            )
            .await,
        Err(ActionRefusal::Auth)
    );
    assert_eq!(f.state().connects, 0);
    assert!(f.changes().is_empty());
}

// ------------------------------------------- connections and concurrency

#[tokio::test]
async fn a_missing_password_is_an_auth_refusal() {
    let f = fx();
    f.secrets.delete_password(f.acc).unwrap();
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::Auth)
    );
    assert_eq!(
        f.svc
            .send(
                SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
                &f.g()
            )
            .await,
        Err(ActionRefusal::Auth)
    );
    assert_eq!(f.state().connects, 0);
    assert!(f.sends().is_empty());
}

#[tokio::test]
async fn connection_errors_are_mapped_and_every_connection_is_logged_out() {
    let f = fx();
    f.state().connect_error = Some(ActionError::Auth);
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::Auth)
    );
    f.state().connect_error = Some(ActionError::Connection("down".into()));
    assert_eq!(
        f.svc.archive(f.msg, None, &f.g()).await,
        Err(ActionRefusal::Connection)
    );
    f.state()
        .flags
        .push_back(Err(ActionError::Connection("x".into())));
    assert_eq!(
        f.svc.set_flags(f.msg, Some(true), None, &f.g()).await,
        Err(ActionRefusal::Connection)
    );
    f.state()
        .appends
        .push_back(Err(ActionError::Rejected("nope".into())));
    assert!(matches!(
        f.svc
            .create_draft(mail(f.acc, &["a@y.com"], &[], &[]), &f.g())
            .await,
        Err(ActionRefusal::Rejected(t)) if t == "nope"
    ));
    let st = f.state();
    assert_eq!((st.connects, st.logouts, st.active), (4, 2, 0));
}

#[tokio::test]
async fn concurrent_calls_for_one_account_are_serialized() {
    let f = fx();
    f.state().delay = Some(Duration::from_millis(50));
    let g = f.g();
    let (a, b) = tokio::join!(
        f.svc.move_to(f.msg, None, f.other, &g),
        f.svc.archive(f.msg, None, &g)
    );
    let st = f.state();
    assert_eq!(st.max_active, 1, "the second call waited for the first");
    assert_eq!(st.calls.len(), 1, "{:?}", st.calls);
    // whichever ran second found the location already moved
    let (ok, refused) = if a.is_ok() { (a, b) } else { (b, a) };
    assert!(ok.is_ok());
    assert_eq!(refused, Err(ActionRefusal::NotFound));
}

#[test]
fn the_service_and_its_futures_are_send() {
    fn send<T: Send>(_: &T) {}
    fn sync<T: Send + Sync>() {}
    sync::<ActionService>();
    let f = fx();
    send(&f.svc.send(SendRequest::DraftId(1), &f.g()));
    send(&f.svc.create_draft(mail(1, &[], &[], &[]), &f.g()));
    send(
        &f.svc
            .reply_draft(1, "x", false, SignatureChoice::None, None, &f.g()),
    );
    send(&f.svc.move_to(1, None, 2, &f.g()));
    send(&f.svc.set_flags(1, Some(true), None, &f.g()));
    send(&f.svc.undo(1, now_ts()));
}

// ------------------------------------------- fix round 1

#[tokio::test]
async fn undo_writes_its_own_activity_row_on_success_and_on_refusal() {
    let f = fx();
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    let id = f.log("set_flags", &o);
    let r = f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::Undone));
    let rows = f.undo_rows();
    assert_eq!(rows.len(), 1);
    let (client, ok, params, result) = &rows[0];
    assert_eq!((client.as_str(), *ok), ("", true));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(params).unwrap(),
        json!({ "undo_of": id })
    );
    assert_eq!(result, r#"{"code":"undone"}"#);
    // the second undo is refused and logged as a failed undo row
    assert_eq!(
        f.svc.undo(id, now_ts()).await,
        Err(ActionRefusal::AlreadyUndone)
    );
    let rows = f.undo_rows();
    assert_eq!(rows.len(), 2);
    assert!(!rows[1].1);
    let entry = f.db.read(|c| activity::get(c, id, now_ts())).unwrap().entry;
    assert!(entry.undone && !entry.undo_available);
}

#[tokio::test]
async fn concurrent_undos_change_the_server_once() {
    let f = fx();
    f.state().moves.push_back(Ok(Some((2, 77))));
    let o = f.svc.archive(f.msg, None, &f.g()).await.unwrap();
    let id = f.log("archive_email", &o);
    f.state().delay = Some(Duration::from_millis(50));
    let (a, b) = tokio::join!(f.svc.undo(id, now_ts()), f.svc.undo(id, now_ts()));
    let moves_back = f
        .calls()
        .iter()
        .filter(|c| c.starts_with("move Archiv"))
        .count();
    assert_eq!(moves_back, 1, "{:?}", f.calls());
    let (ok, refused) = if a.is_ok() { (a, b) } else { (b, a) };
    assert!(ok.is_ok());
    assert_eq!(refused, Err(ActionRefusal::AlreadyUndone));
    assert_eq!(f.undo_rows().iter().filter(|r| r.1).count(), 1);
}

#[tokio::test]
async fn undo_with_several_message_id_matches_uses_only_a_stored_location() {
    let f = fx();
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    // two hits (substring search), none known locally: refused, nothing moved
    f.state().searches.push_back(Ok(vec![54, 55]));
    assert_eq!(f.svc.undo(id, now_ts()).await, Err(ActionRefusal::Gone));
    assert!(!f.calls()[1..].iter().any(|c| c.starts_with("move")));
    // after a sync stored UID 55 for this mail, the same two hits resolve to it
    f.add_location(f.other, 55);
    f.state().searches.push_back(Ok(vec![54, 55]));
    f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(f.calls().last().unwrap(), "move Projekte 6 55 -> INBOX");
}

#[tokio::test]
async fn several_drafts_with_the_message_id_are_not_sent() {
    let f = fx();
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.state().searches.push_back(Ok(vec![8, 9]));
    let r = f.svc.send(SendRequest::DraftId(id), &f.g()).await;
    assert_eq!(r, Err(ActionRefusal::DraftAmbiguous));
    assert!(f.sends().is_empty());
    assert!(!f.calls().iter().any(|c| c.starts_with("remove")));
    assert_eq!(f.draft(id).sent_at, None);
}

/// Sends a fresh reply draft after `script` set up the fake server for its lookup; asserts
/// nothing went out, nothing was appended to Sent or removed, and the draft is not marked
/// sent.
async fn draft_lookup_refuses(f: &Fx, script: impl FnOnce(&mut FakeState)) -> ActionRefusal {
    let d = f
        .svc
        .reply_draft(f.msg, "Danke!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    let before = f.calls().len();
    script(&mut f.state());
    let r = f
        .svc
        .send(SendRequest::DraftId(id), &f.g())
        .await
        .unwrap_err();
    assert!(f.sends().is_empty(), "{r:?}");
    let later = f.calls()[before..].to_vec();
    assert!(
        !later
            .iter()
            .any(|c| c.starts_with("append") || c.starts_with("remove")),
        "{later:?}"
    );
    assert_eq!(f.draft(id).sent_at, None);
    let st = f.state();
    assert_eq!(st.active, 0, "every connection is logged out");
    r
}

#[tokio::test]
async fn a_draft_deleted_on_the_server_is_not_sent() {
    let f = fx();
    f.allow("@y.com");
    // The user deleted the draft in the mail client: the server finds nothing.
    let r = draft_lookup_refuses(&f, |s| s.searches.push_back(Ok(vec![]))).await;
    assert_eq!(r, ActionRefusal::DraftGone);
    assert_eq!(
        r.to_string(),
        "The draft no longer exists in the drafts folder (it was deleted or changed there). Create a new draft."
    );
    assert_eq!(r.message(), UiMessage::new(Code::RefusalDraftGone));
}

#[tokio::test]
async fn a_failed_draft_lookup_sends_nothing() {
    let f = fx();
    f.allow("@y.com");
    let r = draft_lookup_refuses(&f, |s| {
        s.searches
            .push_back(Err(ActionError::Connection("x".into())))
    })
    .await;
    assert_eq!(r, ActionRefusal::Connection);

    let r = draft_lookup_refuses(&f, |s| {
        s.connect_error = Some(ActionError::Connection("down".into()))
    })
    .await;
    assert_eq!(r, ActionRefusal::Connection);

    let r = draft_lookup_refuses(&f, |s| {
        s.searches.push_back(Err(ActionError::UidValidityChanged))
    })
    .await;
    assert_eq!(r, ActionRefusal::FolderChanged);
    assert_eq!(f.changes().last(), Some(&f.acc), "a re-read is asked for");
}

#[tokio::test]
async fn a_draft_without_a_known_drafts_folder_state_is_not_sent() {
    let f = fx();
    f.allow("@y.com");
    // Drafts folder without UIDVALIDITY: nothing to search under.
    f.db.write(|c| {
        c.execute(
            "UPDATE folders SET uidvalidity = NULL WHERE id = ?1",
            [f.drafts],
        )?;
        Ok(())
    })
    .unwrap();
    let r = draft_lookup_refuses(&f, |_| {}).await;
    assert_eq!(r, ActionRefusal::DraftsNotSynced);
    assert!(!f.calls().iter().any(|c| c.starts_with("search")));
}

#[tokio::test]
async fn a_draft_whose_folder_is_gone_is_not_sent() {
    let f = fx();
    f.allow("@y.com");
    let d = f
        .svc
        .reply_draft(f.msg, "Danke!", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.db.write(|c| {
        c.execute("UPDATE drafts SET folder_id = NULL WHERE id = ?1", [id])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        f.svc.send(SendRequest::DraftId(id), &f.g()).await,
        Err(ActionRefusal::DraftGone)
    );
    assert!(f.sends().is_empty());
}

#[tokio::test]
async fn a_failed_local_write_after_a_move_reports_done_on_the_server() {
    let f = fx();
    f.fail_on("DELETE", "message_locations");
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    assert_eq!(o.summary, local_pending());
    assert_eq!(
        o.result["note"],
        json!("Done on the server; the local state will update with the next sync.")
    );
    assert_eq!(o.result["folder_id"], json!(f.other));
    assert!(o.undo.is_some());
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn a_failed_local_write_after_flags_reports_done_on_the_server() {
    let f = fx();
    f.fail_on("UPDATE", "message_locations");
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, local_pending());
    assert!(o.result["note"]
        .as_str()
        .unwrap()
        .starts_with("Done on the server"));
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn a_failed_local_draft_record_says_no_draft_id_is_available() {
    let f = fx();
    f.fail_on("INSERT", "drafts");
    let o = f
        .svc
        .create_draft(mail(f.acc, &["a@y.com"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, local_pending());
    assert_eq!(o.result["draft_id"], json!(null));
    let note = o.result["note"].as_str().unwrap();
    assert!(note.starts_with("Done on the server"), "{note}");
    assert!(note.contains("no local draft id is available"), "{note}");
    assert_eq!(f.state().appended.len(), 1);
    assert_eq!(f.changes(), vec![f.acc]);
}

#[tokio::test]
async fn a_failed_mark_sent_keeps_the_send_successful() {
    let f = fx();
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.fail_on("UPDATE", "drafts");
    f.state().searches.push_back(Ok(vec![9]));
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(true));
    assert_eq!(result_json(&o.result)["draft_marked_sent"], json!(false));
    assert_eq!(
        o.summary,
        with_note(
            UiMessage::new(Code::Sent).with("n", 1),
            Code::DraftNotMarkedSent
        )
    );
    assert_eq!(f.sends().len(), 1);
}

#[tokio::test]
async fn blocked_recipients_without_a_saved_draft_name_the_addresses() {
    let f = fx();
    f.db.write(|c| {
        c.execute("UPDATE folders SET role = NULL WHERE id = ?1", [f.drafts])?;
        Ok(())
    })
    .unwrap();
    let r = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["evil@x.com", "me@x.de"], &[], &[])),
            &f.g(),
        )
        .await;
    assert_eq!(
        r,
        Err(ActionRefusal::BlockedDraftNotSaved {
            blocked: vec!["evil@x.com".into()],
            reason: Box::new(ActionRefusal::NoFolder("drafts")),
        })
    );
    assert!(f.sends().is_empty());
}

#[tokio::test]
async fn flags_undo_after_a_uidvalidity_change_is_refused() {
    let f = fx();
    let o = f
        .svc
        .set_flags(f.msg, Some(true), None, &f.g())
        .await
        .unwrap();
    let id = f.log("set_flags", &o);
    f.db.write(|c| folders::set_state(c, f.inbox, 99, None, 0))
        .unwrap();
    assert_eq!(
        f.svc.undo(id, now_ts()).await,
        Err(ActionRefusal::FolderChanged)
    );
    assert_eq!(f.calls().len(), 1, "no flag change sent: {:?}", f.calls());
    assert_eq!(f.changes(), vec![f.acc, f.acc]);
}

#[tokio::test]
async fn a_draft_edited_to_a_disallowed_recipient_is_not_sent() {
    let f = fx();
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.db.write(|c| {
        c.execute(
            "UPDATE drafts SET bcc_json = '[\"spy@evil.com\"]' WHERE id = ?1",
            [id],
        )?;
        Ok(())
    })
    .unwrap();
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert_eq!(result_json(&o.result)["sent"], json!(false));
    assert_eq!(
        result_json(&o.result)["blocked_recipients"],
        json!(["spy@evil.com"])
    );
    assert!(f.sends().is_empty());
}

#[tokio::test]
async fn move_undo_searches_when_the_target_uidvalidity_changed() {
    let f = fx();
    f.state().moves.push_back(Ok(Some((6, 77))));
    let o = f.svc.move_to(f.msg, None, f.other, &f.g()).await.unwrap();
    let id = f.log("move_email", &o);
    f.db.write(|c| folders::set_state(c, f.other, 60, None, 0))
        .unwrap();
    f.state().searches.push_back(Ok(vec![5]));
    f.svc.undo(id, now_ts()).await.unwrap();
    assert_eq!(
        &f.calls()[1..],
        &[
            "search Projekte 60 <orig@y.com>",
            "move Projekte 60 5 -> INBOX"
        ]
    );
}

// ------------------------------------------- agent drafts: unread, optional keyword

impl Fx {
    fn agent_keyword(&self, k: Option<&str>) {
        self.db
            .write(|c| accounts::set_agent_keyword(c, self.acc, k))
            .unwrap();
    }

    fn appended(&self) -> Vec<(String, Vec<String>)> {
        self.state()
            .appended
            .iter()
            .map(|(f, fl, _)| (f.clone(), fl.clone()))
            .collect()
    }

    fn appends_made(&self) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.starts_with("append"))
            .count()
    }
}

fn sent_of(r: &SendResult) -> &crate::actions::results::MailSent {
    match r {
        SendResult::Sent(s) => s,
        other => panic!("not sent: {other:?}"),
    }
}

fn not_sent_of(r: &SendResult) -> &crate::actions::results::NotSent {
    match r {
        SendResult::NotSent(n) => n,
        other => panic!("sent: {other:?}"),
    }
}

#[tokio::test]
async fn drafts_are_appended_unread() {
    let f = fx();
    let o = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::DraftCreated));
    assert!(o.result.get("agent_keyword").is_none());
    let r = f
        .svc
        .reply_draft(f.msg, "ok", false, SignatureChoice::None, None, &f.g())
        .await
        .unwrap();
    assert_eq!(r.summary, UiMessage::new(Code::ReplyDraftCreated));
    assert!(r.result.get("agent_keyword").is_none());
    assert_eq!(
        f.appended(),
        vec![
            ("Entwürfe".to_string(), vec!["\\Draft".to_string()]),
            ("Entwürfe".to_string(), vec!["\\Draft".to_string()]),
        ]
    );
}

#[tokio::test]
async fn a_keyword_marks_drafts_and_the_sent_copy() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    let o = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert_eq!(o.result["agent_keyword"], json!("set"));
    assert_eq!(o.summary, UiMessage::new(Code::DraftCreated));
    assert_eq!(f.appended()[0].1, vec!["\\Draft", "Agent"]);
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(
        f.appended()[1],
        (
            "Gesendet".to_string(),
            vec!["\\Seen".to_string(), "Agent".to_string()]
        )
    );
    let s = sent_of(&o.result);
    assert_eq!(s.sent_copy, SentCopy::Saved);
    assert_eq!(s.agent_keyword, Some(AgentKeyword::Set));
    assert_eq!(o.summary, UiMessage::new(Code::Sent).with("n", 1));
}

#[tokio::test]
async fn a_refused_keyword_saves_the_draft_without_it() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    f.state().reject_keywords = true;
    let o = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    {
        let st = f.state();
        assert_eq!(st.appended.len(), 1);
        assert_eq!(st.appended[0].1, vec!["\\Draft"]);
    }
    assert_eq!(
        f.calls().iter().filter(|c| *c == "append Entwürfe").count(),
        2
    );
    assert_eq!(o.result["agent_keyword"], json!("failed"));
    assert!(o.result["draft_id"].is_number());
    assert_eq!(
        o.summary,
        with_note(UiMessage::new(Code::DraftCreated), Code::AgentKeywordFailed)
    );
}

#[tokio::test]
async fn a_refused_keyword_saves_the_sent_copy_without_it() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    f.state().reject_keywords = true;
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    let s = sent_of(&o.result);
    assert_eq!(s.sent_copy, SentCopy::Saved);
    assert_eq!(s.agent_keyword, Some(AgentKeyword::Failed));
    assert_eq!(
        f.appended(),
        vec![("Gesendet".to_string(), vec!["\\Seen".to_string()])]
    );
    assert_eq!(
        o.summary,
        with_note(
            UiMessage::new(Code::Sent).with("n", 1),
            Code::AgentKeywordFailed
        )
    );
}

#[tokio::test]
async fn a_refusal_for_another_reason_is_reported_after_one_retry() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    for text in ["NO first", "NO [OVERQUOTA] second"] {
        f.state()
            .appends
            .push_back(Err(ActionError::Rejected(text.into())));
    }
    let r = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await;
    assert!(
        matches!(&r, Err(ActionRefusal::Rejected(t)) if t == "NO [OVERQUOTA] second"),
        "{r:?}"
    );
    assert_eq!(f.appends_made(), 2);
    let n: i64 =
        f.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM drafts", [], |r| r.get(0))?))
            .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_broken_connection_is_not_retried() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    f.state()
        .appends
        .push_back(Err(ActionError::Connection("reset".into())));
    let r = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await;
    assert!(r.is_err(), "{r:?}");
    assert_eq!(f.appends_made(), 1);
}

#[tokio::test]
async fn a_blocked_send_saves_a_marked_unread_draft() {
    let f = fx();
    f.allow("@firma.at");
    f.agent_keyword(Some("Agent"));
    let blocked = || SendRequest::New(mail(f.acc, &["evil@x.com"], &[], &[]));
    let o = f.svc.send(blocked(), &f.g()).await.unwrap();
    assert_eq!(
        f.appended()[0],
        (
            "Entwürfe".to_string(),
            vec!["\\Draft".to_string(), "Agent".to_string()]
        )
    );
    assert_eq!(
        not_sent_of(&o.result).agent_keyword,
        Some(AgentKeyword::Set)
    );
    assert_eq!(o.summary, blocked_summary(Code::DraftCreated));

    f.state().reject_keywords = true;
    let o = f.svc.send(blocked(), &f.g()).await.unwrap();
    assert_eq!(f.appended()[1].1, vec!["\\Draft"]);
    assert_eq!(
        not_sent_of(&o.result).agent_keyword,
        Some(AgentKeyword::Failed)
    );
    assert_eq!(
        o.summary,
        with_note(
            blocked_summary(Code::DraftCreated),
            Code::AgentKeywordFailed
        )
    );
}

#[tokio::test]
async fn sending_a_marked_draft_removes_it_and_marks_the_copy() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    let id = d.result["draft_id"].as_i64().unwrap();
    f.state().search_hits.insert("Entwürfe".into(), vec![5]);
    let o = f.svc.send(SendRequest::DraftId(id), &f.g()).await.unwrap();
    assert!(f.calls().contains(&"remove Entwürfe 4 5".to_string()));
    assert_eq!(
        f.appended().last().unwrap(),
        &(
            "Gesendet".to_string(),
            vec!["\\Seen".to_string(), "Agent".to_string()]
        )
    );
    assert_eq!(result_json(&o.result)["draft_removed"], json!(true));
    assert_eq!(sent_of(&o.result).agent_keyword, Some(AgentKeyword::Set));
}

#[tokio::test]
async fn an_empty_keyword_adds_nothing() {
    let f = fx();
    f.agent_keyword(Some("Agent"));
    f.agent_keyword(None);
    let d = f
        .svc
        .create_draft(mail(f.acc, &["me@x.de"], &[], &[]), &f.g())
        .await
        .unwrap();
    assert!(d.result.get("agent_keyword").is_none());
    let o = f
        .svc
        .send(
            SendRequest::New(mail(f.acc, &["me@x.de"], &[], &[])),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(sent_of(&o.result).agent_keyword, None);
    assert!(result_json(&o.result).get("agent_keyword").is_none());
    assert_eq!(
        f.appended()
            .into_iter()
            .map(|(_, fl)| fl)
            .collect::<Vec<_>>(),
        vec![vec!["\\Draft"], vec!["\\Seen"]]
    );
}

#[path = "service_forward_tests.rs"]
mod forward;

#[path = "service_processed_tests.rs"]
mod processed;

#[path = "service_style_tests.rs"]
mod style;

#[path = "service_gmail_tests.rs"]
mod gmail;
