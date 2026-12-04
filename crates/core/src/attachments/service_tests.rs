//! Tests of the attachment service against the fake IMAP connector.

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use super::*;
use crate::actions::imap_actions::{ActionError, Caps};
use crate::actions::service::ActionService;
use crate::actions::testing::{FakeImapConnector, FakeImapState, FakeSmtp, SharedFakeImap};
use crate::attachments::extract::{extract_text, kind_of, DocKind, ExtractError};
use crate::db::accounts::{self, NewAccount};
use crate::db::attachments::{self, AttachmentStatus};
use crate::db::folders::{self, FolderRole};
use crate::db::messages::{self, NewMessage};
use crate::db::{chunks, queue};
use crate::mail::model::PartInfo;
use crate::secrets::{MemoryStore, SecretStore};
use crate::Db;

const PW: &str = "geheim";

struct Fx {
    svc: AttachmentService,
    db: Db,
    imap: SharedFakeImap,
    acc: i64,
    /// The agent's level for `acc`.
    level: u8,
    msg: i64,
    save: PathBuf,
    _tmp: tempfile::TempDir,
}

fn fx(level: u8) -> Fx {
    let db = Db::open_in_memory().unwrap();
    let (acc, msg) = db
        .write(|c| {
            let acc = accounts::insert(
                c,
                &NewAccount {
                    address: "me@x.de".into(),
                    imap_host: "imap.x.de".into(),
                    imap_port: 993,
                    imap_security: accounts::ImapSecurity::Tls,
                    username: "me@x.de".into(),
                    smtp: None,
                },
                1,
            )?;
            let folder = |path: &str, role: Option<FolderRole>, uv: u32| {
                let id = folders::upsert(c, acc, path, role).unwrap();
                folders::set_state(c, id, uv, None, 0).unwrap();
                id
            };
            let inbox = folder("INBOX", Some(FolderRole::Inbox), 1);
            folder("Archiv", Some(FolderRole::Archive), 2);
            folder("Papierkorb", Some(FolderRole::Trash), 3);
            let (msg, _) = messages::upsert_message(
                c,
                &NewMessage {
                    message_key: "k1".into(),
                    message_id_header: Some("<orig@y.com>".into()),
                    from: None,
                    to: vec![],
                    cc: vec![],
                    subject: Some("Rechnung".into()),
                    date: Some(1_700_000_000),
                    in_reply_to: None,
                    references: None,
                },
                1,
            )?;
            messages::upsert_location(c, msg, inbox, 10, &[], &[])?;
            Ok((acc, msg))
        })
        .unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set_password(acc, PW).unwrap();
    let imap: SharedFakeImap = Arc::new(StdMutex::new(FakeImapState {
        expected_password: Some(PW.into()),
        caps: Caps::default(),
        ..FakeImapState::default()
    }));
    let actions = Arc::new(ActionService::new(
        db.clone(),
        secrets,
        Arc::new(FakeImapConnector(imap.clone())),
        Arc::new(FakeSmtp::default()),
        Arc::new(|_| {}),
    ));
    let tmp = tempfile::tempdir().unwrap();
    let cache = AttachmentCache::new(tmp.path().join("attachment-cache"), Arc::new(|| 1_000_000));
    let save = tmp.path().join("Downloads").join("Mailbrain");
    let s = save.clone();
    let svc = AttachmentService::new(db.clone(), actions, cache, Arc::new(move || s.clone()));
    Fx {
        svc,
        db,
        imap,
        acc,
        level,
        msg,
        save,
        _tmp: tmp,
    }
}

impl Fx {
    /// The grants of an agent with the fixture's level for its account.
    fn g(&self) -> Grants {
        self.g_at(self.level)
    }

    fn g_at(&self, level: u8) -> Grants {
        Grants::Client {
            client_id: 1,
            levels: [(self.acc, level)].into(),
        }
    }

    /// Adds an attachment row (status from type and size, like the sync) and returns its id.
    fn attach(&self, part: &str, name: &str, mime: &str, encoding: Option<&str>, size: u32) -> i64 {
        let (msg, part_s) = (self.msg, part.to_string());
        let p = PartInfo {
            part: part.into(),
            mime_type: mime.into(),
            charset: None,
            encoding: encoding.map(str::to_string),
            size,
            filename: Some(name.into()),
            is_attachment: true,
            disposition: None,
        };
        self.db
            .write(|c| {
                attachments::sync_for_message(
                    c,
                    msg,
                    &[p],
                    Some(1_700_000_000),
                    u64::MAX,
                    |m, f| kind_of(m, f).is_some(),
                )?;
                Ok(c.query_row(
                    "SELECT id FROM attachments WHERE message_id = ?1 AND part = ?2",
                    rusqlite::params![msg, part_s],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    fn serve(&self, folder: &str, uid: u32, part: &str, bytes: &[u8]) {
        self.imap
            .lock()
            .unwrap()
            .parts
            .insert((folder.into(), uid, part.into()), bytes.to_vec());
    }

    fn row(&self, id: i64) -> attachments::Attachment {
        self.db.read(|c| attachments::get(c, id)).unwrap().unwrap()
    }

    fn connects(&self) -> usize {
        self.imap.lock().unwrap().connects
    }

    fn calls(&self) -> Vec<String> {
        self.imap.lock().unwrap().calls.clone()
    }

    fn set_status(&self, id: i64, s: AttachmentStatus) {
        self.db
            .write(|c| attachments::set_status(c, id, s))
            .unwrap();
    }
}

fn queued(db: &Db, id: i64, stage: &str) -> bool {
    db.read(|c| {
        Ok(c.query_row(
            "SELECT COUNT(*) FROM index_queue
             WHERE object_type = 'attachment' AND object_id = ?1 AND stage = ?2",
            rusqlite::params![id, stage],
            |r| r.get::<_, i64>(0),
        )? > 0)
    })
    .unwrap()
}

// ---------------------------------------------------------------- get_text

#[tokio::test]
async fn done_text_is_paged_without_a_connection() {
    let f = fx(1);
    let id = f.attach("2", "notiz.txt", "text/plain", None, 10);
    f.db.write(|c| attachments::set_done(c, id, "Hallo Welt", Some("h"), 1))
        .unwrap();
    let t = f.svc.get_text(id, 6, 3, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Wel"));
    assert_eq!((t.offset, t.truncated, t.total_chars), (6, true, 10));
    assert_eq!(t.note, None);
    assert_eq!(
        t.attachment,
        AttachmentInfo {
            id,
            message_id: f.msg,
            filename: Some("notiz.txt".into()),
            mime_type: "text/plain".into(),
            size: 10,
            status: AttachmentStatus::Done,
            inline: false,
        }
    );
    let all = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(
        (all.text.as_deref(), all.truncated),
        (Some("Hallo Welt"), false)
    );
    assert_eq!(f.connects(), 0);
}

#[tokio::test]
async fn pending_is_fetched_extracted_and_stored_then_served_offline() {
    let f = fx(1);
    // base64 of "Hallo Anhang"
    let id = f.attach("2", "notiz.txt", "text/plain", Some("base64"), 18);
    f.serve("INBOX", 10, "2", b"SGFsbG8gQW5oYW5n\r\n");
    assert!(queued(&f.db, id, "extract"));
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Hallo Anhang"));
    assert_eq!(t.attachment.status, AttachmentStatus::Done);
    assert_eq!(t.note, None);
    assert_eq!(f.calls(), ["fetch_part INBOX 1 10 2"]);
    {
        let s = f.imap.lock().unwrap();
        assert_eq!((s.connects, s.logouts), (1, 1));
    }
    // stored like the background stage does: text, chunks, embed queued, extract done
    let row = f.row(id);
    assert_eq!(row.status, AttachmentStatus::Done);
    assert_eq!(row.text.as_deref(), Some("Hallo Anhang"));
    assert_eq!(row.content_hash.as_ref().map(String::len), Some(64));
    let ch = f.db.read(|c| chunks::for_attachment(c, id)).unwrap();
    assert_eq!(ch.len(), 1);
    assert!(ch[0]
        .context
        .starts_with("Anhang: notiz.txt | Betreff: Rechnung"));
    assert!(!queued(&f.db, id, "extract"));
    assert!(queued(&f.db, id, "embed"));
    // a second call and a save need no connection
    let again = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(again.text.as_deref(), Some("Hallo Anhang"));
    let path = f.svc.save(id, &f.g()).await;
    assert_eq!(f.connects(), 1);
    assert!(path.is_err(), "level 1 cannot save");
}

#[tokio::test]
async fn skipped_type_and_failed_give_a_note_without_a_connection() {
    let f = fx(3);
    let img = f.attach("2", "bild.png", "image/png", None, 10);
    assert_eq!(f.row(img).status, AttachmentStatus::SkippedType);
    let t = f.svc.get_text(img, 0, 100, &f.g()).await.unwrap();
    assert_eq!((t.text, t.note), (None, Some(NOTE_UNSUPPORTED)));
    assert_eq!(t.attachment.status, AttachmentStatus::SkippedType);

    let bad = f.attach("3", "kaputt.pdf", "application/pdf", None, 10);
    f.set_status(bad, AttachmentStatus::Failed);
    let t = f.svc.get_text(bad, 0, 100, &f.g()).await.unwrap();
    assert_eq!((t.text, t.note), (None, Some(NOTE_FAILED)));
    assert_eq!(f.connects(), 0);
}

#[tokio::test]
async fn skipped_size_is_extracted_on_demand_up_to_the_save_limit() {
    let f = fx(1);
    let id = f.attach("2", "gross.txt", "text/plain", None, 5);
    f.set_status(id, AttachmentStatus::SkippedSize);
    f.serve("INBOX", 10, "2", b"Gross");
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Gross"));
    assert_eq!(f.row(id).status, AttachmentStatus::Done);

    let huge = f.attach("3", "riesig.txt", "text/plain", None, 200 * 1024 * 1024);
    f.set_status(huge, AttachmentStatus::SkippedSize);
    assert_eq!(
        f.svc.get_text(huge, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::TooLarge)
    );
    assert_eq!(f.connects(), 1);
}

#[tokio::test]
async fn moved_mail_is_found_by_message_id_in_another_folder() {
    let f = fx(1);
    let id = f.attach("2", "notiz.txt", "text/plain", None, 9);
    // gone from INBOX 10; now Archiv 55
    f.serve("Archiv", 55, "2", b"Verschoben");
    f.imap
        .lock()
        .unwrap()
        .search_hits
        .insert("Archiv".into(), vec![55]);
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Verschoben"));
    let calls = f.calls();
    assert_eq!(calls[0], "fetch_part INBOX 1 10 2");
    assert!(
        calls.contains(&"search Archiv 2 <orig@y.com>".to_string()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"fetch_part Archiv 2 55 2".to_string()),
        "{calls:?}"
    );
    // trash is not synced, so not searched
    assert!(!calls.iter().any(|c| c.contains("Papierkorb")), "{calls:?}");
    let s = f.imap.lock().unwrap();
    assert_eq!((s.connects, s.logouts), (1, 1));
}

#[tokio::test]
async fn deleted_mail_is_gone_while_stored_text_still_works_offline() {
    let f = fx(3);
    let pending = f.attach("2", "weg.txt", "text/plain", None, 9);
    assert_eq!(
        f.svc.get_text(pending, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::Gone)
    );
    assert_eq!(
        f.svc.save(pending, &f.g()).await,
        Err(AttachmentRefusal::Gone)
    );
    assert_eq!(f.row(pending).status, AttachmentStatus::Pending);
    {
        let s = f.imap.lock().unwrap();
        assert_eq!(s.connects, s.logouts);
    }
    let done = f.attach("3", "da.txt", "text/plain", None, 9);
    f.db.write(|c| attachments::set_done(c, done, "Gespeichert", None, 1))
        .unwrap();
    // even with the server unreachable
    f.imap.lock().unwrap().connect_error = Some(ActionError::Connection("x".into()));
    let t = f.svc.get_text(done, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Gespeichert"));
}

#[tokio::test]
async fn connection_and_login_errors_are_mapped() {
    let f = fx(1);
    let id = f.attach("2", "a.txt", "text/plain", None, 9);
    f.imap.lock().unwrap().connect_error = Some(ActionError::Connection("x".into()));
    assert_eq!(
        f.svc.get_text(id, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::Connection)
    );
    f.imap.lock().unwrap().connect_error = Some(ActionError::Auth);
    assert_eq!(
        f.svc.get_text(id, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::Auth)
    );
    assert_eq!(
        f.svc.get_text(9999, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::NotFound)
    );
}

#[tokio::test]
async fn message_id_fallback_skips_a_hit_without_the_part() {
    let f = fx(1);
    let id = f.attach("2", "notiz.txt", "text/plain", None, 9);
    {
        let mut s = f.imap.lock().unwrap();
        // Archiv 40 matches the Message-ID but has no part 2; INBOX 77 has it
        s.uids.insert(("Archiv".into(), 40));
        s.search_hits.insert("Archiv".into(), vec![40]);
        s.search_hits.insert("INBOX".into(), vec![77]);
    }
    f.serve("INBOX", 77, "2", b"Gefunden");
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Gefunden"));
    let calls = f.calls();
    assert!(
        calls.contains(&"fetch_part Archiv 2 40 2".to_string()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"fetch_part INBOX 1 77 2".to_string()),
        "{calls:?}"
    );
}

fn refusing(kind: DocKind, b: &[u8], cs: Option<&str>) -> Result<String, ExtractError> {
    if b.starts_with(b"BAD") {
        return Err(ExtractError::Unreadable);
    }
    extract_text(kind, b, cs)
}

#[tokio::test]
async fn unreadable_skipped_size_is_failed_at_once() {
    let mut f = fx(1);
    f.svc.extractor = refusing;
    let id = f.attach("2", "gross.txt", "text/plain", None, 9);
    f.set_status(id, AttachmentStatus::SkippedSize);
    f.serve("INBOX", 10, "2", b"BAD bytes");
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!((t.text, t.note), (None, Some(NOTE_FAILED)));
    assert_eq!(t.attachment.status, AttachmentStatus::Failed);
    assert_eq!(f.row(id).status, AttachmentStatus::Failed);
    // not fetched or parsed again
    let again = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(again.note, Some(NOTE_FAILED));
    assert_eq!(f.connects(), 1);
}

#[tokio::test]
async fn unreadable_pending_is_charged_like_the_stage_does() {
    let mut f = fx(1);
    f.svc.extractor = refusing;
    let id = f.attach("2", "kaputt.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "2", b"BAD bytes");
    let attempts = |f: &Fx| {
        f.db.read(|c| queue::attempts(c, "attachment", id, queue::STAGE_EXTRACT))
            .unwrap()
    };
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.note, Some(NOTE_FAILED));
    assert_eq!(t.attachment.status, AttachmentStatus::Pending);
    assert_eq!(attempts(&f), Some(1));
    for _ in 1..queue::MAX_ATTEMPTS {
        f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    }
    assert_eq!(attempts(&f), Some(queue::MAX_ATTEMPTS));
    assert_eq!(f.row(id).status, AttachmentStatus::Failed);
}

fn blocker(_: DocKind, _: &[u8], _: Option<&str>) -> Result<String, ExtractError> {
    std::thread::sleep(Duration::from_millis(1500));
    Ok("spät".into())
}

#[tokio::test]
async fn a_crash_during_on_demand_extraction_counts_as_an_attempt() {
    let mut f = fx(1);
    f.svc.extractor = blocker;
    f.svc.extract_timeout = Duration::from_secs(60);
    let pending = f.attach("2", "toedlich.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "2", b"KILLER pending bytes");
    // Dropping the call mid-extraction leaves the database as a crash would.
    let r = tokio::time::timeout(
        Duration::from_millis(400),
        f.svc.get_text(pending, 0, 100, &f.g()),
    )
    .await;
    assert!(r.is_err());
    let attempts =
        f.db.read(|c| queue::attempts(c, "attachment", pending, queue::STAGE_EXTRACT))
            .unwrap();
    assert_eq!(attempts, Some(1));
    // a pending row without a queue entry gets one for the attempt
    let stranded = f.attach("3", "ohne.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "3", b"KILLER stranded bytes");
    f.db.write(|c| queue::complete(c, "attachment", stranded, queue::STAGE_EXTRACT))
        .unwrap();
    let r = tokio::time::timeout(
        Duration::from_millis(400),
        f.svc.get_text(stranded, 0, 100, &f.g()),
    )
    .await;
    assert!(r.is_err());
    let attempts =
        f.db.read(|c| queue::attempts(c, "attachment", stranded, queue::STAGE_EXTRACT))
            .unwrap();
    assert_eq!(attempts, Some(1));
    // skipped_size gets one on-demand attempt: a crash leaves it failed
    let big = f.attach("4", "gross.txt", "text/plain", None, 9);
    f.set_status(big, AttachmentStatus::SkippedSize);
    f.serve("INBOX", 10, "4", b"KILLER big bytes");
    let r = tokio::time::timeout(
        Duration::from_millis(400),
        f.svc.get_text(big, 0, 100, &f.g()),
    )
    .await;
    assert!(r.is_err());
    assert_eq!(f.row(big).status, AttachmentStatus::Failed);
}

fn sleeper(_: DocKind, b: &[u8], cs: Option<&str>) -> Result<String, ExtractError> {
    if b.starts_with(b"SLOW") {
        std::thread::sleep(Duration::from_secs(3));
    }
    extract_text(DocKind::Text, b, cs)
}

#[tokio::test]
async fn hung_on_demand_extraction_is_final() {
    let mut f = fx(1);
    f.svc.extractor = sleeper;
    f.svc.extract_timeout = Duration::from_millis(50);
    let id = f.attach("2", "haengt.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "2", b"SLOW service unique bytes");
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!((t.text, t.note), (None, Some(NOTE_FAILED)));
    assert_eq!(t.attachment.status, AttachmentStatus::Failed);
    assert_eq!(f.row(id).status, AttachmentStatus::Failed);
    assert!(!queued(&f.db, id, "extract"));
}

#[tokio::test]
async fn paused_extraction_answers_with_a_note_and_charges_nothing() {
    let mut f = fx(1);
    // as if MAX_HUNG_THREADS extraction threads hung
    f.svc.max_hung = 0;
    let id = f.attach("2", "notiz.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "2", b"Inhalt");
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!((t.text, t.note), (None, Some(NOTE_PAUSED)));
    assert_eq!(f.row(id).status, AttachmentStatus::Pending);
    assert_eq!(
        f.db.read(|c| queue::attempts(c, "attachment", id, queue::STAGE_EXTRACT))
            .unwrap(),
        Some(0)
    );
    assert_eq!(f.connects(), 0);
    // stored text is still served
    f.db.write(|c| attachments::set_done(c, id, "Gespeichert", None, 1))
        .unwrap();
    let t = f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    assert_eq!(t.text.as_deref(), Some("Gespeichert"));
    assert!(NOTE_PAUSED.contains("restart the Mailbrain app"));
}

#[tokio::test]
async fn a_hung_extraction_is_counted_until_its_thread_ends() {
    let mut f = fx(1);
    f.svc.extractor = sleeper;
    f.svc.extract_timeout = Duration::from_millis(50);
    let id = f.attach("2", "haengt.txt", "text/plain", None, 9);
    f.serve("INBOX", 10, "2", b"SLOW counted unique bytes");
    let before = run::hung_threads();
    f.svc.get_text(id, 0, 100, &f.g()).await.unwrap();
    // other tests may add or end hung threads meanwhile; this one is still running
    assert!(run::hung_threads() >= 1, "{before}");
}

// ---------------------------------------------------------------- save

#[tokio::test]
async fn save_writes_into_the_target_folder_and_never_overwrites() {
    let f = fx(2);
    let id = f.attach("2", "Rechnung.pdf", "application/pdf", None, 7);
    f.serve("INBOX", 10, "2", b"PDFDATA");
    let saved = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(saved.renamed, Renamed::No);
    let first = saved.path;
    assert_eq!(first, f.save.join("Rechnung.pdf"));
    assert!(first.is_absolute());
    assert_eq!(std::fs::read(&first).unwrap(), b"PDFDATA");
    // the second save is a cache hit and gets " (2)"
    let second = f.svc.save(id, &f.g()).await.unwrap().path;
    assert_eq!(second, f.save.join("Rechnung (2).pdf"));
    assert_eq!(std::fs::read(&second).unwrap(), b"PDFDATA");
    assert_eq!(f.connects(), 1);
    // a file the user put there is kept
    std::fs::write(f.save.join("Rechnung (3).pdf"), b"eigene Datei").unwrap();
    let fourth = f.svc.save(id, &f.g()).await.unwrap().path;
    assert_eq!(fourth, f.save.join("Rechnung (4).pdf"));
    assert_eq!(
        std::fs::read(f.save.join("Rechnung (3).pdf")).unwrap(),
        b"eigene Datei"
    );
    // saving does not extract
    assert_eq!(f.row(id).status, AttachmentStatus::Pending);
}

#[cfg(windows)]
#[tokio::test]
async fn saved_files_carry_the_mark_of_the_web() {
    let f = fx(2);
    let id = f.attach("2", "Rechnung.pdf", "application/pdf", None, 7);
    f.serve("INBOX", 10, "2", b"PDFDATA");
    let path = f.svc.save(id, &f.g()).await.unwrap().path;
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mark = std::fs::read_to_string(PathBuf::from(stream)).unwrap();
    assert!(mark.contains("ZoneId=3"), "{mark}");
    assert!(mark.starts_with("[ZoneTransfer]"), "{mark}");
    // the file itself is unchanged
    assert_eq!(std::fs::read(&path).unwrap(), b"PDFDATA");
}

#[tokio::test]
async fn save_decodes_the_transfer_encoding() {
    let f = fx(2);
    let id = f.attach("2", "notiz.txt", "text/plain", Some("base64"), 18);
    f.serve("INBOX", 10, "2", b"SGFsbG8gQW5oYW5n\r\n");
    let p = f.svc.save(id, &f.g()).await.unwrap().path;
    assert_eq!(std::fs::read(p).unwrap(), b"Hallo Anhang");
}

#[tokio::test]
async fn saving_an_attachment_with_broken_base64_is_refused() {
    let f = fx(2);
    let id = f.attach("2", "notiz.txt", "text/plain", Some("base64"), 9);
    f.serve("INBOX", 10, "2", b"SGVs*bG8=");
    assert_eq!(f.svc.save(id, &f.g()).await, Err(AttachmentRefusal::Failed));
    // nothing written, nothing cached
    assert!(!f.save.exists() || std::fs::read_dir(&f.save).unwrap().next().is_none());
    assert!(f.svc.cache().get(id).is_none());
}

#[tokio::test]
async fn hostile_file_names_stay_inside_the_target_folder() {
    let f = fx(2);
    for (i, name) in [
        "..\\..\\Windows\\evil.exe",
        "../../etc/passwd",
        "CON.pdf",
        "a/b.pdf",
    ]
    .iter()
    .enumerate()
    {
        let part = (i + 2).to_string();
        let id = f.attach(&part, name, "application/octet-stream", None, 1);
        f.serve("INBOX", 10, &part, b"x");
        let p = f.svc.save(id, &f.g()).await.unwrap().path;
        assert_eq!(p.parent(), Some(f.save.as_path()), "{name}");
    }
}

#[tokio::test]
async fn attachment_save_needs_pair_level() {
    let f = fx(1);
    let id = f.attach("2", "Rechnung.pdf", "application/pdf", None, 7);
    f.serve("INBOX", 10, "2", b"PDFDATA");
    assert_eq!(
        f.svc.save(id, &f.g()).await,
        Err(AttachmentRefusal::Permission { needed: 2, have: 1 })
    );
    assert_eq!(f.connects(), 0);
    assert!(!f.save.exists());
    // the grants are read at call time
    assert!(f.svc.save(id, &f.g_at(2)).await.is_ok());
}

#[tokio::test]
async fn an_ungranted_attachment_is_not_found() {
    let f = fx(3);
    let id = f.attach("2", "Rechnung.pdf", "application/pdf", None, 7);
    f.serve("INBOX", 10, "2", b"PDFDATA");
    let nobody = Grants::Client {
        client_id: 1,
        levels: Default::default(),
    };
    assert_eq!(
        f.svc.save(id, &nobody).await,
        Err(AttachmentRefusal::NotFound)
    );
    assert_eq!(
        f.svc.get_text(id, 0, 100, &nobody).await,
        Err(AttachmentRefusal::NotFound)
    );
    // exactly like an id that does not exist
    assert_eq!(
        f.svc.save(9999, &nobody).await,
        Err(AttachmentRefusal::NotFound)
    );
    assert_eq!(f.connects(), 0);
    assert!(!f.save.exists());
    // the app (unrestricted) is never limited
    assert!(f.svc.save(id, &Grants::Unrestricted).await.is_ok());
}

#[tokio::test]
async fn a_mail_without_locations_is_not_found_for_an_agent_and_gone_for_the_app() {
    let f = fx(3);
    let id = f.attach("2", "weg.txt", "text/plain", None, 9);
    let msg = f.msg;
    f.db.write(|c| {
        c.execute("DELETE FROM message_locations WHERE message_id = ?1", [msg])?;
        Ok(())
    })
    .unwrap();
    // an agent, even with full access to the mail's former mailbox: like an unknown id
    assert_eq!(
        f.svc.save(id, &f.g()).await,
        Err(AttachmentRefusal::NotFound)
    );
    assert_eq!(
        f.svc.get_text(id, 0, 100, &f.g()).await,
        Err(AttachmentRefusal::NotFound)
    );
    // the app sees the attachment, but there is no server copy left to fetch
    assert_eq!(
        f.svc.save(id, &Grants::Unrestricted).await,
        Err(AttachmentRefusal::Gone)
    );
    assert_eq!(
        f.svc.get_text(id, 0, 100, &Grants::Unrestricted).await,
        Err(AttachmentRefusal::Gone)
    );
    assert_eq!(f.connects(), 0);
    assert!(!f.save.exists());
}

#[tokio::test]
async fn too_large_attachments_are_refused_before_connecting() {
    let f = fx(2);
    let id = f.attach(
        "2",
        "riesig.zip",
        "application/zip",
        None,
        200 * 1024 * 1024,
    );
    assert_eq!(
        f.svc.save(id, &f.g()).await,
        Err(AttachmentRefusal::TooLarge)
    );
    assert_eq!(f.connects(), 0);
    // larger on the server than announced
    let id = f.attach("3", "klein.zip", "application/zip", None, 4);
    f.imap.lock().unwrap().parts.insert(
        ("INBOX".into(), 10, "3".into()),
        vec![0; (SAVE_MAX_BYTES + 1) as usize],
    );
    assert_eq!(
        f.svc.save(id, &f.g()).await,
        Err(AttachmentRefusal::TooLarge)
    );
    assert!(!f.save.join("klein.zip").exists());
}

// ---------------------------------------------------------------- file names

fn inside(dir: &Path, name: &str) {
    let p = dir.join(name);
    assert!(p.starts_with(dir), "{name}");
    assert_eq!(p.parent(), Some(dir), "{name}");
    assert!(!name.contains(['/', '\\']), "{name}");
    assert!(!name.contains(".."), "{name}");
}

#[test]
fn safe_file_name_cases() {
    let dir = Path::new("C:\\Users\\x\\Downloads\\Mailbrain");
    let dotted = format!("{}.abcdefghijklmnopqrstuvwxyz", ". ".repeat(100));
    let cases: [(Option<&str>, &str); 12] = [
        (Some("..\\..\\Windows\\evil.exe"), "____Windows_evil.exe"),
        (Some("a/b.pdf"), "a_b.pdf"),
        (Some("CON.pdf"), "_CON.pdf"),
        (Some("nul"), "_nul"),
        (Some("Lpt9.txt"), "_Lpt9.txt"),
        (Some("a\u{7}b\tc.txt"), "a_b_c.txt"),
        (Some("  .pdf. "), ".pdf"),
        (Some("<a>:\"b|c?*.pdf"), "_a___b_c__.pdf"),
        (None, "anhang-7"),
        // shortened without a usable extension, then trimmed to nothing
        (Some(&dotted), "anhang-7"),
        // Unicode format chars (RTL override, zero width) cannot disguise the extension
        (Some("rechnung\u{202E}fdp.exe"), "rechnung_fdp.exe"),
        (Some("a\u{200B}b\u{2066}c\u{FEFF}.txt"), "a_b_c_.txt"),
    ];
    for (input, want) in cases {
        let got = safe_file_name(input, 7);
        assert_eq!(got, want, "{input:?}");
        inside(dir, &got);
    }
    for empty in ["", "   ", "...", " . . ", "..", "."] {
        assert_eq!(safe_file_name(Some(empty), 7), "anhang-7", "{empty:?}");
    }
    // COM10 and CONSOLE are no reserved names
    assert_eq!(safe_file_name(Some("COM10.txt"), 1), "COM10.txt");
    assert_eq!(safe_file_name(Some("console.txt"), 1), "console.txt");

    let long = format!("{}.pdf", "a".repeat(300));
    let got = safe_file_name(Some(&long), 7);
    assert!(got.ends_with(".pdf"), "{got}");
    assert_eq!(got.chars().count(), 150);
    inside(dir, &got);
    // multi-byte chars are counted as chars
    let long = format!("{}.xlsx", "ä".repeat(300));
    let got = safe_file_name(Some(&long), 7);
    assert!(
        got.ends_with(".xlsx") && got.chars().count() == 150,
        "{got}"
    );
}

#[test]
fn safe_save_name_applies_the_allowlist_after_sanitizing() {
    let dir = Path::new("C:\\Users\\x\\Downloads\\Mailbrain");
    for n in ["a.pdf", "A.PDF", "Bild.JpEg", "x.png", "a.pdf."] {
        let (got, renamed) = safe_save_name(Some(n), 7);
        assert!(!renamed, "{n}");
        assert_eq!(got, safe_file_name(Some(n), 7), "{n}");
    }
    assert_eq!(safe_save_name(Some("a.pdf "), 7), ("a.pdf".into(), false));
    let renamed = [
        ("rechnung.pdf.lnk", "rechnung.pdf.lnk.txt"),
        ("setup.exe", "setup.exe.txt"),
        ("x.url", "x.url.txt"),
        ("x.scf", "x.scf.txt"),
        ("x.hta", "x.hta.txt"),
        ("x.library-ms", "x.library-ms.txt"),
        ("desktop.ini", "desktop.ini.txt"),
        ("Thumbs.db", "Thumbs.db.txt"),
        ("autorun.inf", "autorun.inf.txt"),
        ("makro.docm", "makro.docm.txt"),
        ("seite.html", "seite.html.txt"),
        ("bild.svg", "bild.svg.txt"),
        ("README", "README.txt"),
        ("a.xml", "a.xml.txt"),
        ("a.7z", "a.7z.txt"),
        ("a.tar", "a.tar.txt"),
        ("x.tar.gz", "x.tar.gz.txt"),
        ("e\u{200B}xe", "e_xe.txt"),
        ("a.exe ", "a.exe.txt"),
        ("a\u{FF0E}exe", "a\u{FF0E}exe.txt"),
        ("a\u{3002}exe", "a\u{3002}exe.txt"),
        ("COM0", "_COM0.txt"),
        ("lpt0.pdf", "_lpt0.pdf"),
        ("a.exe.", "a.exe.txt"),
        ("a\u{2024}exe", "a\u{2024}exe.txt"),
        ("a.pdf\u{202E}.exe", "a.pdf_.exe.txt"),
        ("CONIN$", "_CONIN$.txt"),
        ("conout$.pdf", "_conout$.pdf"),
        ("COM\u{b9}.txt", "_COM\u{b9}.txt"),
        ("LPT\u{b3}", "_LPT\u{b3}.txt"),
    ];
    for (input, want) in renamed {
        let (got, was) = safe_save_name(Some(input), 7);
        assert_eq!(got, want, "{input:?}");
        // names that only got a reserved-name prefix keep their allowlisted extension
        assert_eq!(
            was,
            !input.to_lowercase().ends_with(".txt") && !input.ends_with(".pdf"),
            "{input:?}"
        );
        inside(dir, &got);
    }
    assert_eq!(safe_save_name(None, 7), ("anhang-7.txt".into(), true));
    // length: the sanitizing cut comes first, then the suffix still fits in 150 chars
    for ext in ["lnk", "exe", "docm"] {
        let long = format!("{}.{ext}", "a".repeat(300));
        let (got, was) = safe_save_name(Some(&long), 7);
        assert!(was && got.ends_with(&format!(".{ext}.txt")), "{got}");
        assert!(got.chars().count() <= 150, "{}", got.chars().count());
        inside(dir, &got);
    }
    let long = format!("{}.pdf", "ä".repeat(300));
    let (got, was) = safe_save_name(Some(&long), 7);
    assert!(!was && got.ends_with(".pdf") && got.chars().count() == 150);
    let edge = format!("{}.lnk", "b".repeat(146));
    let (got, _) = safe_save_name(Some(&edge), 7);
    assert!(
        got.chars().count() <= 150 && got.ends_with(".lnk.txt"),
        "{got}"
    );
}

#[tokio::test]
async fn save_appends_txt_to_unsafe_types_and_counts_before_the_last_extension() {
    let f = fx(2);
    let id = f.attach("2", "rechnung.pdf.lnk", "application/octet-stream", None, 1);
    f.serve("INBOX", 10, "2", b"x");
    let first = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(first.renamed, Renamed::UnsafeType);
    assert_eq!(first.path, f.save.join("rechnung.pdf.lnk.txt"));
    let second = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(second.renamed, Renamed::UnsafeType);
    assert_eq!(second.path, f.save.join("rechnung.pdf.lnk (2).txt"));
    assert_eq!(std::fs::read(&second.path).unwrap(), b"x");
}

fn no_mark(_: &Path) -> bool {
    false
}

#[cfg(windows)]
#[tokio::test]
async fn office_and_zip_files_keep_their_name_with_the_mark_of_the_web() {
    let f = fx(2);
    for (i, name) in ["a.doc", "b.xls", "c.ppt", "d.rtf", "e.ZIP"]
        .iter()
        .enumerate()
    {
        let part = (i + 2).to_string();
        let id = f.attach(&part, name, "application/octet-stream", None, 1);
        f.serve("INBOX", 10, &part, b"x");
        let saved = f.svc.save(id, &f.g()).await.unwrap();
        assert_eq!(saved.renamed, Renamed::No, "{name}");
        assert_eq!(saved.path, f.save.join(name));
        let mut stream = saved.path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        assert!(PathBuf::from(stream).exists(), "{name}");
    }
}

// Elsewhere mark-dependent types are saved as .txt up front (safe_save_name).
#[cfg(windows)]
#[tokio::test]
async fn a_failed_mark_renames_a_mark_dependent_file_to_txt() {
    let mut f = fx(2);
    f.svc.marker = no_mark;
    let id = f.attach("2", "a.doc", "application/msword", None, 1);
    f.serve("INBOX", 10, "2", b"x");
    // a file of the user is never overwritten
    std::fs::create_dir_all(&f.save).unwrap();
    std::fs::write(f.save.join("a.doc.txt"), b"eigene Datei").unwrap();
    let saved = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(saved.renamed, Renamed::Unmarked);
    assert_eq!(saved.path, f.save.join("a.doc (2).txt"));
    assert_eq!(std::fs::read(&saved.path).unwrap(), b"x");
    assert_eq!(
        std::fs::read(f.save.join("a.doc.txt")).unwrap(),
        b"eigene Datei"
    );
    assert!(!f.save.join("a.doc").exists());
    let again = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(again.path, f.save.join("a.doc (3).txt"));
    assert!(!f.save.join("a.doc").exists());
}

/// Stands in for a volume without hard links.
fn no_hard_links(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no hard links",
    ))
}

/// Another writer creates `a.doc.txt` right before the move into it.
fn race_first_target(dst: &Path) {
    if dst.file_name() == Some("a.doc.txt".as_ref()) && !dst.exists() {
        std::fs::write(dst, b"eigene Datei").unwrap();
    }
}

fn racing_link(src: &Path, dst: &Path) -> std::io::Result<()> {
    race_first_target(dst);
    std::fs::hard_link(src, dst)
}

fn racing_no_hard_links(src: &Path, dst: &Path) -> std::io::Result<()> {
    race_first_target(dst);
    no_hard_links(src, dst)
}

#[test]
fn rename_to_text_never_replaces_a_file_that_appears_meanwhile() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let links: [fn(&Path, &Path) -> std::io::Result<()>; 2] = [racing_link, racing_no_hard_links];
    for link in links {
        for f in std::fs::read_dir(d).unwrap().flatten() {
            std::fs::remove_file(f.path()).unwrap();
        }
        std::fs::write(d.join("a.doc"), b"x").unwrap();
        let got = rename_to_text(d, "a.doc", &d.join("a.doc"), link).unwrap();
        // the candidate the racer occupied is skipped, its content untouched
        assert_eq!(got, d.join("a.doc (2).txt"));
        assert_eq!(std::fs::read(d.join("a.doc.txt")).unwrap(), b"eigene Datei");
        assert_eq!(std::fs::read(&got).unwrap(), b"x");
        assert!(!d.join("a.doc").exists());
    }
}

#[test]
fn rename_to_text_copies_where_hard_links_are_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(d.join("a.doc"), b"x").unwrap();
    std::fs::write(d.join("a.doc.txt"), b"eigene Datei").unwrap();
    let got = rename_to_text(d, "a.doc", &d.join("a.doc"), no_hard_links).unwrap();
    assert_eq!(got, d.join("a.doc (2).txt"));
    assert_eq!(std::fs::read(&got).unwrap(), b"x");
    assert_eq!(std::fs::read(d.join("a.doc.txt")).unwrap(), b"eigene Datei");
    assert!(!d.join("a.doc").exists());
}

#[tokio::test]
async fn a_failed_mark_keeps_the_name_of_other_safe_types() {
    let mut f = fx(2);
    f.svc.marker = no_mark;
    let id = f.attach("2", "a.pdf", "application/pdf", None, 1);
    f.serve("INBOX", 10, "2", b"x");
    let saved = f.svc.save(id, &f.g()).await.unwrap();
    assert_eq!(saved.renamed, Renamed::No);
    assert_eq!(saved.path, f.save.join("a.pdf"));
}

#[test]
fn unique_path_counts_up_and_keeps_the_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    assert_eq!(unique_path(d, "a.pdf"), d.join("a.pdf"));
    std::fs::write(d.join("a.pdf"), b"1").unwrap();
    assert_eq!(unique_path(d, "a.pdf"), d.join("a (2).pdf"));
    std::fs::write(d.join("a (2).pdf"), b"2").unwrap();
    assert_eq!(unique_path(d, "a.pdf"), d.join("a (3).pdf"));
    std::fs::write(d.join("README"), b"").unwrap();
    assert_eq!(unique_path(d, "README"), d.join("README (2)"));
    std::fs::write(d.join(".pdf"), b"").unwrap();
    assert_eq!(unique_path(d, ".pdf"), d.join(".pdf (2)"));
}

// ---------------------------------------------------------------- forward_files

use crate::actions::service::AttachmentSource;

#[tokio::test]
async fn forward_files_uses_the_cache_first_then_the_server_in_part_order() {
    let f = fx(1);
    let late = f.attach("1.10", "b.txt", "text/plain", None, 3);
    let early = f.attach("1.2", "a\r\nBcc: x.pdf", "application/pdf", None, 5);
    f.svc.cache().put(early, b"cache").unwrap();
    f.serve("INBOX", 10, "1.10", b"srv");
    let files = f.svc.forward_files(f.acc, f.msg, Lang::De).await.unwrap();
    let got: Vec<_> = files
        .iter()
        .map(|x| {
            (
                x.filename.as_str(),
                x.content_type.as_str(),
                x.data.as_slice(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("a__Bcc: x.pdf", "application/pdf", &b"cache"[..]),
            ("b.txt", "text/plain", &b"srv"[..]),
        ]
    );
    // Only the uncached one was fetched, and it is cached now.
    assert_eq!(f.calls(), ["fetch_part INBOX 1 10 1.10"]);
    assert!(f.svc.cache().get(late).is_some());
    let again = f.svc.forward_files(f.acc, f.msg, Lang::De).await.unwrap();
    assert_eq!(again.len(), 2);
    assert_eq!(f.connects(), 1, "the second call is served from the cache");
}

#[tokio::test]
async fn forward_files_skips_inline_images_and_names_empty_files() {
    let f = fx(1);
    f.attach("2", "logo.png", "image/png", None, 4);
    let id = f.attach("3", "  ", "application/pdf", None, 3);
    f.serve("INBOX", 10, "3", b"pdf");
    let files = f.svc.forward_files(f.acc, f.msg, Lang::De).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].filename, format!("anhang-{id}"));
    assert_eq!(f.calls(), ["fetch_part INBOX 1 10 3"]);
    // A mail with only an inline image needs no server.
    let g = fx(1);
    g.attach("2", "logo.png", "image/png", None, 4);
    assert!(g
        .svc
        .forward_files(g.acc, g.msg, Lang::De)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(g.connects(), 0);
}

#[tokio::test]
async fn forward_files_refuses_when_one_attachment_is_gone() {
    let f = fx(1);
    f.attach("2", "a.pdf", "application/pdf", None, 3);
    f.attach("3", "b.pdf", "application/pdf", None, 3);
    f.serve("INBOX", 10, "2", b"aaa");
    assert_eq!(
        f.svc
            .forward_files(f.acc, f.msg, Lang::De)
            .await
            .map(|v| v.len()),
        Err(ActionRefusal::Gone)
    );
}

#[tokio::test]
async fn forwarding_a_mail_with_a_broken_attachment_sends_nothing() {
    let f = fx(1);
    let good = f.attach("2", "a.pdf", "application/pdf", None, 3);
    let broken = f.attach("3", "b.pdf", "application/pdf", Some("base64"), 9);
    f.serve("INBOX", 10, "2", b"aaa");
    f.serve("INBOX", 10, "3", b"SGVs*bG8=");
    // The forward is refused as a whole, with the refusal for an unfetchable attachment.
    assert_eq!(
        f.svc
            .forward_files(f.acc, f.msg, Lang::De)
            .await
            .map(|v| v.len()),
        Err(ActionRefusal::AttachmentNotFetched)
    );
    assert!(f.svc.cache().get(good).is_some());
    assert!(f.svc.cache().get(broken).is_none());
}

#[tokio::test]
async fn forward_files_uses_only_locations_of_the_given_account() {
    let f = fx(1);
    f.attach("2", "a.pdf", "application/pdf", None, 3);
    f.serve("INBOX", 10, "2", b"aaa");
    // Another account id: the mail has no location there, nothing is fetched.
    assert_eq!(
        f.svc
            .forward_files(f.acc + 1, f.msg, Lang::De)
            .await
            .map(|v| v.len()),
        Err(ActionRefusal::Gone)
    );
    assert!(f.calls().is_empty());
}

#[test]
fn attachment_refusals_become_messages() {
    use crate::i18n::message::{Code, UiMessage};
    assert_eq!(
        AttachmentRefusal::NotFound.message(),
        UiMessage::new(Code::AttachmentNotFound)
    );
    assert_eq!(
        AttachmentRefusal::Permission { needed: 2, have: 1 }.message(),
        UiMessage::new(Code::RefusalPermission)
            .with("needed", 2)
            .with("have", 1)
    );
    assert_eq!(
        AttachmentRefusal::Gone.message(),
        UiMessage::new(Code::AttachmentGone)
    );
    assert_eq!(
        AttachmentRefusal::TooLarge.message(),
        UiMessage::new(Code::AttachmentTooLarge).with("mb", 100)
    );
    assert_eq!(
        AttachmentRefusal::Auth.message(),
        UiMessage::new(Code::RefusalAuth)
    );
    assert_eq!(
        AttachmentRefusal::Connection.message(),
        UiMessage::new(Code::RefusalConnection)
    );
    assert_eq!(
        AttachmentRefusal::Failed.message(),
        UiMessage::new(Code::AttachmentFailed)
    );
    assert_eq!(
        AttachmentRefusal::SaveFailed.message(),
        UiMessage::new(Code::AttachmentSaveFailed)
    );
}

#[tokio::test]
async fn attachment_owner_picks_an_account_the_caller_may_save_from() {
    let fx = fx(1);
    let id = fx.attach("2", "a.pdf", "application/pdf", None, 10);
    // the mail lies in a second mailbox too, after the fixture's inbox
    let other = fx
        .db
        .write(|c| {
            let b = accounts::insert(c, &crate::db::testutil::new_account("b@x.de"), 1)?;
            let f = folders::upsert(c, b, "INBOX", Some(FolderRole::Inbox))?;
            messages::upsert_location(c, fx.msg, f, 5, &[], &[])?;
            Ok(b)
        })
        .unwrap();
    let owner = |g: &Grants| fx.db.read(|c| attachment_owner(c, id, 2, g)).unwrap();
    // the app: the first location
    assert_eq!(owner(&Grants::Unrestricted), Some((fx.msg, Some(fx.acc))));
    // level 1 on the first mailbox, 2 on the second: the second one saves
    let both = Grants::Client {
        client_id: 1,
        levels: [(fx.acc, 1), (other, 2)].into(),
    };
    assert_eq!(owner(&both), Some((fx.msg, Some(other))));
    // seen, but nowhere with level 2: no account
    assert_eq!(owner(&fx.g()), Some((fx.msg, None)));
    // not seen at all: like an unknown attachment
    let nobody = Grants::Client {
        client_id: 1,
        levels: Default::default(),
    };
    assert_eq!(owner(&nobody), None);
    assert_eq!(
        fx.db
            .read(|c| attachment_owner(c, 9999, 2, &Grants::Unrestricted))
            .unwrap(),
        None
    );
}
