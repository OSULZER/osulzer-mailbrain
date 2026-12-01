//! Style guide and LLM endpoint commands. Errors are short German messages. Generation runs
//! as a background job per (account, register); the windows follow it through `style-changed`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mailbrain_core::db::settings::{self, Generator};
use mailbrain_core::db::style_guides::{self, ConfirmedEdit, StyleGuide, STYLE_GUIDE_MAX_CHARS};
use mailbrain_core::db::{accounts, activity};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::llm::{self, Endpoint, LlmError};
use mailbrain_core::secrets::{SecretStore, LLM_API_KEY};
use mailbrain_core::style::generate::{generate_with_progress, Progress};
use mailbrain_core::style::Register;
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use super::{blocking_msg, user_error, AppState};
use crate::events;

const TEST_PROMPT: &str = "Antworte nur mit OK.";
const TEST_TIMEOUT: Duration = Duration::from_secs(60);

pub const STATE_RUNNING: &str = "running";
pub const STATE_DONE: &str = "done";
pub const STATE_ERROR: &str = "error";

/// The state of one generation job as the windows show it.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct JobView {
    pub register: Register,
    /// `running`, `done` or `error`.
    pub state: &'static str,
    pub message: Option<UiMessage>,
    /// Where a running job stands; `None` once it has ended.
    pub progress: Option<ProgressView>,
}

/// The progress of a running job.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ProgressView {
    /// `queued` (waits for the other register), `collecting`, `reading` or `writing`.
    pub phase: &'static str,
    /// Unix milliseconds when this register's run began; `None` while queued.
    pub started_ms: Option<i64>,
    pub mails: u32,
    /// Length of the prompt in characters.
    pub chars: u32,
    pub thinking_chars: u32,
    pub answer_chars: u32,
}

impl ProgressView {
    fn queued() -> ProgressView {
        ProgressView {
            phase: "queued",
            started_ms: None,
            mails: 0,
            chars: 0,
            thinking_chars: 0,
            answer_chars: 0,
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Shortest pause between two progress events while the model writes.
const PROGRESS_EVERY: Duration = Duration::from_millis(700);

/// Puts a progress step into the job; returns whether the windows should hear of it now
/// (a new phase always, more characters at most every [`PROGRESS_EVERY`]).
fn apply_progress(
    jobs: &StyleJobs,
    account_id: i64,
    register: Register,
    p: Progress,
    last_emit: &Mutex<Option<std::time::Instant>>,
) -> bool {
    let mut map = lock(jobs);
    let Some(job) = map.get_mut(&(account_id, register)) else {
        return false;
    };
    let old = job.progress.clone().unwrap_or_else(ProgressView::queued);
    let started_ms = old.started_ms.or_else(|| Some(now_ms()));
    let next = match p {
        Progress::Collecting => ProgressView {
            phase: "collecting",
            started_ms,
            ..ProgressView::queued()
        },
        Progress::Reading { mails, chars } => ProgressView {
            phase: "reading",
            started_ms,
            mails,
            chars,
            ..ProgressView::queued()
        },
        Progress::Writing {
            mails,
            chars,
            thinking_chars,
            answer_chars,
        } => ProgressView {
            phase: "writing",
            started_ms,
            mails,
            chars,
            thinking_chars,
            answer_chars,
        },
    };
    let new_phase = next.phase != old.phase;
    job.progress = Some(next);
    drop(map);
    let mut last = last_emit.lock().unwrap_or_else(|e| e.into_inner());
    let due = last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY);
    if new_phase || due {
        *last = Some(std::time::Instant::now());
        true
    } else {
        false
    }
}

pub type StyleJobs = Arc<Mutex<HashMap<(i64, Register), JobView>>>;

fn lock(jobs: &StyleJobs) -> std::sync::MutexGuard<'_, HashMap<(i64, Register), JobView>> {
    jobs.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drops the jobs of a removed account. A job still running for it ends quietly.
pub fn forget_account(jobs: &StyleJobs, account_id: i64) {
    lock(jobs).retain(|(id, _), _| *id != account_id);
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct StyleSettings {
    /// `agent` or `endpoint`.
    pub generator: &'static str,
    /// Base URL and model are set.
    pub endpoint_ready: bool,
    pub guides: Vec<StyleGuide>,
    pub jobs: Vec<JobView>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct LlmSettings {
    pub base_url: Option<String>,
    pub model: Option<String>,
    /// Whether a key is stored; the key itself never leaves the keyring.
    pub has_api_key: bool,
    /// The host is local or in a private network, so mails stay in the network.
    pub is_private: bool,
    pub char_budget: u32,
    /// Requests ask the model not to think first.
    pub no_thinking: bool,
}

fn generator_name(g: Generator) -> &'static str {
    match g {
        Generator::Agent => "agent",
        Generator::Endpoint => "endpoint",
    }
}

pub(super) fn read_style_settings(
    db: &Db,
    jobs: &StyleJobs,
    account_id: i64,
) -> Result<StyleSettings, UiMessage> {
    let (generator, ready, guides) = db
        .read(|c| {
            accounts::get(c, account_id)?;
            let ready =
                settings::get_llm_base_url(c)?.is_some() && settings::get_llm_model(c)?.is_some();
            Ok((
                settings::get_style_generator(c, account_id)?,
                ready,
                style_guides::list(c, account_id)?,
            ))
        })
        .map_err(|e| user_error(&e))?;
    let mut jobs: Vec<JobView> = lock(jobs)
        .iter()
        .filter(|((id, _), _)| *id == account_id)
        .map(|(_, j)| j.clone())
        .collect();
    jobs.sort_by_key(|j| j.register.as_str());
    Ok(StyleSettings {
        generator: generator_name(generator),
        endpoint_ready: ready,
        guides,
        jobs,
    })
}

fn apply_generator(
    db: &Db,
    jobs: &StyleJobs,
    account_id: i64,
    generator: &str,
) -> Result<StyleSettings, UiMessage> {
    let g = match generator {
        "agent" => Generator::Agent,
        "endpoint" => Generator::Endpoint,
        _ => return Err(UiMessage::new(Code::Internal)),
    };
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        settings::set_style_generator(tx, account_id, g)
    })
    .map_err(|e| user_error(&e))?;
    read_style_settings(db, jobs, account_id)
}

fn apply_guide_text(
    db: &Db,
    jobs: &StyleJobs,
    account_id: i64,
    register: Register,
    text: &str,
) -> Result<StyleSettings, UiMessage> {
    db.write(|tx| style_guides::save_manual(tx, account_id, register, text, unix_now()))
        .map_err(|e| match e {
            Error::Invalid(_) => {
                UiMessage::new(Code::StyleGuideLong).with("max", STYLE_GUIDE_MAX_CHARS)
            }
            e => user_error(&e),
        })?;
    read_style_settings(db, jobs, account_id)
}

fn apply_reset_edit(
    db: &Db,
    jobs: &StyleJobs,
    account_id: i64,
    register: Register,
) -> Result<StyleSettings, UiMessage> {
    db.write(|tx| style_guides::clear_edited(tx, account_id, register))
        .map_err(|e| user_error(&e))?;
    read_style_settings(db, jobs, account_id)
}

/// One register to generate, with the hand edit the user agreed to replace, if any.
type Todo = (Register, Option<ConfirmedEdit>);

/// Checks the endpoint and the running jobs, then marks the registers as running. Returns
/// the registers to generate (without duplicates, in the given order). With
/// `overwrite_edited` (the user confirmed „Neu erzeugen“) each register carries its edited
/// guide as it stands now; the job may replace that one, not a later edit.
fn start_jobs(
    db: &Db,
    jobs: &StyleJobs,
    account_id: i64,
    registers: &[Register],
    overwrite_edited: bool,
) -> Result<Vec<Todo>, UiMessage> {
    let mut regs: Vec<Register> = Vec::new();
    for r in registers {
        if !regs.contains(r) {
            regs.push(*r);
        }
    }
    let (ready, guides) = db
        .read(|c| {
            accounts::get(c, account_id)?;
            let ready =
                settings::get_llm_base_url(c)?.is_some() && settings::get_llm_model(c)?.is_some();
            Ok((ready, style_guides::list(c, account_id)?))
        })
        .map_err(|e| user_error(&e))?;
    if !ready {
        return Err(UiMessage::new(Code::StyleNoEndpoint));
    }
    let todo: Vec<Todo> = regs
        .into_iter()
        .map(|r| {
            let confirmed = guides
                .iter()
                .find(|g| g.register == r)
                .filter(|_| overwrite_edited)
                .and_then(ConfirmedEdit::of);
            (r, confirmed)
        })
        .collect();
    let mut map = lock(jobs);
    if todo.iter().any(|(r, _)| {
        map.get(&(account_id, *r))
            .is_some_and(|j| j.state == STATE_RUNNING)
    }) {
        return Err(UiMessage::new(Code::StyleRunning));
    }
    for (r, _) in &todo {
        map.insert(
            (account_id, *r),
            JobView {
                register: *r,
                state: STATE_RUNNING,
                message: None,
                progress: Some(ProgressView::queued()),
            },
        );
    }
    Ok(todo)
}

/// Sets the state of a job that is still registered; a job whose account was removed meanwhile
/// is not brought back. Returns whether the job was still registered.
fn finish_job(
    jobs: &StyleJobs,
    account_id: i64,
    register: Register,
    state: &'static str,
    msg: UiMessage,
) -> bool {
    match lock(jobs).get_mut(&(account_id, register)) {
        Some(j) => {
            j.state = state;
            j.message = Some(msg);
            j.progress = None;
            true
        }
        None => false,
    }
}

/// The client name of the generation runs in the activity log.
const CLIENT_APP: &str = "Mailbrain";

/// Writes one activity row for a finished generation: the endpoint URL and model, never the
/// key. A failed write is not the job's error and is dropped.
fn log_generation(db: &Db, account_id: i64, register: Register, ok: bool, summary: &UiMessage) {
    let _ = db.write(|tx| {
        let params = serde_json::json!({
            "register": register.as_str(),
            "base_url": settings::get_llm_base_url(tx)?,
            "model": settings::get_llm_model(tx)?,
        });
        activity::append(
            tx,
            &activity::NewActivity {
                ts: unix_now(),
                client_id: None,
                client_name: CLIENT_APP,
                tool: "generate_style_guide",
                kind: activity::Kind::Write,
                account_id: Some(account_id),
                message_id: None,
                params: &params,
                ok,
                result: summary,
                undo: None,
            },
        )
    });
}

/// The result line of a finished job, in the language of the window.
fn done_message(sample_count: u32, english_skipped: u32) -> UiMessage {
    let counted = |n: u32, one: Code, other: Code| {
        UiMessage::new(if n == 1 { one } else { other }).with("n", n)
    };
    let mails = counted(sample_count, Code::StyleMailsOne, Code::StyleMailsOther);
    if english_skipped == 0 {
        UiMessage::new(Code::StyleDone).with_message("mails", mails)
    } else {
        UiMessage::new(Code::StyleDoneSkipped)
            .with_message("mails", mails)
            .with_message(
                "skipped",
                counted(
                    english_skipped,
                    Code::StyleSkippedOne,
                    Code::StyleSkippedOther,
                ),
            )
    }
}

/// Generates the registers one after the other, updates the jobs and logs every finished
/// register in the activity log; `on_change` is called with the account id after every step,
/// `on_progress` (throttled) while a register is being generated.
pub async fn run_jobs(
    db: Db,
    secrets: Arc<dyn SecretStore>,
    jobs: StyleJobs,
    account_id: i64,
    registers: Vec<Todo>,
    on_change: impl Fn(i64),
    on_progress: impl Fn(i64) + Send + Sync + 'static,
) {
    let on_progress = Arc::new(on_progress);
    for (register, confirmed) in registers {
        // The account was removed meanwhile: no further call with its mails.
        if !lock(&jobs).contains_key(&(account_id, register)) {
            break;
        }
        // Own task: a panic in `generate` ends this job as an error instead of leaving it
        // running forever.
        let (d, sec, j, notify) = (
            db.clone(),
            secrets.clone(),
            jobs.clone(),
            on_progress.clone(),
        );
        let result = tauri::async_runtime::spawn(async move {
            let last_emit = Mutex::new(None);
            let report = move |p: Progress| {
                if apply_progress(&j, account_id, register, p, &last_emit) {
                    notify(account_id);
                }
            };
            generate_with_progress(&d, sec.as_ref(), account_id, register, confirmed, &report).await
        })
        .await;
        // The window and the activity log get the same message.
        let (state, ok, ui) = match result {
            Ok(Ok(s)) => (
                STATE_DONE,
                true,
                done_message(s.sample_count, s.english_skipped),
            ),
            Ok(Err(e)) => (STATE_ERROR, false, e.message()),
            Err(_) => (STATE_ERROR, false, UiMessage::new(Code::Internal)),
        };
        if finish_job(&jobs, account_id, register, state, ui.clone()) {
            let d = db.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                log_generation(&d, account_id, register, ok, &ui)
            })
            .await;
        }
        on_change(account_id);
    }
}

#[tauri::command]
pub async fn get_style_settings(
    account_id: i64,
    state: State<'_, AppState>,
) -> Result<StyleSettings, UiMessage> {
    let (db, jobs) = (state.db.clone(), state.style_jobs.clone());
    blocking_msg(move || read_style_settings(&db, &jobs, account_id)).await
}

#[tauri::command]
pub async fn set_style_generator(
    account_id: i64,
    generator: String,
    state: State<'_, AppState>,
) -> Result<StyleSettings, UiMessage> {
    let (db, jobs) = (state.db.clone(), state.style_jobs.clone());
    blocking_msg(move || apply_generator(&db, &jobs, account_id, &generator)).await
}

#[tauri::command]
pub async fn save_style_guide_text(
    account_id: i64,
    register: Register,
    text: String,
    state: State<'_, AppState>,
) -> Result<StyleSettings, UiMessage> {
    let (db, jobs) = (state.db.clone(), state.style_jobs.clone());
    blocking_msg(move || apply_guide_text(&db, &jobs, account_id, register, &text)).await
}

#[tauri::command]
pub async fn reset_style_guide_edit(
    account_id: i64,
    register: Register,
    state: State<'_, AppState>,
) -> Result<StyleSettings, UiMessage> {
    let (db, jobs) = (state.db.clone(), state.style_jobs.clone());
    blocking_msg(move || apply_reset_edit(&db, &jobs, account_id, register)).await
}

#[tauri::command]
pub async fn generate_style_guides(
    account_id: i64,
    registers: Vec<Register>,
    overwrite_edited: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<StyleSettings, UiMessage> {
    let (db, jobs, secrets) = (
        state.db.clone(),
        state.style_jobs.clone(),
        state.secrets.clone(),
    );
    let (d, j) = (db.clone(), jobs.clone());
    let todo =
        blocking_msg(move || start_jobs(&d, &j, account_id, &registers, overwrite_edited)).await?;
    if !todo.is_empty() {
        let notify = app.clone();
        let _ = notify.emit(
            events::STYLE_CHANGED,
            serde_json::json!({ "account_id": account_id }),
        );
        let job_jobs = jobs.clone();
        let progress_app = app.clone();
        tauri::async_runtime::spawn(run_jobs(
            db.clone(),
            secrets,
            job_jobs,
            account_id,
            todo,
            move |id| {
                let _ = app.emit(
                    events::STYLE_CHANGED,
                    serde_json::json!({ "account_id": id }),
                );
                let _ = app.emit(events::ACTIVITY_CHANGED, ());
            },
            move |id| {
                let _ = progress_app.emit(
                    events::STYLE_CHANGED,
                    serde_json::json!({ "account_id": id }),
                );
            },
        ));
    }
    blocking_msg(move || read_style_settings(&db, &jobs, account_id)).await
}

fn read_llm_settings(db: &Db, secrets: &dyn SecretStore) -> Result<LlmSettings, UiMessage> {
    let (base_url, model, char_budget, no_thinking) = db
        .read(|c| {
            Ok((
                settings::get_llm_base_url(c)?,
                settings::get_llm_model(c)?,
                settings::get_style_char_budget(c)?,
                settings::get_llm_no_thinking(c)?,
            ))
        })
        .map_err(|e| user_error(&e))?;
    let has_api_key = secrets
        .get_secret(LLM_API_KEY)
        .map_err(|_| UiMessage::new(Code::LlmKeyRead))?
        .is_some_and(|k| !k.is_empty());
    Ok(LlmSettings {
        is_private: base_url.as_deref().is_some_and(llm::is_private_host),
        base_url,
        model,
        has_api_key,
        char_budget,
        no_thinking,
    })
}

fn apply_llm_settings(
    db: &Db,
    secrets: &dyn SecretStore,
    base_url: Option<String>,
    model: Option<String>,
    char_budget: u32,
    no_thinking: bool,
) -> Result<LlmSettings, UiMessage> {
    let url = match base_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => Some(llm::normalize_base_url(u).map_err(|e| match e {
            LlmError::InvalidUrl => UiMessage::new(Code::LlmUrlExample),
            e => e.message(),
        })?),
        None => None,
    };
    db.write(|tx| {
        settings::set_llm_base_url(tx, url.as_deref())?;
        settings::set_llm_model(tx, model.as_deref())?;
        settings::set_llm_no_thinking(tx, no_thinking)?;
        settings::set_style_char_budget(tx, char_budget)
    })
    .map_err(|e| match e {
        Error::Invalid(_) => UiMessage::new(Code::LlmBudget)
            .with("min", *settings::STYLE_CHAR_BUDGET_RANGE.start())
            .with("max", *settings::STYLE_CHAR_BUDGET_RANGE.end()),
        e => user_error(&e),
    })?;
    read_llm_settings(db, secrets)
}

fn apply_llm_api_key(
    db: &Db,
    secrets: &dyn SecretStore,
    key: Option<String>,
) -> Result<LlmSettings, UiMessage> {
    match key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => secrets.set_secret(LLM_API_KEY, k),
        None => secrets.delete_secret(LLM_API_KEY),
    }
    .map_err(|_| UiMessage::new(Code::LlmKeyStore))?;
    read_llm_settings(db, secrets)
}

/// The saved endpoint; `need_model` is false for listing the models.
fn saved_endpoint(
    db: &Db,
    secrets: &dyn SecretStore,
    need_model: bool,
) -> Result<Endpoint, UiMessage> {
    let (base_url, model, no_thinking) = db
        .read(|c| {
            Ok((
                settings::get_llm_base_url(c)?,
                settings::get_llm_model(c)?,
                settings::get_llm_no_thinking(c)?,
            ))
        })
        .map_err(|e| user_error(&e))?;
    let base_url = base_url.ok_or_else(|| UiMessage::new(Code::LlmNeedUrl))?;
    let model = match model {
        Some(m) => m,
        None if !need_model => String::new(),
        None => return Err(UiMessage::new(Code::StyleNoEndpoint)),
    };
    let api_key = secrets
        .get_secret(LLM_API_KEY)
        .map_err(|_| UiMessage::new(Code::LlmKeyRead))?
        .filter(|k| !k.is_empty());
    Ok(Endpoint {
        base_url,
        model,
        api_key,
        no_thinking,
    })
}

#[tauri::command]
pub async fn get_llm_settings(state: State<'_, AppState>) -> Result<LlmSettings, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || read_llm_settings(&db, secrets.as_ref())).await
}

#[tauri::command]
pub async fn set_llm_settings(
    base_url: Option<String>,
    model: Option<String>,
    char_budget: u32,
    no_thinking: bool,
    state: State<'_, AppState>,
) -> Result<LlmSettings, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || {
        apply_llm_settings(
            &db,
            secrets.as_ref(),
            base_url,
            model,
            char_budget,
            no_thinking,
        )
    })
    .await
}

#[tauri::command]
pub async fn set_llm_api_key(
    key: Option<String>,
    state: State<'_, AppState>,
) -> Result<LlmSettings, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    blocking_msg(move || apply_llm_api_key(&db, secrets.as_ref(), key)).await
}

#[tauri::command]
pub async fn list_llm_models(state: State<'_, AppState>) -> Result<Vec<String>, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    let ep = blocking_msg(move || saved_endpoint(&db, secrets.as_ref(), false)).await?;
    llm::list_models(&ep).await.map_err(|e| e.message())
}

#[tauri::command]
pub async fn test_llm_endpoint(state: State<'_, AppState>) -> Result<UiMessage, UiMessage> {
    let (db, secrets) = (state.db.clone(), state.secrets.clone());
    let ep = blocking_msg(move || saved_endpoint(&db, secrets.as_ref(), true)).await?;
    llm::chat(&ep, TEST_PROMPT, TEST_PROMPT, TEST_TIMEOUT)
        .await
        .map_err(|e| e.message())?;
    Ok(UiMessage::new(Code::LlmTestOk).with("model", ep.model))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use mailbrain_core::db::accounts::{ImapSecurity, NewAccount};
    use mailbrain_core::db::activity;
    use mailbrain_core::db::folders::{self, FolderRole};
    use mailbrain_core::db::messages::{self, NewMessage};
    use mailbrain_core::llm::mock::{Mock, Reply};
    use mailbrain_core::secrets::MemoryStore;

    use super::*;

    fn setup() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let new = NewAccount {
            address: "a@firma.at".into(),
            imap_host: "imap.firma.at".into(),
            imap_port: 993,
            imap_security: ImapSecurity::Tls,
            username: "user".into(),
            smtp: None,
        };
        let id = db.write(|tx| accounts::insert(tx, &new, 1)).unwrap();
        (db, id)
    }

    fn set_endpoint(db: &Db, base_url: &str) {
        db.write(|c| {
            settings::set_llm_base_url(c, Some(base_url))?;
            settings::set_llm_model(c, Some("model-x"))
        })
        .unwrap();
    }

    /// Six formal sent mails with indexed text, enough for a guide.
    fn seed_sent(db: &Db, account: i64) {
        db.write(|c| {
            let f = folders::upsert(c, account, "Sent", Some(FolderRole::Sent))?;
            let day = 86_400;
            let t = unix_now();
            for i in 0..6i64 {
                let m = NewMessage {
                    message_key: format!("k{i}"),
                    message_id_header: None,
                    from: None,
                    to: vec![],
                    cc: vec![],
                    subject: None,
                    date: Some(t - (i + 1) * day),
                    in_reply_to: None,
                    references: None,
                };
                let (id, _) = messages::upsert_message(c, &m, 1)?;
                messages::upsert_location(c, id, f, i as u32 + 1, &[], &[])?;
                let to = format!(r#"[{{"name":"","addr":"p{i}@y.at"}}]"#);
                let text = format!(
                    "ich melde mich wegen des Termins Nummer {i} und bitte Sie um eine kurze Rückmeldung zu den offenen Punkten."
                );
                c.execute(
                    "UPDATE messages SET to_json = ?1, cc_json = '[]', subject = ?2, clean_text = ?3 WHERE id = ?4",
                    [to, format!("Anfrage {i}"), text, id.to_string()],
                )?;
            }
            Ok(())
        })
        .unwrap();
    }

    fn jobs() -> StyleJobs {
        Default::default()
    }

    #[test]
    fn read_style_settings_reports_endpoint_ready() {
        let (db, id) = setup();
        let j = jobs();
        let s = read_style_settings(&db, &j, id).unwrap();
        assert!(!s.endpoint_ready);
        assert_eq!(s.generator, "endpoint");
        assert!(s.guides.is_empty() && s.jobs.is_empty());

        db.write(|c| settings::set_llm_base_url(c, Some("http://localhost:1234/v1")))
            .unwrap();
        assert!(!read_style_settings(&db, &j, id).unwrap().endpoint_ready);
        db.write(|c| settings::set_llm_model(c, Some("m"))).unwrap();
        assert!(read_style_settings(&db, &j, id).unwrap().endpoint_ready);

        let s = apply_generator(&db, &j, id, "agent").unwrap();
        assert_eq!(s.generator, "agent");
        assert!(apply_generator(&db, &j, id, "x").is_err());
        assert_eq!(
            read_style_settings(&db, &j, 999).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
    }

    #[test]
    fn save_text_marks_edited() {
        let (db, id) = setup();
        let j = jobs();
        let s = apply_guide_text(&db, &j, id, Register::Formal, "  Sehr geehrte  ").unwrap();
        assert_eq!(s.guides.len(), 1);
        assert_eq!(s.guides[0].text, "Sehr geehrte");
        assert!(s.guides[0].edited_by_user);

        let s = apply_reset_edit(&db, &j, id, Register::Formal).unwrap();
        assert!(!s.guides[0].edited_by_user);

        let long = "x".repeat(10_001);
        assert_eq!(
            apply_guide_text(&db, &j, id, Register::Formal, &long).unwrap_err(),
            UiMessage::new(Code::StyleGuideLong).with("max", 10_000)
        );
        // Empty text removes the guide.
        let s = apply_guide_text(&db, &j, id, Register::Formal, " ").unwrap();
        assert!(s.guides.is_empty());
    }

    #[test]
    fn generate_refused_without_endpoint() {
        let (db, id) = setup();
        let j = jobs();
        let e = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap_err();
        assert_eq!(e, UiMessage::new(Code::StyleNoEndpoint));
        assert!(lock(&j).is_empty());
    }

    #[test]
    fn generate_refuses_running_register() {
        let (db, id) = setup();
        set_endpoint(&db, "http://127.0.0.1:1/v1");
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal, Register::Formal], false).unwrap();
        assert_eq!(todo, vec![(Register::Formal, None)]);
        assert_eq!(lock(&j)[&(id, Register::Formal)].state, "running");

        assert_eq!(
            start_jobs(&db, &j, id, &[Register::Personal, Register::Formal], false).unwrap_err(),
            UiMessage::new(Code::StyleRunning)
        );
        // Nothing was marked by the refused call.
        assert!(!lock(&j).contains_key(&(id, Register::Personal)));
        // A finished register can be generated again.
        finish_job(&j, id, Register::Formal, STATE_DONE, done_message(6, 0));
        assert!(start_jobs(&db, &j, id, &[Register::Formal], false).is_ok());

        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(s.jobs.len(), 1);
        assert_eq!(s.jobs[0].state, "running");
    }

    fn mails(n: u32) -> UiMessage {
        let code = if n == 1 {
            Code::StyleMailsOne
        } else {
            Code::StyleMailsOther
        };
        UiMessage::new(code).with("n", n)
    }

    #[test]
    fn done_message_mentions_skipped_english_mails() {
        assert_eq!(
            done_message(6, 0),
            UiMessage::new(Code::StyleDone).with_message("mails", mails(6))
        );
        assert_eq!(
            done_message(6, 2),
            UiMessage::new(Code::StyleDoneSkipped)
                .with_message("mails", mails(6))
                .with_message(
                    "skipped",
                    UiMessage::new(Code::StyleSkippedOther).with("n", 2)
                )
        );
    }

    #[test]
    fn done_message_uses_the_singular_for_one() {
        assert_eq!(
            done_message(1, 1),
            UiMessage::new(Code::StyleDoneSkipped)
                .with_message("mails", mails(1))
                .with_message(
                    "skipped",
                    UiMessage::new(Code::StyleSkippedOne).with("n", 1)
                )
        );
        assert_eq!(
            done_message(38, 0),
            UiMessage::new(Code::StyleDone).with_message("mails", mails(38))
        );
    }

    #[test]
    fn llm_settings_normalize_url_and_never_expose_the_key() {
        let (db, _) = setup();
        let store = MemoryStore::default();
        let s = apply_llm_settings(
            &db,
            &store,
            Some(" http://192.168.1.10:1234/v1/ ".into()),
            Some("m".into()),
            30_000,
            true,
        )
        .unwrap();
        assert_eq!(s.base_url.as_deref(), Some("http://192.168.1.10:1234/v1"));
        assert!(s.is_private && !s.has_api_key && s.no_thinking);
        assert!(saved_endpoint(&db, &store, true).unwrap().no_thinking);

        let s = apply_llm_api_key(&db, &store, Some("sk-secret".into())).unwrap();
        assert!(s.has_api_key);
        assert!(!serde_json::to_string(&s).unwrap().contains("sk-secret"));
        let s = apply_llm_api_key(&db, &store, Some("".into())).unwrap();
        assert!(!s.has_api_key);

        assert_eq!(
            apply_llm_settings(&db, &store, Some("kaputt".into()), None, 30_000, false)
                .unwrap_err(),
            UiMessage::new(Code::LlmUrlExample)
        );
        assert_eq!(
            apply_llm_settings(&db, &store, None, None, 10, false).unwrap_err(),
            UiMessage::new(Code::LlmBudget)
                .with("min", 5_000)
                .with("max", 200_000)
        );
        let s = apply_llm_settings(&db, &store, None, None, 30_000, false).unwrap();
        assert_eq!((s.base_url, s.model, s.is_private), (None, None, false));
        assert!(!s.no_thinking);
    }

    #[test]
    fn saved_endpoint_needs_url_and_for_chat_a_model() {
        let (db, _) = setup();
        let store = MemoryStore::default();
        assert_eq!(
            saved_endpoint(&db, &store, false).unwrap_err(),
            UiMessage::new(Code::LlmNeedUrl)
        );
        db.write(|c| settings::set_llm_base_url(c, Some("http://localhost:1/v1")))
            .unwrap();
        assert!(saved_endpoint(&db, &store, false).is_ok());
        assert_eq!(
            saved_endpoint(&db, &store, true).unwrap_err(),
            UiMessage::new(Code::StyleNoEndpoint)
        );
    }

    #[tokio::test]
    async fn job_runs_to_done_and_reports_each_step() {
        let mock = Mock::start(Reply::chat("## Anrede\nSehr geehrte")).await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let progress = Arc::new(AtomicUsize::new(0));
        let p = progress.clone();
        run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            move |a| {
                assert_eq!(a, id);
                c.fetch_add(1, Ordering::SeqCst);
            },
            move |a| {
                assert_eq!(a, id);
                p.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Collecting and reading; a one-piece answer has no writing steps.
        assert_eq!(progress.load(Ordering::SeqCst), 2);
        let job = lock(&j)[&(id, Register::Formal)].clone();
        assert_eq!((job.state, job.message), ("done", Some(done_message(6, 0))));
        assert_eq!(job.progress, None);
        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(s.guides[0].text, "## Anrede\nSehr geehrte");
    }

    fn log(db: &Db) -> Vec<activity::ActivityEntry> {
        db.read(|c| activity::list(c, None, None, 50, unix_now()))
            .unwrap()
    }

    #[tokio::test]
    async fn job_writes_activity_row_per_register_without_key() {
        let mock = Mock::start(Reply::chat("## Anrede\nSehr geehrte")).await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let store = MemoryStore::default();
        store.set_secret(LLM_API_KEY, "sk-geheim").unwrap();
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal, Register::Personal], false).unwrap();
        run_jobs(
            db.clone(),
            Arc::new(store),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        )
        .await;

        let rows = log(&db);
        assert_eq!(rows.len(), 2);
        // Newest first: personal (too few mails) failed, formal succeeded.
        let (personal, formal) = (&rows[0], &rows[1]);
        for r in &rows {
            assert_eq!(r.client_name, "Mailbrain");
            assert_eq!(r.tool, "generate_style_guide");
            assert_eq!(r.kind, activity::Kind::Write);
            assert_eq!(r.account_id, Some(id));
            assert!(!r.params_json.contains("sk-geheim"), "{}", r.params_json);
        }
        let params: serde_json::Value = serde_json::from_str(&formal.params_json).unwrap();
        assert_eq!(
            params,
            serde_json::json!({
                "register": "formal",
                "base_url": mock.base_url,
                "model": "model-x",
            })
        );
        assert!(formal.ok);
        assert_eq!(formal.result, done_message(6, 0));
        assert!(!personal.ok);
        assert_eq!(personal.result.code, Code::GenerateTooFew);
    }

    #[tokio::test]
    async fn job_for_removed_account_ends_quietly() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "Anleitung".into(),
            pause: Duration::from_millis(400),
        })
        .await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap();
        let task = tokio::spawn(run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        ));
        // Remove the account while the model is "thinking".
        while mock.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        db.write(|tx| accounts::delete(tx, id)).unwrap();
        forget_account(&j, id);
        task.await.expect("the job must not panic");

        assert!(
            lock(&j).is_empty(),
            "a removed account's job is not revived"
        );
        let rows = db.read(|c| style_guides::list(c, id)).unwrap();
        assert!(rows.is_empty());
    }

    #[tokio::test]
    async fn job_for_removed_account_without_forget_ends_in_error() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "Anleitung".into(),
            pause: Duration::from_millis(400),
        })
        .await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap();
        let task = tokio::spawn(run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        ));
        while mock.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        db.write(|tx| accounts::delete(tx, id)).unwrap();
        task.await.unwrap();
        assert_eq!(lock(&j)[&(id, Register::Formal)].state, "error");
        assert!(db.read(|c| style_guides::list(c, id)).unwrap().is_empty());
    }

    struct PanickingStore;
    impl SecretStore for PanickingStore {
        fn set_password(&self, _: i64, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
        fn get_password(&self, _: i64) -> mailbrain_core::Result<Option<String>> {
            Ok(None)
        }
        fn delete_password(&self, _: i64) -> mailbrain_core::Result<()> {
            Ok(())
        }
        fn set_secret(&self, _: &str, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
        fn get_secret(&self, _: &str) -> mailbrain_core::Result<Option<String>> {
            panic!("keyring exploded")
        }
        fn delete_secret(&self, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn panicking_generation_ends_the_job_as_error() {
        let (db, id) = setup();
        set_endpoint(&db, "http://127.0.0.1:1/v1");
        seed_sent(&db, id);
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap();
        run_jobs(
            db.clone(),
            Arc::new(PanickingStore),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        )
        .await;
        let job = lock(&j)[&(id, Register::Formal)].clone();
        assert_eq!(job.state, "error");
        // The register can be started again.
        assert!(start_jobs(&db, &j, id, &[Register::Formal], false).is_ok());
    }

    #[tokio::test]
    async fn removed_account_stops_before_the_next_register() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "Anleitung".into(),
            pause: Duration::from_millis(400),
        })
        .await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        let todo = start_jobs(&db, &j, id, &[Register::Formal, Register::Personal], false).unwrap();
        let task = tokio::spawn(run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        ));
        while mock.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        forget_account(&j, id);
        task.await.unwrap();
        assert_eq!(mock.connections(), 1);
        assert!(lock(&j).is_empty());
    }

    #[tokio::test]
    async fn manual_save_during_confirmed_regenerate_wins() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "Anleitung".into(),
            pause: Duration::from_millis(400),
        })
        .await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        apply_guide_text(&db, &j, id, Register::Formal, "alt von Hand").unwrap();
        // The confirmed „Neu erzeugen“ covers the edit as it stood, not a later one.
        let todo = start_jobs(&db, &j, id, &[Register::Formal], true).unwrap();
        let task = tokio::spawn(run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        ));
        while mock.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        apply_guide_text(&db, &j, id, Register::Formal, "neu von Hand").unwrap();
        task.await.unwrap();

        let job = lock(&j)[&(id, Register::Formal)].clone();
        assert_eq!(
            (job.state, job.message),
            ("error", Some(UiMessage::new(Code::RefusalStyleGuideEdited)))
        );
        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(s.guides[0].text, "neu von Hand");
        assert!(s.guides[0].edited_by_user);
    }

    async fn run_to_end(
        db: &Db,
        j: &StyleJobs,
        id: i64,
        todo: Vec<(Register, Option<ConfirmedEdit>)>,
    ) {
        run_jobs(
            db.clone(),
            Arc::new(MemoryStore::default()),
            j.clone(),
            id,
            todo,
            |_| {},
            |_| {},
        )
        .await;
    }

    #[tokio::test]
    async fn a_failed_generation_keeps_the_edited_mark() {
        let mock = Mock::start(Reply::json("<html>kein JSON</html>")).await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        apply_guide_text(&db, &j, id, Register::Formal, "von Hand").unwrap();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], true).unwrap();
        run_to_end(&db, &j, id, todo).await;

        assert_eq!(mock.connections(), 1);
        assert_eq!(lock(&j)[&(id, Register::Formal)].state, "error");
        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(s.guides[0].text, "von Hand");
        assert!(s.guides[0].edited_by_user);
    }

    #[tokio::test]
    async fn a_successful_generation_with_permission_replaces_an_edited_guide() {
        let mock = Mock::start(Reply::chat(
            "## Anrede
Sehr geehrte",
        ))
        .await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        apply_guide_text(&db, &j, id, Register::Formal, "von Hand").unwrap();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], true).unwrap();
        run_to_end(&db, &j, id, todo).await;

        assert_eq!(lock(&j)[&(id, Register::Formal)].state, "done");
        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(
            s.guides[0].text,
            "## Anrede
Sehr geehrte"
        );
        assert!(!s.guides[0].edited_by_user);
    }

    #[tokio::test]
    async fn a_generation_without_permission_keeps_an_edited_guide() {
        let mock = Mock::start(Reply::chat("neu")).await;
        let (db, id) = setup();
        set_endpoint(&db, &mock.base_url);
        seed_sent(&db, id);
        let j = jobs();
        apply_guide_text(&db, &j, id, Register::Formal, "von Hand").unwrap();
        let todo = start_jobs(&db, &j, id, &[Register::Formal], false).unwrap();
        run_to_end(&db, &j, id, todo).await;

        assert_eq!(mock.connections(), 0);
        assert_eq!(lock(&j)[&(id, Register::Formal)].state, "error");
        let s = read_style_settings(&db, &j, id).unwrap();
        assert_eq!(s.guides[0].text, "von Hand");
        assert!(s.guides[0].edited_by_user);
    }
}
