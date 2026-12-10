//! The spam filter worker: takes the queued new inbox mails one at a time, asks the language
//! model for a verdict and moves spam to the account's junk folder. It acts as the app
//! (`Grants::Unrestricted`), writes one activity row per move with the model's reason and the
//! undo data, and remembers the move so a mail taken back is never judged again.
//!
//! The only log line is a fixed warning on stderr when a done move could not be recorded; it
//! names the message id, nothing else. An entry's error text is a fixed text or the endpoint's
//! error kind. Neither ever carries mail content or the API key.

use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{one_line, parse, user_message, Judged, MAX_ANSWER_TOKENS, SYSTEM_PROMPT, TOOL};
use crate::access::Grants;
use crate::actions::lookup::{self, Location};
use crate::actions::service::{ActionOutcome, ActionService};
use crate::db::activity::{self, Kind, NewActivity, CLIENT_APP};
use crate::db::folders::{self, FolderRole};
use crate::db::llm_servers::{self, Task, TaskEndpoint};
use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_SPAM, STAGE_TEXT};
use crate::db::{settings, spam};
use crate::i18n::{system_lang, Lang};
use crate::llm::{self, Endpoint, LlmError};
use crate::secrets::SecretStore;
use crate::util::unix_now;
use crate::{Db, Error, Result};

/// Queue entries one pass handles at most.
pub const PASS_LIMIT: u32 = 20;
/// The worker also wakes this often without a signal (entries that backed off become due).
pub const WAKE_EVERY: Duration = Duration::from_secs(60);

/// One verdict may take this long (a local model may have to load first); short in tests.
const CHAT_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(120)
};
const OBJECT: &str = "message";
/// Error text of an entry whose check failed in the app: never carries mail content.
const CHECK_FAILED: &str = "spam check failed";

// ---------------------------------------------------------------- database steps

async fn on_db<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&Db) -> Result<T> + Send + 'static,
) -> Result<T> {
    db.off_thread(f)
        .await
        .map_err(|_| Error::Internal("spam filter: blocking task failed".into()))?
}

async fn write<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
) -> Result<T> {
    on_db(db, move |db| db.write(|tx| f(tx))).await
}

fn unread(flags: &[String]) -> bool {
    !flags.iter().any(|f| f == "\\Seen" || f == "\\Answered")
}

/// The mail's first location in the inbox (as `folders::role_folder` resolves it) of an
/// account with the filter on.
fn inbox_location(c: &Connection, id: i64) -> Result<Option<Location>> {
    for loc in lookup::locations(c, id)? {
        if !spam::enabled(c, loc.account_id)? {
            continue;
        }
        let inbox = folders::role_folder(c, loc.account_id, FolderRole::Inbox)?;
        if inbox.is_some_and(|(f, _)| f.id == loc.folder_id) {
            return Ok(Some(loc));
        }
    }
    Ok(None)
}

/// What the model is asked about one mail, and where the mail is.
struct Candidate {
    account_id: i64,
    folder_id: i64,
    uid: u32,
    header: Option<String>,
    from_name: Option<String>,
    from_addr: String,
    subject: Option<String>,
    text: Option<String>,
    endpoint: TaskEndpoint,
    threshold: u8,
    lang: Lang,
}

enum Next {
    /// The entry is completed; nothing to judge.
    Done,
    /// The entry stays as it is for a later pass.
    Wait,
    Judge(Box<Candidate>),
}

fn complete(c: &Connection, id: i64) -> Result<Next> {
    queue::complete(c, OBJECT, id, STAGE_SPAM)?;
    Ok(Next::Done)
}

/// Records a failed attempt; the retry time counts from now (a pass can take long).
fn fail(c: &Connection, id: i64, err: &str) -> Result<()> {
    queue::fail(c, OBJECT, id, STAGE_SPAM, err, unix_now())
}

/// Like `queue::next_due` for the spam stage, without the entries that wait for their text
/// (no body yet, text stage entry with attempts left): they would take up the pass's slots.
fn next_ready(c: &Connection, now: i64) -> Result<Vec<i64>> {
    let mut st = c.prepare(
        "SELECT q.object_id FROM index_queue q
         WHERE q.stage = ?1 AND q.attempts < ?2 AND q.next_attempt_at <= ?3
           AND NOT EXISTS (
             SELECT 1 FROM messages m JOIN index_queue t
               ON t.object_type = 'message' AND t.object_id = m.id AND t.stage = ?4
             WHERE m.id = q.object_id AND m.body_text IS NULL AND t.attempts < ?2)
         ORDER BY q.priority DESC, q.id DESC LIMIT ?5",
    )?;
    let ids = st
        .query_map(
            rusqlite::params![STAGE_SPAM, MAX_ATTEMPTS, now, STAGE_TEXT, PASS_LIMIT],
            |r| r.get(0),
        )?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

/// Steps 1 to 6 of a pass for one entry, in one write transaction: completes or takes back
/// what needs no verdict, leaves what is not ready, else returns what to ask.
fn decide(c: &Connection, id: i64) -> Result<Next> {
    let Some(loc) = inbox_location(c, id)? else {
        return complete(c, id);
    };
    if !unread(&loc.flags) {
        return complete(c, id);
    }
    #[allow(clippy::type_complexity)]
    let row: Option<(
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = c
        .query_row(
            "SELECT message_id_header, from_name, from_addr, subject, body_text
             FROM messages WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((header, from_name, from_addr, subject, text)) = row else {
        return complete(c, id);
    };
    if text.is_none()
        && queue::attempts(c, OBJECT, id, STAGE_TEXT)?.is_some_and(|n| n < MAX_ATTEMPTS)
    {
        return Ok(Next::Wait);
    }
    let Some(endpoint) = llm_servers::endpoint_for(c, Task::Spam)? else {
        return Ok(Next::Wait);
    };
    let account_id = loc.account_id;
    if let Some(h) = header.as_deref() {
        if spam::moved_before(c, account_id, h)? {
            // Taken out of the junk folder elsewhere: never judged again. Nothing is learnt
            // from it, since anyone can reuse a Message-ID; senders become known only through
            // "Not spam" in the app.
            return complete(c, id);
        }
    }
    let from_addr = from_addr.unwrap_or_default();
    if spam::is_known_sender(c, account_id, &from_addr)? {
        return complete(c, id);
    }
    match folders::role_folder(c, account_id, FolderRole::Junk)? {
        Some((junk, _)) if junk.id != loc.folder_id => {}
        _ => return complete(c, id),
    }
    Ok(Next::Judge(Box::new(Candidate {
        account_id,
        folder_id: loc.folder_id,
        uid: loc.uid,
        header,
        from_name,
        from_addr,
        subject,
        text,
        endpoint,
        threshold: spam::threshold(c, account_id)?,
        lang: settings::get_ui_language(c)?.effective(system_lang()),
    })))
}

/// The mail is still where it was judged and unread, and the filter is still on.
fn still_there(c: &Connection, id: i64, m: &Candidate) -> Result<bool> {
    Ok(inbox_location(c, id)?.is_some_and(|l| {
        l.account_id == m.account_id
            && l.folder_id == m.folder_id
            && l.uid == m.uid
            && unread(&l.flags)
    }))
}

/// Longest subject and sender kept in the activity row, in characters: together with the
/// reason they stay well below `activity::PARAMS_MAX`, so the stored JSON is never cut.
const SUBJECT_CHARS: usize = 300;
const FROM_CHARS: usize = 320;

/// The value on one line, cut to `max` characters.
fn shown(s: &str, max: usize) -> String {
    one_line(s).chars().take(max).collect()
}

/// Stores the model's answer as a rating of the mailbox (not moved yet); returns its id.
fn rate(c: &Connection, m: &Candidate, j: &Judged) -> Result<i64> {
    let from = shown(&m.from_addr, FROM_CHARS);
    let subject = m.subject.as_deref().map(|s| shown(s, SUBJECT_CHARS));
    spam::add_rating(
        c,
        &spam::NewRating {
            account_id: m.account_id,
            ts: unix_now(),
            from_addr: &from,
            subject: subject.as_deref(),
            score: j.score,
            reason: &j.reason,
        },
    )
}

/// The activity row, the move record, the rating marked as moved and the completed entry, in
/// one transaction.
fn record(
    c: &Connection,
    id: i64,
    m: &Candidate,
    j: &Judged,
    rating_id: i64,
    o: &ActionOutcome,
) -> Result<()> {
    let now = unix_now();
    let activity_id = activity::append(
        c,
        &NewActivity {
            ts: now,
            client_id: None,
            client_name: CLIENT_APP,
            tool: TOOL,
            kind: Kind::Write,
            account_id: Some(o.account_id),
            message_id: Some(id),
            params: &json!({
                "from": shown(&m.from_addr, FROM_CHARS),
                "subject": m.subject.as_deref().map(|s| shown(s, SUBJECT_CHARS)),
                "score": j.score,
                "reason": j.reason,
            }),
            ok: true,
            result: &o.summary,
            undo: o.undo.as_ref(),
        },
    )?;
    spam::record_move(
        c,
        &spam::NewMove {
            account_id: o.account_id,
            message_id_header: m.header.as_deref(),
            from_addr: &m.from_addr,
            ts: now,
            activity_id,
        },
    )?;
    spam::mark_rating_moved(c, rating_id)?;
    queue::complete(c, OBJECT, id, STAGE_SPAM)
}

// ---------------------------------------------------------------- one mail

enum Handled {
    /// Handled without a move: completed, or a refused move recorded as a failed attempt.
    Skipped,
    /// Left untouched: not ready yet.
    Waiting,
    /// Moved to the junk folder of this account.
    Moved(i64),
    /// The endpoint failed or the worker shuts down: the pass ends.
    Stop,
}

enum Fault {
    /// Something about this mail failed: its entry records a failed attempt.
    Mail,
    /// Not the mail's fault (the key store): the pass ends untouched.
    Pass(Error),
}

impl From<Error> for Fault {
    fn from(_: Error) -> Fault {
        Fault::Mail
    }
}

/// The key last read in a pass, with the name it was read under.
type KeyCache = Option<(String, Option<String>)>;

/// Reads the API key stored under `key_ref` (once per pass and name), and only when a mail is
/// judged. An empty key counts as none.
fn api_key(
    secrets: &dyn SecretStore,
    key_ref: &str,
    cache: &mut KeyCache,
) -> Result<Option<String>> {
    if let Some((name, k)) = cache {
        if name == key_ref {
            return Ok(k.clone());
        }
    }
    let k = secrets.get_secret(key_ref)?.filter(|k| !k.is_empty());
    *cache = Some((key_ref.to_string(), k.clone()));
    Ok(k)
}

async fn handle(
    db: &Db,
    secrets: &dyn SecretStore,
    actions: &ActionService,
    id: i64,
    key: &mut KeyCache,
    cancel: &CancellationToken,
    on_rated: &(dyn Fn(i64) + Send + Sync),
) -> std::result::Result<Handled, Fault> {
    let m = match write(db, move |c| decide(c, id)).await? {
        Next::Done => return Ok(Handled::Skipped),
        Next::Wait => return Ok(Handled::Waiting),
        Next::Judge(m) => m,
    };
    let ep = Endpoint {
        base_url: m.endpoint.base_url.clone(),
        model: m.endpoint.model.clone(),
        api_key: api_key(secrets, &m.endpoint.key_ref, key).map_err(Fault::Pass)?,
        no_thinking: m.endpoint.no_thinking,
        max_tokens: Some(MAX_ANSWER_TOKENS),
    };
    let user = user_message(
        m.from_name.as_deref(),
        &m.from_addr,
        m.subject.as_deref(),
        m.text.as_deref(),
        m.lang,
    );
    // A shutdown may end the wait for the model (nothing has changed yet); once the answer is
    // in, the mail is seen through to its record.
    let answer = tokio::select! {
        biased;
        () = cancel.cancelled() => return Ok(Handled::Stop),
        r = llm::chat_capped(&ep, SYSTEM_PROMPT, &user, CHAT_TIMEOUT) => r,
    };
    let judged = match answer {
        Ok(answer) => parse(&answer),
        // A model that wrote nothing (a thinking model that used up its tokens) has given no
        // score: the mail is rated without one and done; retrying would only repeat it.
        Err(LlmError::Empty) => parse(""),
        // No connection could be made (host off, refused, DNS, connect timeout): not the
        // mail's fault, no attempt is used up, the entry is tried again on a later wake (the
        // loop waits after a stopped pass). Whatever fails after the connection was made (an
        // answer timeout, a hang-up, HTTP errors) counts against the mail below, so a mail
        // that always fails cannot block the ones behind it.
        Err(LlmError::Unreachable) => return Ok(Handled::Stop),
        Err(e) => {
            let err = e.to_string();
            write(db, move |c| fail(c, id, &err)).await?;
            return Ok(Handled::Stop);
        }
    };
    // Every answer is rated. One without a score, or below the mailbox's threshold, ends the
    // mail's check in the same write.
    let m: Arc<Candidate> = Arc::from(m);
    let (rated, j) = (m.clone(), judged.clone());
    let rating_id = write(db, move |c| {
        let rating_id = rate(c, &rated, &j)?;
        if j.score.is_none_or(|s| s < rated.threshold) {
            queue::complete(c, OBJECT, id, STAGE_SPAM)?;
            return Ok(None);
        }
        Ok(Some(rating_id))
    })
    .await?;
    on_rated(m.account_id);
    let Some(rating_id) = rating_id else {
        return Ok(Handled::Skipped);
    };
    // The model may have taken a while: the user may have read the mail or switched off.
    let check = m.clone();
    let moving = write(db, move |c| {
        if still_there(c, id, &check)? {
            return Ok(true);
        }
        queue::complete(c, OBJECT, id, STAGE_SPAM)?;
        Ok(false)
    })
    .await?;
    if !moving {
        return Ok(Handled::Skipped);
    }
    match actions
        .move_to_junk(id, Some(m.folder_id), &Grants::Unrestricted)
        .await
    {
        Ok(o) => {
            let account_id = o.account_id;
            let written = write(db, move |c| record(c, id, &m, &judged, rating_id, &o)).await;
            if written.is_err() {
                // The move is done and is not repeated; without the entry the mail is not
                // judged again. Its activity row is lost, so say so (no mail content).
                let _ = writeln!(
                    std::io::stderr(),
                    "spam filter: message {id} was moved to the junk folder, but its activity \
                     row could not be written"
                );
                let _ = write(db, move |c| queue::complete(c, OBJECT, id, STAGE_SPAM)).await;
            }
            Ok(Handled::Moved(account_id))
        }
        Err(refusal) => {
            let err = format!("move refused: {}", refusal.message().code.as_str());
            write(db, move |c| fail(c, id, &err)).await?;
            Ok(Handled::Skipped)
        }
    }
}

// ---------------------------------------------------------------- a pass

struct Pass {
    moved: u32,
    /// A full batch made progress: more entries may be due.
    more: bool,
}

async fn pass(
    db: &Db,
    secrets: &dyn SecretStore,
    actions: &ActionService,
    now: i64,
    on_moved: &(dyn Fn(i64) + Send + Sync),
    on_rated: &(dyn Fn(i64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<Pass> {
    let ids = on_db(db, move |db| db.read(|c| next_ready(c, now))).await?;
    let full = ids.len() == PASS_LIMIT as usize;
    let mut key = None;
    let mut moved = 0;
    let mut progressed = false;
    for id in ids {
        // A shutdown is taken between mails, never between a move and its record.
        if cancel.is_cancelled() {
            return Ok(Pass { moved, more: false });
        }
        // A panic or error in one mail costs that mail an attempt, not the pass.
        let r = AssertUnwindSafe(handle(db, secrets, actions, id, &mut key, cancel, on_rated))
            .catch_unwind()
            .await;
        match r {
            Ok(Ok(Handled::Waiting)) => continue,
            Ok(Ok(Handled::Skipped)) => {}
            Ok(Ok(Handled::Moved(account_id))) => {
                moved += 1;
                on_moved(account_id);
            }
            Ok(Ok(Handled::Stop)) => {
                return Ok(Pass { moved, more: false });
            }
            Ok(Err(Fault::Pass(e))) => return Err(e),
            Ok(Err(Fault::Mail)) | Err(_) => {
                let _ = write(db, move |c| fail(c, id, CHECK_FAILED)).await;
            }
        }
        progressed = true;
    }
    Ok(Pass {
        moved,
        more: full && progressed,
    })
}

/// One pass over the `spam` entries due at `now` (at most [`PASS_LIMIT`], one mail at a time;
/// entries waiting for their text are not counted); returns the number of mails moved.
/// `on_moved(account_id)` is called after each move, `on_rated(account_id)` after each rating
/// written (also the ones that move nothing). What the pass writes (activity row, move
/// record, retry time) carries the clock at the moment of the write.
pub async fn run_once(
    db: &Db,
    secrets: &dyn SecretStore,
    actions: &ActionService,
    now: i64,
    on_moved: &(dyn Fn(i64) + Send + Sync),
    on_rated: &(dyn Fn(i64) + Send + Sync),
) -> Result<u32> {
    let cancel = CancellationToken::new();
    Ok(pass(db, secrets, actions, now, on_moved, on_rated, &cancel)
        .await?
        .moved)
}

// ---------------------------------------------------------------- the worker

struct Worker {
    db: Db,
    secrets: Arc<dyn SecretStore>,
    actions: Arc<ActionService>,
    on_moved: Arc<dyn Fn(i64) + Send + Sync>,
    on_rated: Arc<dyn Fn(i64) + Send + Sync>,
}

async fn run_loop(w: Worker, mut wake: watch::Receiver<u64>, cancel: CancellationToken) {
    let mut wake_open = true;
    loop {
        // Changes from now on wake the next wait.
        wake.borrow_and_update();
        // A panic in the pass must not end the loop.
        let p = AssertUnwindSafe(pass(
            &w.db,
            w.secrets.as_ref(),
            &w.actions,
            unix_now(),
            w.on_moved.as_ref(),
            w.on_rated.as_ref(),
            &cancel,
        ))
        .catch_unwind();
        // Not raced against `cancel`: the pass stops by itself at a safe point (between mails
        // or while waiting for the model), so a move is never left without its record.
        let outcome = p.await;
        if cancel.is_cancelled() {
            return;
        }
        if matches!(outcome, Ok(Ok(Pass { more: true, .. }))) {
            continue;
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            r = wake.changed(), if wake_open => {
                if r.is_err() {
                    wake_open = false;
                }
            }
            () = tokio::time::sleep(WAKE_EVERY) => {}
        }
    }
}

/// Owns the background loop of the spam filter.
pub struct SpamFilter {
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SpamFilter {
    /// Spawns the loop: one pass, again at once while a full batch made progress, else wait
    /// for `wake` to change or [`WAKE_EVERY`].
    pub fn start(
        db: Db,
        secrets: Arc<dyn SecretStore>,
        actions: Arc<ActionService>,
        wake: watch::Receiver<u64>,
        on_moved: Arc<dyn Fn(i64) + Send + Sync>,
        on_rated: Arc<dyn Fn(i64) + Send + Sync>,
    ) -> SpamFilter {
        let cancel = CancellationToken::new();
        let worker = Worker {
            db,
            secrets,
            actions,
            on_moved,
            on_rated,
        };
        let task = tokio::spawn(run_loop(worker, wake, cancel.clone()));
        SpamFilter {
            cancel,
            task: Mutex::new(Some(task)),
        }
    }

    /// Stops the loop and waits until it has ended. Idempotent.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

impl Drop for SpamFilter {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;

    use super::*;
    use crate::access::Grants;
    use crate::actions::imap_actions::{ActionError, Caps};
    use crate::actions::service::ActionService;
    use crate::actions::testing::{FakeImapConnector, FakeImapState, FakeSmtp, SharedFakeImap};
    use crate::db::folders::{self, FolderRole};
    use crate::db::llm_servers::{self, Assignment, Task};
    use crate::db::messages::{self, NewMessage};
    use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_SPAM, STAGE_TEXT};
    use crate::db::testutil::{add_sent, new_account};
    use crate::db::{accounts, settings, spam};
    use crate::i18n::UiLanguage;
    use crate::llm::mock::{Mock, Reply};
    use crate::mail::model::Address;
    use crate::secrets::MemoryStore;
    use crate::util::unix_now;

    const PW: &str = "geheim";

    struct Fx {
        db: Db,
        actions: ActionService,
        imap: SharedFakeImap,
        secrets: Arc<MemoryStore>,
        moved: Arc<StdMutex<Vec<i64>>>,
        rated: Arc<StdMutex<Vec<i64>>>,
        acc: i64,
        /// The server the spam task is assigned to.
        server: i64,
        inbox: i64,
        junk: i64,
        sent: i64,
        next_uid: std::cell::Cell<u32>,
    }

    /// Adds a server at `base_url` and assigns `task` to it with the model `model-x`.
    fn assign_task(c: &Connection, task: Task, name: &str, base_url: &str) -> i64 {
        let s = llm_servers::add(c, name, base_url, 1).unwrap();
        llm_servers::assign(
            c,
            task,
            Some(&Assignment {
                server_id: s.id,
                model: "model-x".into(),
                no_thinking: false,
            }),
        )
        .unwrap();
        s.id
    }

    /// An account with the filter on (INBOX uv 1, Spam uv 7, Sent uv 5), the spam task on a
    /// server at `base_url` and German as the UI language.
    fn fx(base_url: &str) -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (acc, inbox, junk, sent, server) = db
            .write(|c| {
                let acc = accounts::insert(c, &new_account("me@x.de"), 1)?;
                let folder = |path: &str, role: FolderRole, uv: u32| {
                    let id = folders::upsert(c, acc, path, Some(role)).unwrap();
                    folders::set_state(c, id, uv, None, 0).unwrap();
                    id
                };
                let inbox = folder("INBOX", FolderRole::Inbox, 1);
                let junk = folder("Spam", FolderRole::Junk, 7);
                let sent = folder("Sent", FolderRole::Sent, 5);
                spam::set_enabled(c, acc, true)?;
                settings::set_ui_language(c, UiLanguage::De)?;
                let server = assign_task(c, Task::Spam, "Spam server", base_url);
                Ok((acc, inbox, junk, sent, server))
            })
            .unwrap();
        let secrets = Arc::new(MemoryStore::default());
        secrets.set_password(acc, PW).unwrap();
        let imap: SharedFakeImap = Arc::new(StdMutex::new(FakeImapState {
            expected_password: Some(PW.into()),
            caps: Caps {
                moves: true,
                uidplus: true,
                gmail: false,
            },
            ..FakeImapState::default()
        }));
        let actions = ActionService::new(
            db.clone(),
            secrets.clone(),
            Arc::new(FakeImapConnector(imap.clone())),
            Arc::new(FakeSmtp::default()),
            Arc::new(|_| {}),
        );
        Fx {
            db,
            actions,
            imap,
            secrets,
            moved: Arc::new(StdMutex::new(Vec::new())),
            rated: Arc::new(StdMutex::new(Vec::new())),
            acc,
            server,
            inbox,
            junk,
            sent,
            next_uid: std::cell::Cell::new(10),
        }
    }

    impl Fx {
        /// A new inbox mail queued for the filter; returns the message id.
        fn mail(&self, header: &str, from: &str, subject: &str, body: Option<&str>) -> i64 {
            self.mail_with(header, from, subject, body, &[])
        }

        fn mail_with(
            &self,
            header: &str,
            from: &str,
            subject: &str,
            body: Option<&str>,
            flags: &[&str],
        ) -> i64 {
            let uid = self.next_uid.get();
            self.next_uid.set(uid + 1);
            self.db
                .write(|c| {
                    let (id, _) = messages::upsert_message(
                        c,
                        &NewMessage {
                            message_key: format!("k{uid}"),
                            message_id_header: Some(header.into()),
                            from: Some(Address {
                                name: Some("Absender".into()),
                                addr: from.into(),
                            }),
                            to: vec![],
                            cc: vec![],
                            subject: Some(subject.into()),
                            date: Some(1_700_000_000),
                            in_reply_to: None,
                            references: None,
                        },
                        1,
                    )?;
                    if let Some(b) = body {
                        messages::set_body_text(c, id, b)?;
                    }
                    let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
                    messages::upsert_location(c, id, self.inbox, uid, &flags, &[])?;
                    queue::enqueue(c, "message", id, STAGE_SPAM)?;
                    Ok(id)
                })
                .unwrap()
        }

        async fn run_at(&self, now: i64) -> u32 {
            let moved = self.moved.clone();
            let rated = self.rated.clone();
            run_once(
                &self.db,
                self.secrets.as_ref(),
                &self.actions,
                now,
                &move |a| moved.lock().unwrap().push(a),
                &move |a| rated.lock().unwrap().push(a),
            )
            .await
            .unwrap()
        }

        async fn run(&self) -> u32 {
            self.run_at(unix_now()).await
        }

        fn moved(&self) -> Vec<i64> {
            self.moved.lock().unwrap().clone()
        }

        fn rated(&self) -> Vec<i64> {
            self.rated.lock().unwrap().clone()
        }

        fn calls(&self) -> Vec<String> {
            self.imap.lock().unwrap().calls.clone()
        }

        /// Failed attempts of the mail's `spam` entry; `None` once it is completed.
        fn entry(&self, id: i64) -> Option<u32> {
            self.db
                .read(|c| queue::attempts(c, "message", id, STAGE_SPAM))
                .unwrap()
        }

        fn in_inbox(&self, id: i64) -> bool {
            self.db
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT EXISTS (SELECT 1 FROM message_locations
                                        WHERE message_id = ?1 AND folder_id = ?2)",
                        [id, self.inbox],
                        |r| r.get(0),
                    )?)
                })
                .unwrap()
        }

        fn count(&self, sql: &str) -> i64 {
            self.db
                .read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
                .unwrap()
        }

        fn known(&self, addr: &str) -> bool {
            self.db
                .read(|c| spam::is_known_sender(c, self.acc, addr))
                .unwrap()
        }

        /// `(id, client_name, kind, account_id, message_id, params_json, ok, undo_json)` of
        /// the filter's activity rows.
        #[allow(clippy::type_complexity)]
        fn activity(&self) -> Vec<(i64, String, String, i64, i64, String, bool, Option<String>)> {
            self.db
                .read(|c| {
                    let mut st = c.prepare(
                        "SELECT id, client_name, kind, account_id, message_id, params_json, ok,
                                undo_json
                         FROM activity_log WHERE tool = 'spam_filter' ORDER BY id",
                    )?;
                    let rows = st
                        .query_map([], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                                r.get(6)?,
                                r.get(7)?,
                            ))
                        })?
                        .collect::<std::result::Result<_, _>>()?;
                    Ok(rows)
                })
                .unwrap()
        }
    }

    fn server_error() -> Reply {
        Reply::Canned {
            status: 500,
            content_type: "text/plain",
            body: "down".into(),
        }
    }

    #[tokio::test]
    async fn a_spam_verdict_moves_the_mail_and_records_it() {
        let mock = Mock::start(Reply::chat("90\nEine gefälschte Rechnung.")).await;
        let f = fx(&mock.base_url);
        let id = f.mail(
            "<bad@x>",
            "Bad@Spam.com",
            "Rechnung offen",
            Some("Zahlen Sie"),
        );
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        assert_eq!(f.run().await, 1);

        assert_eq!(f.calls(), vec!["move INBOX 1 10 -> Spam"]);
        assert!(!f.in_inbox(id));
        assert_eq!(f.entry(id), None);
        assert_eq!(f.moved(), vec![f.acc]);

        let rows = f.activity();
        assert_eq!(rows.len(), 1);
        let (_, client, kind, account, message, params, ok, undo) = &rows[0];
        assert_eq!(client, crate::db::activity::CLIENT_APP);
        assert_eq!(kind, "write");
        assert_eq!((*account, *message, *ok), (f.acc, id, true));
        let params: serde_json::Value = serde_json::from_str(params).unwrap();
        assert_eq!(
            params,
            serde_json::json!({
                "from": "Bad@Spam.com",
                "subject": "Rechnung offen",
                "score": 90,
                "reason": "Eine gefälschte Rechnung."
            })
        );
        let undo: serde_json::Value = serde_json::from_str(undo.as_deref().unwrap()).unwrap();
        assert_eq!(undo["kind"], "move");
        assert_eq!(undo["to_folder_id"], f.junk);
        assert_eq!(undo["from_folder_id"], f.inbox);

        assert_eq!(
            f.count(
                "SELECT COUNT(*) FROM spam_moves WHERE message_id_header = '<bad@x>'
                       AND from_addr = 'bad@spam.com' AND taken_back = 0"
            ),
            1
        );
        let activity_id = rows[0].0;
        assert_eq!(
            f.count(&format!(
                "SELECT COUNT(*) FROM spam_moves WHERE activity_id = {activity_id}"
            )),
            1
        );

        // The model got the prompt, the mail and the UI language.
        let req = &mock.requests()[0];
        assert!(req.contains("spam filter"), "{req}");
        assert!(req.contains("Rechnung offen"));
        assert!(req.contains("Zahlen Sie"));
        assert!(req.contains("German"));
    }

    #[tokio::test]
    async fn ham_unsure_and_unreadable_answers_move_nothing() {
        for answer in [
            "10\nEin Newsletter.",
            "50\nUnklar.",
            "79\nKnapp darunter.",
            "Ich weiß es nicht.",
        ] {
            let mock = Mock::start(Reply::chat(answer)).await;
            let f = fx(&mock.base_url);
            let id = f.mail("<a@x>", "a@b.com", "Hallo", Some("Text"));
            assert_eq!(f.run().await, 0, "{answer}");
            assert_eq!(mock.requests().len(), 1);
            assert!(f.calls().is_empty(), "{answer}");
            assert!(f.in_inbox(id));
            assert_eq!(f.entry(id), None, "{answer}");
            assert!(f.activity().is_empty());
            assert!(f.moved().is_empty());
            assert_eq!(f.count("SELECT COUNT(*) FROM spam_moves"), 0);
        }
    }

    #[tokio::test]
    async fn known_senders_and_own_addresses_never_reach_the_model() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| {
            add_sent(c, "s1", 1, f.sent, 1, &["Friend@Good.de"], &[], "x", None);
            Ok(())
        })
        .unwrap();
        let friend = f.mail("<f@x>", "friend@good.de", "Treffen", Some("Hi"));
        let own = f.mail("<o@x>", "ME@x.de", "Notiz", Some("Hi"));
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert!(f.calls().is_empty());
        assert_eq!((f.entry(friend), f.entry(own)), (None, None));
        assert!(f.in_inbox(friend) && f.in_inbox(own));
    }

    #[tokio::test]
    async fn seen_or_answered_mail_is_not_judged() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let seen = f.mail_with("<s@x>", "a@b.com", "x", Some("x"), &["\\Seen"]);
        let answered = f.mail_with("<a@x>", "a@b.com", "x", Some("x"), &["\\Answered"]);
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!((f.entry(seen), f.entry(answered)), (None, None));
    }

    #[tokio::test]
    async fn an_endpoint_error_records_one_attempt_and_stops_the_pass() {
        let mock = Mock::start(server_error()).await;
        let f = fx(&mock.base_url);
        let first = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let second = f.mail("<2@x>", "c@d.com", "y", Some("y"));
        assert_eq!(f.run().await, 0);
        // One request, then the pass stopped: one entry failed once, the other untouched.
        assert_eq!(mock.requests().len(), 1);
        let mut attempts = vec![f.entry(first), f.entry(second)];
        attempts.sort();
        assert_eq!(attempts, vec![Some(0), Some(1)]);
        assert!(f.in_inbox(first) && f.in_inbox(second));
        assert!(f.calls().is_empty());
        assert!(f.activity().is_empty());
    }

    #[tokio::test]
    async fn after_max_attempts_the_entry_is_no_longer_due() {
        let mock = Mock::start(server_error()).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let mut now = unix_now();
        for _ in 0..MAX_ATTEMPTS + 2 {
            f.run_at(now).await;
            now += 10_000_000;
        }
        assert_eq!(mock.requests().len(), MAX_ATTEMPTS as usize);
        assert_eq!(f.entry(id), Some(MAX_ATTEMPTS));
        let due =
            f.db.read(|c| queue::next_due(c, STAGE_SPAM, now, 100))
                .unwrap();
        assert!(due.is_empty());
        assert!(f.in_inbox(id));
    }

    #[tokio::test]
    async fn a_switched_off_filter_judges_nothing() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.db.write(|c| {
            spam::set_enabled(c, f.acc, false)?;
            // An entry left over (queued while it was on) is dropped unjudged.
            queue::enqueue(c, "message", id, STAGE_SPAM)
        })
        .unwrap();
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), None);
        assert!(f.in_inbox(id));
    }

    #[tokio::test]
    async fn without_a_junk_folder_nothing_is_judged() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| {
            c.execute("UPDATE folders SET role = NULL WHERE id = ?1", [f.junk])?;
            Ok(())
        })
        .unwrap();
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), None);
        assert!(f.in_inbox(id));
    }

    #[tokio::test]
    async fn a_junk_folder_that_is_the_inbox_judges_nothing() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| folders::set_role_override(c, f.acc, FolderRole::Junk, Some("INBOX")))
            .unwrap();
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), None);
    }

    #[tokio::test]
    async fn a_mail_moved_before_is_not_judged_and_teaches_nothing() {
        // The same Message-ID again: a mail rescued with another mail program, or a spammer
        // reusing the ID. Either way it is left alone, but its sender is not learnt.
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| {
            spam::record_move(
                c,
                &spam::NewMove {
                    account_id: f.acc,
                    message_id_header: Some("<back@x>"),
                    from_addr: "back@bad.com",
                    ts: 1,
                    activity_id: 99,
                },
            )
        })
        .unwrap();
        let id = f.mail("<back@x>", "back@bad.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), None);
        assert!(f.in_inbox(id));
        assert!(!f.known("back@bad.com"));
        assert_eq!(
            f.count("SELECT COUNT(*) FROM spam_moves WHERE taken_back = 1"),
            0
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM spam_known_senders"), 0);
        // A later mail of that sender with a new Message-ID is judged as usual.
        f.mail("<new@x>", "back@bad.com", "y", Some("y"));
        assert_eq!(f.run().await, 1);
        assert_eq!(mock.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_long_subject_keeps_the_activity_row_readable() {
        let mock = Mock::start(Reply::chat("90\nZu lang.")).await;
        let f = fx(&mock.base_url);
        let from = format!("{}@spam.com", "a".repeat(400));
        f.mail("<long@x>", &from, &"ü".repeat(5000), Some("x"));
        assert_eq!(f.run().await, 1);
        let rows = f.activity();
        let params: serde_json::Value =
            serde_json::from_str(&rows[0].5).expect("params_json is valid JSON");
        let subject = params["subject"].as_str().unwrap();
        assert_eq!(subject, "ü".repeat(300));
        let from = params["from"].as_str().unwrap();
        assert_eq!(from, "a".repeat(320));
        assert_eq!(params["reason"], "Zu lang.");
    }

    /// The address of an endpoint whose host refuses the connection (nothing listens).
    async fn refused_url() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        format!("http://127.0.0.1:{port}/v1")
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_costs_no_attempt() {
        let f = fx(&refused_url().await);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let mut now = unix_now();
        for _ in 0..3 {
            assert_eq!(f.run_at(now).await, 0);
            now += 10_000_000;
        }
        // The mail is still due, its entry untouched.
        assert_eq!(f.entry(id), Some(0));
        assert!(f.in_inbox(id));
        assert!(f.calls().is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_ends_a_full_pass_without_asking_for_more() {
        // `more: false` is what makes the loop wait for the next wake instead of running again.
        let f = fx(&refused_url().await);
        let ids: Vec<i64> = (0..PASS_LIMIT + 5)
            .map(|i| f.mail(&format!("<{i}@x>"), &format!("s{i}@b.com"), "x", Some("x")))
            .collect();
        let cancel = CancellationToken::new();
        let p = pass(
            &f.db,
            f.secrets.as_ref(),
            &f.actions,
            unix_now(),
            &|_| {},
            &|_| {},
            &cancel,
        )
        .await
        .unwrap();
        assert!(!p.more);
        assert_eq!(p.moved, 0);
        assert!(ids.iter().all(|id| f.entry(*id) == Some(0)));
    }

    #[tokio::test]
    async fn a_hang_up_mid_request_counts_against_the_mail() {
        // The endpoint was reached and dropped the connection: the mail's fault, so a mail
        // that always makes the server hang up uses up its attempts.
        let mock = Mock::start(Reply::Hangup).await;
        let f = fx(&mock.base_url);
        let first = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let second = f.mail("<2@x>", "c@d.com", "y", Some("y"));
        assert_eq!(f.run().await, 0);
        assert_eq!(mock.connections(), 1);
        let mut attempts = vec![f.entry(first), f.entry(second)];
        attempts.sort();
        assert_eq!(attempts, vec![Some(0), Some(1)]);
    }

    #[tokio::test]
    async fn a_model_timeout_counts_against_the_mail_and_stops_the_pass() {
        // The endpoint is there but never answers: the mail uses up an attempt, so a mail
        // that always times out cannot block the ones behind it for ever.
        let mock = Mock::start(Reply::Never).await;
        let f = fx(&mock.base_url);
        let first = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let second = f.mail("<2@x>", "c@d.com", "y", Some("y"));
        assert_eq!(f.run().await, 0);
        assert_eq!(mock.connections(), 1);
        let mut attempts = vec![f.entry(first), f.entry(second)];
        attempts.sort();
        assert_eq!(attempts, vec![Some(0), Some(1)]);
        assert!(f.in_inbox(first) && f.in_inbox(second));
    }

    #[tokio::test]
    async fn the_worker_records_a_hang_up_and_does_not_ask_again_at_once() {
        let mock = Mock::start(Reply::Hangup).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let (svc, wake, _) = f.worker();
        tokio::time::timeout(Duration::from_secs(10), async {
            while f.entry(id) != Some(1) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the hang-up cost the mail an attempt");
        assert_eq!(mock.connections(), 1);
        // The entry backs off: neither the loop nor a wake asks again at once.
        wake.send_modify(|n| *n += 1);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(mock.connections(), 1);
        assert_eq!(f.entry(id), Some(1));
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .expect("shutdown returns");
    }

    #[tokio::test]
    async fn a_pending_text_stage_leaves_the_entry_for_later() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "Betreff ohne Text", None);
        f.db.write(|c| queue::enqueue(c, "message", id, STAGE_TEXT))
            .unwrap();
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), Some(0));

        // Text stage exhausted: judged on sender and subject alone.
        let now = unix_now();
        f.db.write(|c| {
            for _ in 0..MAX_ATTEMPTS {
                queue::fail(c, "message", id, STAGE_TEXT, "x", now)?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(f.run().await, 0);
        assert_eq!(mock.requests().len(), 1);
        assert!(mock.requests()[0].contains("Betreff ohne Text"));
        assert_eq!(f.entry(id), None);
    }

    #[tokio::test]
    async fn without_an_endpoint_the_entry_waits() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| llm_servers::assign(c, Task::Spam, None))
            .unwrap();
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(mock.requests().is_empty());
        assert_eq!(f.entry(id), Some(0));
    }

    #[tokio::test]
    async fn a_server_removed_between_two_mails_makes_the_second_wait() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        let first = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert_eq!(f.entry(first), None);
        f.db.write(|c| {
            llm_servers::assign(c, Task::Spam, None)?;
            llm_servers::remove(c, f.server)?.unwrap();
            Ok(())
        })
        .unwrap();
        let second = f.mail("<2@x>", "c@d.com", "y", Some("y"));
        assert_eq!(f.run().await, 0);
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(f.entry(second), Some(0));
    }

    fn ratings(f: &Fx) -> Vec<spam::Rating> {
        f.db.read(|c| spam::ratings(c, f.acc)).unwrap()
    }

    #[tokio::test]
    async fn a_score_at_or_above_the_threshold_moves_and_is_rated() {
        let mock = Mock::start(Reply::chat("85\nGefälscht.")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "Betreff", Some("x"));
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        assert_eq!(f.run().await, 1);
        assert!(!f.in_inbox(id));
        let r = ratings(&f);
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].score, r[0].moved, r[0].from_addr.as_str()),
            (Some(85), true, "a@b.com")
        );
        assert_eq!(r[0].subject.as_deref(), Some("Betreff"));
        assert_eq!(r[0].reason, "Gefälscht.");
        let params: serde_json::Value = serde_json::from_str(&f.activity()[0].5).unwrap();
        assert_eq!(params["score"], serde_json::json!(85));
    }

    #[tokio::test]
    async fn a_score_below_the_mailbox_threshold_is_rated_but_stays() {
        let mock = Mock::start(Reply::chat("85\nVerdächtig.")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| spam::set_threshold(c, f.acc, 90)).unwrap();
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(f.in_inbox(id) && f.calls().is_empty());
        assert_eq!(f.entry(id), None);
        let r = ratings(&f);
        assert_eq!((r.len(), r[0].score, r[0].moved), (1, Some(85), false));
        assert!(f.activity().is_empty());
    }

    #[tokio::test]
    async fn a_score_exactly_at_the_threshold_moves() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| spam::set_threshold(c, f.acc, 90)).unwrap();
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 1);
        assert!(!f.in_inbox(id));
        assert!(ratings(&f)[0].moved);
    }

    #[tokio::test]
    async fn an_answer_without_a_score_is_rated_and_moves_nothing() {
        let mock = Mock::start(Reply::chat("Ich weiß es nicht.")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(f.in_inbox(id) && f.calls().is_empty());
        assert_eq!(f.entry(id), None);
        let r = ratings(&f);
        assert_eq!((r.len(), r[0].score, r[0].moved), (1, None, false));
    }

    #[tokio::test]
    async fn an_empty_answer_is_rated_without_a_score_and_costs_no_attempt() {
        let mock = Mock::start(Reply::chat("")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert!(f.in_inbox(id) && f.calls().is_empty());
        // Completed, not failed.
        assert_eq!(f.entry(id), None);
        let r = ratings(&f);
        assert_eq!(
            (r.len(), r[0].score, r[0].moved, r[0].reason.as_str()),
            (1, None, false, "")
        );
        assert_eq!(mock.requests().len(), 1);
    }

    #[tokio::test]
    async fn every_written_rating_is_reported_with_its_account() {
        // Below the threshold: rated, not moved.
        let mock = Mock::start(Reply::chat("40\nHarmlos.")).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert_eq!((f.rated(), f.moved()), (vec![f.acc], vec![]));
        // No score at all.
        let mock = Mock::start(Reply::chat("")).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert_eq!(f.rated(), vec![f.acc]);
        // A move is reported as rated and as moved.
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        f.run().await;
        assert_eq!((f.rated(), f.moved()), (vec![f.acc], vec![f.acc]));
        // A failed request writes no rating and reports none.
        let mock = Mock::start(server_error()).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert!(f.rated().is_empty());
    }

    #[tokio::test]
    async fn the_reason_of_an_answer_without_a_score_is_what_the_model_said() {
        let mock = Mock::start(Reply::chat("I cannot rate this")).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert_eq!(ratings(&f)[0].reason, "I cannot rate this");
    }

    #[tokio::test]
    async fn a_server_that_refuses_the_cap_is_asked_once_more_without_it() {
        let mock = Mock::start(Reply::RefusesCap {
            content: "90\nGefälscht.".into(),
        })
        .await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        assert_eq!(f.run().await, 1);
        assert!(!f.in_inbox(id));
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].contains("\"max_tokens\":2000"), "{}", reqs[0]);
        assert!(!reqs[1].contains("max_tokens"), "{}", reqs[1]);
        assert_eq!(ratings(&f)[0].score, Some(90));
    }

    #[tokio::test]
    async fn a_second_http_400_counts_against_the_mail() {
        let mock = Mock::start(Reply::Canned {
            status: 400,
            content_type: "text/plain",
            body: "bad".into(),
        })
        .await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run().await, 0);
        assert_eq!(mock.requests().len(), 2);
        assert_eq!(f.entry(id), Some(1));
        assert!(ratings(&f).is_empty());
    }

    #[tokio::test]
    async fn known_senders_and_failed_requests_write_no_rating() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.db.write(|c| {
            add_sent(c, "s1", 1, f.sent, 1, &["friend@good.de"], &[], "x", None);
            Ok(())
        })
        .unwrap();
        f.mail("<f@x>", "friend@good.de", "x", Some("x"));
        f.run().await;
        assert!(ratings(&f).is_empty());

        let down = Mock::start(server_error()).await;
        let g = fx(&down.base_url);
        g.mail("<1@x>", "a@b.com", "x", Some("x"));
        g.run().await;
        assert_eq!(down.requests().len(), 1);
        assert!(ratings(&g).is_empty());
    }

    #[tokio::test]
    async fn the_request_caps_the_answer_length() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        assert!(
            mock.requests()[0].contains("\"max_tokens\":2000"),
            "{}",
            mock.requests()[0]
        );
    }

    #[tokio::test]
    async fn the_key_of_the_spam_server_is_used() {
        let spam_mock = Mock::start(Reply::chat("10\nok")).await;
        let other = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&spam_mock.base_url);
        let style =
            f.db.write(|c| Ok(assign_task(c, Task::Style, "Style server", &other.base_url)))
                .unwrap();
        let key_of = |id: i64| {
            f.db.read(|c| Ok(llm_servers::get(c, id)?.unwrap().key_ref))
                .unwrap()
        };
        f.secrets.set_secret(&key_of(f.server), "spamkey").unwrap();
        f.secrets.set_secret(&key_of(style), "stylekey").unwrap();
        f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.run().await;
        let req = spam_mock.requests()[0].to_lowercase();
        assert!(req.contains("authorization: bearer spamkey"), "{req}");
        assert!(other.requests().is_empty());
    }

    #[tokio::test]
    async fn a_long_subject_is_cut_in_the_rating_too() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        let from = format!("{}@spam.com", "a".repeat(400));
        f.mail("<1@x>", &from, &"ü".repeat(5000), Some("x"));
        f.run().await;
        let r = ratings(&f);
        assert_eq!(r[0].subject.as_deref(), Some("ü".repeat(300).as_str()));
        assert_eq!(r[0].from_addr, "a".repeat(320));
    }

    #[tokio::test]
    async fn a_refused_move_counts_as_a_failed_attempt() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.imap
            .lock()
            .unwrap()
            .moves
            .push_back(Err(ActionError::Connection("reset".into())));
        assert_eq!(f.run().await, 0);
        assert_eq!(f.entry(id), Some(1));
        assert!(f.activity().is_empty());
        assert!(f.moved().is_empty());
        assert!(f.in_inbox(id));
    }

    #[tokio::test]
    async fn a_mail_read_while_the_model_answers_stays() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "90\nx".into(),
            pause: Duration::from_millis(400),
        })
        .await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let reader = async {
            while mock.connections() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            f.db.write(|c| messages::set_flags(c, f.inbox, 10, &["\\Seen".into()]))
                .unwrap();
        };
        let (n, ()) = tokio::join!(f.run(), reader);
        assert_eq!(n, 0);
        assert!(f.calls().is_empty());
        assert!(f.in_inbox(id));
        assert_eq!(f.entry(id), None);
    }

    #[tokio::test]
    async fn a_broken_mail_does_not_stop_the_pass() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let good = f.mail("<good@x>", "a@b.com", "x", Some("x"));
        let broken = f.mail("<broken@x>", "c@d.com", "y", Some("y"));
        f.db.write(|c| {
            c.execute(
                "UPDATE message_locations SET flags = 'kein json' WHERE message_id = ?1",
                [broken],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(f.run().await, 1);
        assert!(!f.in_inbox(good));
        assert_eq!(f.entry(broken), Some(1));
    }

    #[tokio::test]
    async fn one_pass_judges_at_most_twenty_mails() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        for i in 0..25 {
            f.mail(&format!("<{i}@x>"), &format!("s{i}@b.com"), "x", Some("x"));
        }
        f.run().await;
        assert_eq!(mock.requests().len(), 20);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM index_queue WHERE stage = 'spam'"),
            5
        );
    }

    #[tokio::test]
    async fn undo_of_the_activity_row_moves_back_and_makes_the_sender_known() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        f.mail("<bad@x>", "bad@spam.com", "x", Some("x"));
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        let now = unix_now();
        assert_eq!(f.run_at(now).await, 1);
        let activity_id = f.activity()[0].0;
        assert!(!f.known("bad@spam.com"));
        f.actions.undo(activity_id, now).await.unwrap();
        assert!(f.calls().contains(&"move Spam 7 55 -> INBOX".to_string()));
        assert!(f.known("bad@spam.com"));
        assert_eq!(
            f.count("SELECT COUNT(*) FROM spam_moves WHERE taken_back = 1"),
            1
        );
    }

    #[tokio::test]
    async fn the_filter_moves_whatever_rights_agents_have() {
        // No agent has a level for the account; the filter acts as the app.
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let none = Grants::Client {
            client_id: 1,
            levels: Default::default(),
        };
        assert!(f.actions.move_to_junk(id, None, &none).await.is_err());
        assert_eq!(f.run().await, 1);
        assert!(!f.in_inbox(id));
    }

    #[tokio::test]
    async fn the_worker_runs_on_wake_and_shuts_down() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let actions = Arc::new(ActionService::new(
            f.db.clone(),
            f.secrets.clone(),
            Arc::new(FakeImapConnector(f.imap.clone())),
            Arc::new(FakeSmtp::default()),
            Arc::new(|_| {}),
        ));
        let moved = Arc::new(StdMutex::new(Vec::new()));
        let m = moved.clone();
        let svc = SpamFilter::start(
            f.db.clone(),
            f.secrets.clone(),
            actions,
            wake_rx,
            Arc::new(move |a| m.lock().unwrap().push(a)),
            Arc::new(|_| {}),
        );
        // Let the first, empty pass finish so the loop is waiting.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        wake_tx.send_modify(|n| *n += 1);
        tokio::time::timeout(Duration::from_secs(10), async {
            while moved.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("moved within the timeout");
        assert_eq!(*moved.lock().unwrap(), vec![f.acc]);
        assert!(!f.in_inbox(id));
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .expect("shutdown returns");
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .unwrap();
    }

    impl Fx {
        /// The worker on the fixture's database and fake server; returns it, the wake sender
        /// and the accounts `on_moved` was called with.
        #[allow(clippy::type_complexity)]
        fn worker(&self) -> (SpamFilter, watch::Sender<u64>, Arc<StdMutex<Vec<i64>>>) {
            let (wake_tx, wake_rx) = watch::channel(0u64);
            let actions = Arc::new(ActionService::new(
                self.db.clone(),
                self.secrets.clone(),
                Arc::new(FakeImapConnector(self.imap.clone())),
                Arc::new(FakeSmtp::default()),
                Arc::new(|_| {}),
            ));
            let moved = Arc::new(StdMutex::new(Vec::new()));
            let m = moved.clone();
            let svc = SpamFilter::start(
                self.db.clone(),
                self.secrets.clone(),
                actions,
                wake_rx,
                Arc::new(move |a| m.lock().unwrap().push(a)),
                Arc::new(|_| {}),
            );
            (svc, wake_tx, moved)
        }
    }

    #[tokio::test]
    async fn a_shutdown_during_the_move_still_records_it() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        // The server takes a while to move: the shutdown arrives in the middle of it.
        f.imap.lock().unwrap().delay = Some(Duration::from_millis(500));
        let (svc, _wake, moved) = f.worker();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !f.calls().iter().any(|c| c.starts_with("move ")) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the move started");
        tokio::time::timeout(Duration::from_secs(10), svc.shutdown())
            .await
            .expect("shutdown returns");
        assert_eq!(f.calls().len(), 1);
        assert_eq!(f.activity().len(), 1, "the move has its activity row");
        assert_eq!(f.count("SELECT COUNT(*) FROM spam_moves"), 1);
        assert_eq!(f.entry(id), None);
        assert_eq!(*moved.lock().unwrap(), vec![f.acc]);
    }

    #[tokio::test]
    async fn a_shutdown_while_the_model_thinks_ends_at_once_and_costs_no_attempt() {
        let mock = Mock::start(Reply::Never).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        let (svc, _wake, _) = f.worker();
        tokio::time::timeout(Duration::from_secs(10), async {
            while mock.connections() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the model was asked");
        tokio::time::timeout(Duration::from_secs(5), svc.shutdown())
            .await
            .expect("shutdown returns");
        assert_eq!(f.entry(id), Some(0));
        assert!(f.calls().is_empty());
    }

    #[tokio::test]
    async fn a_failed_record_does_not_repeat_the_move() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let id = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        f.db.write(|c| {
            c.execute_batch(
                "CREATE TRIGGER fail_spam_moves BEFORE INSERT ON spam_moves
                 BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(f.run().await, 1);
        assert_eq!(f.run().await, 0);
        assert_eq!(f.calls().len(), 1);
        assert_eq!(f.entry(id), None);
        // The whole record is one transaction: no half of it stays.
        assert!(f.activity().is_empty());
    }

    #[tokio::test]
    async fn a_mail_without_a_sender_taken_back_teaches_nothing() {
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let no_sender = |id: i64| {
            f.db.write(|c| {
                c.execute(
                    "UPDATE messages SET from_addr = NULL, from_name = NULL WHERE id = ?1",
                    [id],
                )?;
                Ok(())
            })
            .unwrap();
        };
        let first = f.mail("<1@x>", "x@y.z", "x", Some("x"));
        no_sender(first);
        f.imap.lock().unwrap().moves.push_back(Ok(Some((7, 55))));
        let now = unix_now();
        assert_eq!(f.run_at(now).await, 1);
        f.actions.undo(f.activity()[0].0, now).await.unwrap();
        assert_eq!(f.count("SELECT COUNT(*) FROM spam_known_senders"), 0);
        // The next mail without a sender is judged again.
        let second = f.mail("<2@x>", "x@y.z", "y", Some("y"));
        no_sender(second);
        assert_eq!(f.run().await, 1);
        assert_eq!(mock.requests().len(), 2);
    }

    #[tokio::test]
    async fn waiting_entries_do_not_use_up_the_pass() {
        let mock = Mock::start(Reply::chat("10\nok")).await;
        let f = fx(&mock.base_url);
        let older = f.mail("<old@x>", "a@b.com", "x", Some("x"));
        let mut waiting = Vec::new();
        for i in 0..PASS_LIMIT + 5 {
            let id = f.mail(&format!("<{i}@x>"), &format!("s{i}@b.com"), "x", None);
            f.db.write(|c| queue::enqueue(c, "message", id, STAGE_TEXT))
                .unwrap();
            waiting.push(id);
        }
        f.run().await;
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(f.entry(older), None);
        assert!(waiting.iter().all(|id| f.entry(*id) == Some(0)));
    }

    #[tokio::test]
    async fn writes_carry_the_time_they_happen() {
        // The pass started long ago (`now` = 1): rows and backoffs use the clock at the write.
        let mock = Mock::start(Reply::chat("90\nx")).await;
        let f = fx(&mock.base_url);
        let before = unix_now();
        let moved = f.mail("<1@x>", "a@b.com", "x", Some("x"));
        assert_eq!(f.run_at(1).await, 1);
        assert_eq!(f.entry(moved), None);
        let ts = f.count("SELECT ts FROM activity_log WHERE tool = 'spam_filter'");
        assert!(ts >= before, "{ts}");
        assert!(f.count("SELECT ts FROM spam_moves") >= before);

        let refused = f.mail("<2@x>", "c@d.com", "y", Some("y"));
        f.imap
            .lock()
            .unwrap()
            .moves
            .push_back(Err(ActionError::Connection("reset".into())));
        assert_eq!(f.run_at(1).await, 0);
        assert_eq!(f.entry(refused), Some(1));
        let next = f.count(&format!(
            "SELECT next_attempt_at FROM index_queue WHERE object_id = {refused} AND stage = 'spam'"
        ));
        assert!(next >= before + 60, "{next}");
    }
}
