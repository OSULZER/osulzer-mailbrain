//! Commands the frontend calls. Errors are `UiMessage`s (a code plus params); they never carry
//! internal details or the password.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mailbrain_core::actions::service::ActionService;
use mailbrain_core::actions::smtp::test_smtp;
use mailbrain_core::attachments::cache::AttachmentCache;
use mailbrain_core::attachments::service::AttachmentService;
use mailbrain_core::db::access;
use mailbrain_core::db::accounts::{self, ImapSecurity, NewAccount, SmtpSecurity};
use mailbrain_core::db::activity::{self, ActivityEntry, Kind};
use mailbrain_core::db::attachments;
use mailbrain_core::db::clients::{self, Client};
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::index::embed::{ModelState, SharedEmbedder};
use mailbrain_core::index::service::IndexService;
use mailbrain_core::query::read::{self, IndexStatus};
use mailbrain_core::secrets::SecretStore;
use mailbrain_core::spam::service::SpamFilter;
use mailbrain_core::status::{self, AccountStatus};
use mailbrain_core::sync::imap_source::{ImapConfig, ImapOverview, ImapSource};
use mailbrain_core::sync::supervisor::Supervisor;
use mailbrain_core::sync::SyncError;
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use mailbrain_mcp::{McpDeps, McpServer, PATH};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tauri::{AppHandle, Emitter, State};

use crate::events;

#[path = "commands_llm.rs"]
pub mod llm_commands;
#[path = "commands_settings/mod.rs"]
pub mod settings_commands;
#[path = "commands_spam.rs"]
pub mod spam_commands;
#[path = "commands_style.rs"]
pub mod style_commands;

/// Marker the duplicate check returns through `Error::Invalid`.
const DUPLICATE: &str = "duplicate account";

const ACTIVITY_PAGE: u32 = 100;
/// Same bound as `clients::create`; checked here to give a clear message.
const CLIENT_NAME_MAX: usize = 60;
/// „Beenden" must not hang: the whole shutdown gets this long.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

pub struct AppState {
    pub db: Db,
    /// Shared with the action service's change hook (immediate sync after a server change).
    pub supervisor: Arc<Supervisor>,
    pub secrets: Arc<dyn SecretStore>,
    /// The one action service of the app, also used by the MCP server: its per-account locks
    /// keep app and agent actions on the same account from interleaving.
    pub actions: Arc<ActionService>,
    pub index: IndexService,
    /// The spam filter worker (woken by the same change signal as the index).
    pub spam: SpamFilter,
    /// `None` when the bind failed or after shutdown.
    pub mcp: Mutex<Option<McpServer>>,
    pub overview: OverviewSource,
    /// The attachment service shared with the MCP server (cache, save folder).
    pub attachments: Arc<AttachmentService>,
    /// `<Downloads>\Mailbrain`, computed once at startup (shown when no folder is set).
    pub default_save_dir: PathBuf,
    /// Style guide generation jobs by account and register (see `style_commands`).
    pub style_jobs: style_commands::StyleJobs,
}

impl AppState {
    /// MCP server first (no new calls), then the spam filter (it may be recording a move), then
    /// the index service, then the sync loops.
    pub async fn shutdown(&self) {
        let mcp = self.mcp.lock().unwrap_or_else(|e| e.into_inner()).take();
        let all = async {
            if let Some(server) = mcp {
                server.shutdown().await;
            }
            self.spam.shutdown().await;
            self.index.shutdown().await;
            self.supervisor.shutdown().await;
        };
        let _ = tokio::time::timeout(SHUTDOWN_LIMIT, all).await;
    }
}

/// Where the app keeps its data.
#[derive(Clone, Debug)]
pub struct DataPaths {
    pub db: PathBuf,
    pub vectors: PathBuf,
    pub models: PathBuf,
    /// Original attachment files fetched on demand (size-limited LRU cache).
    pub attachment_cache: PathBuf,
}

impl DataPaths {
    pub fn new(dir: &Path) -> DataPaths {
        DataPaths {
            db: dir.join("mailbrain.sqlite"),
            vectors: dir.join("vectors"),
            models: dir.join("models"),
            attachment_cache: dir.join("attachment-cache"),
        }
    }
}

/// Everything `index_overview` reads; cheap to clone into a blocking task.
#[derive(Clone)]
pub struct OverviewSource {
    pub db: Db,
    pub embedder: SharedEmbedder,
    pub mcp_url: Option<String>,
    pub mcp_error: Option<UiMessage>,
    /// Installed path of the stdio bridge, if there is one.
    pub stdio_path: Option<String>,
    pub vectors_error: Option<UiMessage>,
    pub paths: DataPaths,
    /// Shared by the command and the forwarder: CPU usage needs two refreshes of one `System`.
    pub meter: Arc<Mutex<ProcessMeter>>,
    /// Held while the thread setting is stored and handed to the provider, so two saves cannot
    /// leave the database and the provider with different values.
    pub threads_lock: Arc<Mutex<()>>,
    /// The two costly directory walks (vectors, attachment cache): reused for `STORAGE_TTL`.
    /// Database and model sizes are cheap and always fresh (the download bar follows the latter).
    pub storage_cache: Arc<Mutex<events::TtlCache<DirSizes>>>,
}

/// The cached part of [`Storage`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirSizes {
    vectors_bytes: u64,
    attachment_cache_bytes: u64,
}

impl OverviewSource {
    /// A fresh cache for the `storage_cache` field.
    pub fn new_storage_cache() -> Arc<Mutex<events::TtlCache<DirSizes>>> {
        Arc::new(Mutex::new(events::TtlCache::new(events::STORAGE_TTL)))
    }

    /// Drops the cached folder sizes, so the next overview walks again (after the attachment
    /// cache was cleared, the Status tab shows the new size at once).
    pub fn invalidate_storage(&self) {
        self.storage_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Blocking on a cache miss: walks the two big folders at most once per `STORAGE_TTL`.
    fn storage(&self) -> Storage {
        let dirs = self
            .storage_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_compute(std::time::Instant::now(), || dir_sizes(&self.paths));
        storage_with(&self.paths, dirs)
    }
}

/// Resource usage of this process, sampled with `sysinfo` (only the own process is refreshed).
pub struct ProcessMeter {
    system: Option<System>,
    pid: Option<Pid>,
    cpus: f32,
    last: Option<(std::time::Instant, Usage)>,
}

impl Default for ProcessMeter {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        ProcessMeter {
            system: System::new().ok(),
            pid: sysinfo::get_current_pid().ok(),
            cpus: cpus as f32,
            last: None,
        }
    }
}

impl ProcessMeter {
    /// The first call reports 0 CPU: usage is measured between two refreshes. Calls closer together
    /// than `sysinfo`'s minimum CPU interval return the previous value (a shorter span is unreliable).
    fn sample(&mut self) -> Usage {
        if let Some((at, usage)) = &self.last {
            if at.elapsed() < sysinfo::MINIMUM_CPU_UPDATE_INTERVAL {
                return usage.clone();
            }
        }
        let usage = self.refresh();
        self.last = Some((std::time::Instant::now(), usage.clone()));
        usage
    }

    fn refresh(&mut self) -> Usage {
        let (Some(system), Some(pid)) = (self.system.as_mut(), self.pid) else {
            return Usage::default();
        };
        let kind = ProcessRefreshKind::nothing().with_memory().with_cpu();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, kind);
        let Some(process) = system.process(pid) else {
            return Usage::default();
        };
        let cpu = process.cpu_usage() / self.cpus;
        Usage {
            memory_bytes: process.memory(),
            cpu_percent: if cpu.is_finite() {
                cpu.clamp(0.0, 100.0)
            } else {
                0.0
            },
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Compute {
    pub device: String,
    /// The effective thread setting.
    pub threads: u32,
    pub logical_cpus: u32,
}

/// Logical CPUs of this machine; the upper bound of the thread setting.
pub fn logical_cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

/// The embedding thread setting: the stored value capped to this machine, else half the CPUs.
pub fn embed_threads(db: &Db) -> Result<u32, Error> {
    Ok(threads_setting(db.read(settings::get_embed_threads)?))
}

/// The effective thread setting for a stored value: capped to this machine, else half the CPUs.
pub fn threads_setting(stored: Option<u32>) -> u32 {
    let cpus = logical_cpus();
    match stored {
        Some(n) => n.clamp(1, cpus),
        None => (cpus / 2).max(1),
    }
}

/// Blocking: validates and stores the setting, gives it to the provider (an idle model is
/// dropped, so the next load uses it) and returns the fresh overview.
fn apply_embed_threads(src: &OverviewSource, threads: u32) -> Result<IndexOverview, UiMessage> {
    let cpus = logical_cpus();
    if !(1..=cpus).contains(&threads) {
        return Err(UiMessage::new(Code::ThreadsRange).with("max", cpus));
    }
    {
        let _one_save_at_a_time = src
            .threads_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        src.db
            .write(|tx| settings::set_embed_threads(tx, threads))
            .map_err(|e| user_error(&e))?;
        src.embedder.set_threads(threads);
    }
    index_overview(src).map_err(|e| user_error(&e))
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub memory_bytes: u64,
    /// Share of the whole machine, 0..=100.
    pub cpu_percent: f32,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Storage {
    pub db_bytes: u64,
    pub vectors_bytes: u64,
    pub model_bytes: u64,
    /// Original attachment files in the on-demand cache.
    pub attachment_cache_bytes: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct IndexOverview {
    pub index: IndexStatus,
    pub model_state: ModelState,
    pub mcp_url: Option<String>,
    pub mcp_error: Option<UiMessage>,
    pub stdio_path: Option<String>,
    pub vectors_error: Option<UiMessage>,
    pub storage: Storage,
    /// Size of the model download; 0 when unknown.
    pub model_expected_bytes: u64,
    pub compute: Compute,
    pub usage: Usage,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct MessageView {
    pub subject: Option<String>,
    pub from: Option<String>,
    pub date: Option<i64>,
    pub text: String,
}

/// Carries the clear token, which exists only in this one answer: deliberately no `Debug`.
#[derive(Serialize)]
pub struct CreatedClient {
    pub client: Client,
    pub token: String,
}

/// Outcome of starting the MCP server; a failed bind leaves the app running without it.
pub struct McpStart {
    pub server: Option<McpServer>,
    pub url: Option<String>,
    pub error: Option<UiMessage>,
}

pub async fn start_mcp(deps: McpDeps, port: u16) -> McpStart {
    match McpServer::start(deps, port).await {
        Ok(server) => McpStart {
            url: Some(format!("http://{}{PATH}", server.local_addr())),
            server: Some(server),
            error: None,
        },
        Err(e) => {
            let error = match e.kind() {
                // Windows reports a reserved port as access denied
                std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied => {
                    UiMessage::new(Code::PortInUse).with("port", port)
                }
                _ => UiMessage::new(Code::McpFailed),
            };
            McpStart {
                server: None,
                url: None,
                error: Some(error),
            }
        }
    }
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Recursive sum of the files below `path`; missing folders count 0, links are not followed.
/// Sizes come from the directory entries, which are cheap: use it for folders nothing is
/// writing to a long file in (the vector store).
fn dir_size(path: &Path) -> u64 {
    walk_size(path, false)
}

/// Like `dir_size`, but asks the file system for every file's current size. On Windows the
/// directory entry of a file that is still open for writing (a download's `.part` file) reports
/// its size at creation, so the models folder needs this; it costs one more call per file.
fn dir_size_live(path: &Path) -> u64 {
    walk_size(path, true)
}

fn walk_size(path: &Path, live: bool) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => walk_size(&e.path(), live),
            Ok(t) if t.is_file() => if live {
                std::fs::metadata(e.path()).or_else(|_| e.metadata())
            } else {
                e.metadata()
            }
            .map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Blocking: walks the two big folders.
fn dir_sizes(paths: &DataPaths) -> DirSizes {
    DirSizes {
        vectors_bytes: dir_size(&paths.vectors),
        attachment_cache_bytes: dir_size(&paths.attachment_cache),
    }
}

/// Blocking: the given folder sizes plus the fresh database and model sizes.
fn storage_with(paths: &DataPaths, dirs: DirSizes) -> Storage {
    Storage {
        db_bytes: file_len(&paths.db)
            + file_len(&with_suffix(&paths.db, "-wal"))
            + file_len(&with_suffix(&paths.db, "-shm")),
        vectors_bytes: dirs.vectors_bytes,
        model_bytes: dir_size_live(&paths.models),
        attachment_cache_bytes: dirs.attachment_cache_bytes,
    }
}

/// Blocking: walks all folders.
#[cfg(test)]
fn storage(paths: &DataPaths) -> Storage {
    storage_with(paths, dir_sizes(paths))
}

/// Blocking: reads the database and walks the data folders.
pub fn index_overview(src: &OverviewSource) -> Result<IndexOverview, Error> {
    let index = src.db.read(|c| read::index_status(c, None))?;
    Ok(IndexOverview {
        index,
        model_state: src.embedder.state(),
        mcp_url: src.mcp_url.clone(),
        mcp_error: src.mcp_error.clone(),
        stdio_path: src.stdio_path.clone(),
        vectors_error: src.vectors_error.clone(),
        storage: src.storage(),
        model_expected_bytes: src.embedder.expected_bytes(),
        compute: Compute {
            device: "CPU".into(),
            threads: src.embedder.threads(),
            logical_cpus: logical_cpus(),
        },
        usage: src.meter.lock().unwrap_or_else(|e| e.into_inner()).sample(),
    })
}

fn activity_page(
    db: &Db,
    kind: Option<&str>,
    before_id: Option<i64>,
) -> Result<Vec<ActivityEntry>, UiMessage> {
    let kind = match kind {
        None => None,
        Some("read") => Some(Kind::Read),
        Some("write") => Some(Kind::Write),
        Some(_) => return Err(UiMessage::new(Code::UnknownFilter)),
    };
    let now = unix_now();
    db.read(|c| activity::list(c, kind, before_id, ACTIVITY_PAGE, now))
        .map_err(|e| user_error(&e))
}

fn sender(name: Option<String>, addr: Option<String>) -> Option<String> {
    match (name, addr) {
        (Some(n), Some(a)) => Some(format!("{n} <{a}>")),
        (n, a) => n.or(a),
    }
}

fn message_view(db: &Db, message_id: i64) -> Result<MessageView, UiMessage> {
    let detail = db
        .read(|c| read::get_email(c, message_id, false, 0, read::MAX_CHARS_CAP, None))
        .map_err(|e| user_error(&e))?
        .ok_or_else(|| UiMessage::new(Code::MailGone))?;
    Ok(MessageView {
        subject: detail.subject,
        from: sender(detail.from_name, detail.from_addr),
        date: detail.date,
        text: detail.text,
    })
}

fn client_list(db: &Db) -> Result<Vec<Client>, UiMessage> {
    db.read(clients::list).map_err(|e| user_error(&e))
}

/// One grant requested while creating an agent.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccessGrant {
    pub account_id: i64,
    pub level: i64,
}

/// An agent and its level on one mailbox (0 = no access).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct AgentAccess {
    pub client_id: i64,
    pub name: String,
    pub level: u8,
}

/// A mailbox and one agent's level on it (0 = no access).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct AccountAccess {
    pub account_id: i64,
    pub address: String,
    pub level: u8,
}

fn parse_level(level: i64) -> Result<u8, UiMessage> {
    u8::try_from(level)
        .ok()
        .filter(|l| *l <= 3)
        .ok_or_else(|| UiMessage::new(Code::Level))
}

/// Every live (non-revoked) agent with its level on the account, sorted by name.
fn account_access(db: &Db, account_id: i64) -> Result<Vec<AgentAccess>, UiMessage> {
    db.read(|c| {
        accounts::get(c, account_id)?;
        let granted: std::collections::BTreeMap<i64, u8> =
            access::for_account(c, account_id)?.into_iter().collect();
        let mut out: Vec<AgentAccess> = clients::list(c)?
            .into_iter()
            .filter(|cl| cl.revoked_at.is_none())
            .map(|cl| AgentAccess {
                level: granted.get(&cl.id).copied().unwrap_or(0),
                client_id: cl.id,
                name: cl.name,
            })
            .collect();
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.client_id.cmp(&b.client_id))
        });
        Ok(out)
    })
    .map_err(|e| user_error(&e))
}

/// Every mailbox with the agent's level on it (0 = no access).
fn client_access(db: &Db, client_id: i64) -> Result<Vec<AccountAccess>, UiMessage> {
    db.read(|c| {
        let granted = access::for_client(c, client_id)?;
        Ok(accounts::list(c)?
            .into_iter()
            .map(|a| AccountAccess {
                level: granted.get(&a.id).copied().unwrap_or(0),
                account_id: a.id,
                address: a.address,
            })
            .collect())
    })
    .map_err(|e| user_error(&e))
}

fn set_access_body(db: &Db, client_id: i64, account_id: i64, level: i64) -> Result<(), UiMessage> {
    let level = parse_level(level)?;
    db.write(|tx| access::set(tx, client_id, account_id, level))
        .map_err(|e| user_error(&e))
}

fn create_client(db: &Db, name: &str, grants: &[AccessGrant]) -> Result<CreatedClient, UiMessage> {
    let name = name.trim();
    if name.is_empty() {
        return Err(UiMessage::new(Code::NoName));
    }
    if name.chars().count() > CLIENT_NAME_MAX {
        return Err(UiMessage::new(Code::NameTooLong));
    }
    let levels = grants
        .iter()
        .map(|g| Ok((g.account_id, parse_level(g.level)?)))
        .collect::<Result<Vec<_>, UiMessage>>()?;
    let (client, token) = db
        .write(|tx| {
            let (client, token) = clients::create(tx, name, unix_now())?;
            for (account_id, level) in &levels {
                access::set(tx, client.id, *account_id, *level)?;
            }
            Ok((client, token))
        })
        .map_err(|e| user_error(&e))?;
    Ok(CreatedClient { client, token })
}

fn revoke_client(db: &Db, client_id: i64) -> Result<(), UiMessage> {
    db.write(|tx| clients::revoke(tx, client_id, unix_now()))
        .map_err(|e| match e {
            Error::NotFound => UiMessage::new(Code::ClientNotFound),
            other => user_error(&other),
        })
}

/// Carries the password: deliberately no `Debug`.
#[derive(Deserialize)]
pub struct AddAccountInput {
    pub address: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub username: String,
    pub password: String,
    /// Optional outgoing server; all empty = none (sending then fails until it is set).
    #[serde(default)]
    pub smtp_host: Option<String>,
    #[serde(default)]
    pub smtp_port: Option<u32>,
    #[serde(default)]
    pub smtp_security: Option<SmtpSecurity>,
}

/// Trims the input and checks the fields; the IMAP security is always TLS. The SMTP fields
/// are checked like `save_smtp`, but not tested.
fn validate(input: &AddAccountInput) -> Result<NewAccount, UiMessage> {
    let address = input.address.trim();
    let host = input.imap_host.trim();
    let username = input.username.trim();
    let has_both_sides = address
        .split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty());
    if !has_both_sides {
        return Err(UiMessage::new(Code::InvalidAddress));
    }
    if host.is_empty() {
        return Err(UiMessage::new(Code::NoImapHost));
    }
    if input.imap_port == 0 {
        return Err(UiMessage::new(Code::InvalidPort));
    }
    if username.is_empty() {
        return Err(UiMessage::new(Code::NoUsername));
    }
    if input.password.is_empty() {
        return Err(UiMessage::new(Code::NoPassword));
    }
    let smtp = settings_commands::smtp::optional_smtp(
        input.smtp_host.as_deref(),
        input.smtp_port,
        input.smtp_security,
    )?;
    Ok(NewAccount {
        address: address.to_string(),
        imap_host: host.to_string(),
        imap_port: input.imap_port,
        imap_security: ImapSecurity::Tls,
        username: username.to_string(),
        smtp,
    })
}

/// Runs blocking work (database, keyring) off the async executor.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| Error::Invalid(format!("task failed: {e}")))?
}

/// Like `blocking`, for bodies that already return a `UiMessage`.
pub(crate) async fn blocking_msg<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, UiMessage> + Send + 'static,
) -> Result<T, UiMessage> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| UiMessage::new(Code::Internal))?
}

/// Maps a core error to a short message; internals are dropped.
pub(crate) fn user_error(e: &Error) -> UiMessage {
    match e {
        Error::NotFound => UiMessage::new(Code::NotFound),
        _ => UiMessage::new(Code::Internal),
    }
}

/// Maps a failed IMAP connect to a message; the password never reaches the text.
fn imap_error(e: SyncError, password: &str) -> UiMessage {
    match e {
        SyncError::Auth => UiMessage::new(Code::Auth),
        SyncError::Connection(m) => {
            let m = if password.is_empty() {
                m
            } else {
                m.replace(password, "***")
            };
            UiMessage::new(Code::ServerUnreachable).with("detail", m)
        }
        _ => UiMessage::new(Code::ServerUnexpected),
    }
}

fn imap_config(new: &NewAccount, password: &str) -> ImapConfig {
    ImapConfig {
        host: new.imap_host.clone(),
        port: new.imap_port,
        security: new.imap_security,
        username: new.username.clone(),
        password: password.to_string(),
    }
}

/// Opens a test connection and logs out again, so wrong input fails before anything is stored.
async fn test_connection(new: &NewAccount, password: &str) -> Result<(), UiMessage> {
    let source = ImapSource::connect(&imap_config(new, password))
        .await
        .map_err(|e| imap_error(e, password))?;
    source.logout().await;
    Ok(())
}

/// Result of the outgoing-server check of `check_account`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpCheck {
    Ok,
    Failed,
    NotConfigured,
}

/// What `check_account` found: counts from the IMAP server and the SMTP login result.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct AccountCheck {
    pub folders: u32,
    pub inbox_messages: u32,
    pub smtp: SmtpCheck,
}

/// Login, folder count and INBOX message count (one `STATUS`), then logout.
async fn check_imap(cfg: &ImapConfig) -> Result<ImapOverview, UiMessage> {
    let mut source = ImapSource::connect(cfg)
        .await
        .map_err(|e| imap_error(e, &cfg.password))?;
    let overview = source
        .overview()
        .await
        .map_err(|e| imap_error(e, &cfg.password));
    source.logout().await;
    overview
}

async fn check_smtp(new: &NewAccount, password: &str) -> SmtpCheck {
    match &new.smtp {
        None => SmtpCheck::NotConfigured,
        Some(s) => match test_smtp(s, &new.username, password).await {
            Ok(()) => SmtpCheck::Ok,
            Err(_) => SmtpCheck::Failed,
        },
    }
}

/// Tests the entered settings without saving anything (no database row, no keyring entry).
/// An IMAP failure is an error; an SMTP failure only shows in `smtp`.
#[tauri::command]
pub async fn check_account(input: AddAccountInput) -> Result<AccountCheck, UiMessage> {
    let new = validate(&input)?;
    let o = check_imap(&imap_config(&new, &input.password)).await?;
    Ok(AccountCheck {
        folders: o.folders,
        inbox_messages: o.inbox_messages,
        smtp: check_smtp(&new, &input.password).await,
    })
}

#[tauri::command]
pub async fn add_account(
    input: AddAccountInput,
    state: State<'_, AppState>,
) -> Result<AccountStatus, UiMessage> {
    let new = validate(&input)?;
    test_connection(&new, &input.password).await?;

    let db = state.db.clone();
    let id = blocking(move || {
        db.write(|tx| {
            let taken = accounts::list(tx)?
                .iter()
                .any(|a| a.address.eq_ignore_ascii_case(&new.address));
            if taken {
                return Err(Error::Invalid(DUPLICATE.into()));
            }
            accounts::insert(tx, &new, unix_now())
        })
    })
    .await
    .map_err(|e| match e {
        Error::Invalid(m) if m == DUPLICATE => UiMessage::new(Code::Duplicate),
        other => user_error(&other),
    })?;

    let secrets = state.secrets.clone();
    let password = input.password;
    if blocking(move || secrets.set_password(id, &password))
        .await
        .is_err()
    {
        let db = state.db.clone();
        // Best effort: a left-over row without password would only show an auth error.
        let _ = blocking(move || db.write(|tx| accounts::delete(tx, id))).await;
        return Err(UiMessage::new(Code::Keyring));
    }

    state.supervisor.start_account(id).await;

    let db = state.db.clone();
    blocking(move || db.read(|c| status::account_status(c, id)))
        .await
        .map_err(|e| user_error(&e))
}

/// Deletes the row first, then the password: a left-over keyring entry is harmless, a row
/// without password is not. A failing keyring delete is therefore ignored.
fn delete_account(
    db: &Db,
    secrets: &dyn SecretStore,
    cache: &AttachmentCache,
    account_id: i64,
) -> Result<(), Error> {
    // The account's mails and (by cascade) their attachment rows go in this transaction;
    // mails shared with another account stay.
    db.write(|tx| accounts::delete(tx, account_id))?;
    let _ = secrets.delete_password(account_id);
    // Best effort: a failing sweep must not fail the removal; the next start sweeps again.
    if let Ok(live) = db.read(attachments::all_ids) {
        let _ = cache.sweep(&live);
    }
    Ok(())
}

#[tauri::command]
pub async fn remove_account(
    account_id: i64,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    state.supervisor.stop_account(account_id).await;

    let (db, secrets, att) = (
        state.db.clone(),
        state.secrets.clone(),
        state.attachments.clone(),
    );
    let removed =
        blocking(move || delete_account(&db, secrets.as_ref(), att.cache(), account_id)).await;
    // Also after a failure: the sweep may have removed files, so the cached size is stale.
    state.overview.invalidate_storage();
    if let Err(e) = removed {
        // Keep the account usable: its loop was stopped only for the removal.
        state.supervisor.start_account(account_id).await;
        return Err(user_error(&e));
    }
    style_commands::forget_account(&state.style_jobs, account_id);
    // A stopped loop sends no further change, so the windows learn about the removal here.
    events::emit_status(&app, &state.db).await;
    Ok(())
}

#[tauri::command]
pub async fn update_password(
    account_id: i64,
    password: String,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking(move || db.read(|c| accounts::get(c, account_id)).map(|_| ()))
        .await
        .map_err(|e| user_error(&e))?;

    let secrets = state.secrets.clone();
    blocking(move || secrets.set_password(account_id, &password))
        .await
        .map_err(|_| UiMessage::new(Code::Keyring))?;

    state.supervisor.sync_now(account_id);
    Ok(())
}

#[tauri::command]
pub async fn get_status(state: State<'_, AppState>) -> Result<Vec<AccountStatus>, UiMessage> {
    let db = state.db.clone();
    blocking(move || db.read(status::all_status))
        .await
        .map_err(|e| user_error(&e))
}

#[tauri::command]
pub async fn sync_now(account_id: i64, state: State<'_, AppState>) -> Result<(), UiMessage> {
    state.supervisor.sync_now(account_id);
    Ok(())
}

#[tauri::command]
pub async fn get_index_status(state: State<'_, AppState>) -> Result<IndexOverview, UiMessage> {
    let src = state.overview.clone();
    blocking(move || index_overview(&src))
        .await
        .map_err(|e| user_error(&e))
}

#[tauri::command]
pub async fn set_embed_threads(
    threads: u32,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<IndexOverview, UiMessage> {
    let src = state.overview.clone();
    let overview = blocking_msg(move || apply_embed_threads(&src, threads)).await?;
    let _ = app.emit(events::INDEX_CHANGED, overview.clone());
    Ok(overview)
}

#[tauri::command]
pub async fn list_activity(
    kind: Option<String>,
    before_id: Option<i64>,
    state: State<'_, AppState>,
) -> Result<Vec<ActivityEntry>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || activity_page(&db, kind.as_deref(), before_id)).await
}

/// Agent actions newer than the last one the user saw (the badge in the sidebar).
#[tauri::command]
pub async fn get_activity_unseen(state: State<'_, AppState>) -> Result<u32, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || {
        db.read(|c| activity::count_agent_since(c, settings::get_activity_seen(c)?))
            .map_err(|e| user_error(&e))
    })
    .await
}

/// Marks the activity up to `id` as seen; an older id than the stored one changes nothing.
#[tauri::command]
pub async fn mark_activity_seen(id: i64, state: State<'_, AppState>) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || {
        db.write(|tx| settings::set_activity_seen(tx, id))
            .map_err(|e| user_error(&e))
    })
    .await
}

#[tauri::command]
pub async fn get_message_view(
    message_id: i64,
    state: State<'_, AppState>,
) -> Result<MessageView, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || message_view(&db, message_id)).await
}

#[tauri::command]
pub async fn list_mcp_clients(state: State<'_, AppState>) -> Result<Vec<Client>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || client_list(&db)).await
}

#[tauri::command]
pub async fn create_mcp_client(
    name: String,
    access: Option<Vec<AccessGrant>>,
    state: State<'_, AppState>,
) -> Result<CreatedClient, UiMessage> {
    let db = state.db.clone();
    let grants = access.unwrap_or_default();
    blocking_msg(move || create_client(&db, &name, &grants)).await
}

#[tauri::command]
pub async fn get_account_access(
    account_id: i64,
    state: State<'_, AppState>,
) -> Result<Vec<AgentAccess>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || account_access(&db, account_id)).await
}

#[tauri::command]
pub async fn get_client_access(
    client_id: i64,
    state: State<'_, AppState>,
) -> Result<Vec<AccountAccess>, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || client_access(&db, client_id)).await
}

#[tauri::command]
pub async fn set_access(
    client_id: i64,
    account_id: i64,
    level: i64,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || set_access_body(&db, client_id, account_id, level)).await
}

#[tauri::command]
pub async fn revoke_mcp_client(
    client_id: i64,
    state: State<'_, AppState>,
) -> Result<(), UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || revoke_client(&db, client_id)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(address: &str, host: &str, port: u16) -> AddAccountInput {
        AddAccountInput {
            address: address.into(),
            imap_host: host.into(),
            imap_port: port,
            username: " user ".into(),
            password: "secret".into(),
            smtp_host: None,
            smtp_port: None,
            smtp_security: None,
        }
    }

    #[test]
    fn add_account_takes_optional_smtp_settings() {
        assert_eq!(
            validate(&input("a@b.at", "imap.b.at", 993)).unwrap().smtp,
            None
        );
        let mut i = input("a@b.at", "imap.b.at", 993);
        i.smtp_host = Some(" smtp.b.at ".into());
        i.smtp_port = Some(587);
        i.smtp_security = Some(SmtpSecurity::StartTls);
        let smtp = validate(&i).unwrap().smtp.unwrap();
        assert_eq!(
            (smtp.host.as_str(), smtp.port, smtp.security),
            ("smtp.b.at", 587, SmtpSecurity::StartTls)
        );
        i.smtp_security = Some(SmtpSecurity::Plain);
        assert_eq!(validate(&i).unwrap_err(), UiMessage::new(Code::SmtpPlain));
        i.smtp_security = Some(SmtpSecurity::Tls);
        i.smtp_port = Some(0);
        assert_eq!(
            validate(&i).unwrap_err(),
            UiMessage::new(Code::SmtpPort)
                .with("min", 1)
                .with("max", 65535)
        );
    }

    #[test]
    fn trims_and_accepts_valid_input() {
        let a = validate(&input(" a@b.at ", " imap.b.at ", 993)).unwrap();
        assert_eq!(a.address, "a@b.at");
        assert_eq!(a.imap_host, "imap.b.at");
        assert_eq!(a.imap_port, 993);
        assert_eq!(a.username, "user");
        assert_eq!(a.imap_security, ImapSecurity::Tls);
    }

    #[test]
    fn rejects_address_without_at() {
        let e = validate(&input("ab.at", "imap.b.at", 993)).unwrap_err();
        assert_eq!(e, UiMessage::new(Code::InvalidAddress));
    }

    #[test]
    fn rejects_empty_host() {
        let e = validate(&input("a@b.at", "  ", 993)).unwrap_err();
        assert_eq!(e, UiMessage::new(Code::NoImapHost));
    }

    #[test]
    fn rejects_address_without_local_part_or_domain() {
        for a in ["@b.at", "a@", " @ ", "@"] {
            let e = validate(&input(a, "imap.b.at", 993)).unwrap_err();
            assert_eq!(e, UiMessage::new(Code::InvalidAddress), "{a}");
        }
    }

    #[test]
    fn rejects_empty_username_and_password() {
        let mut i = input("a@b.at", "imap.b.at", 993);
        i.username = "  ".into();
        assert_eq!(validate(&i).unwrap_err(), UiMessage::new(Code::NoUsername));
        let mut i = input("a@b.at", "imap.b.at", 993);
        i.password = String::new();
        assert_eq!(validate(&i).unwrap_err(), UiMessage::new(Code::NoPassword));
    }

    // ---- check_account ---------------------------------------------------------------------

    fn plain_cfg(port: u16, user: &str) -> ImapConfig {
        ImapConfig {
            host: "127.0.0.1".into(),
            port,
            security: ImapSecurity::Plain,
            username: user.into(),
            password: "secret".into(),
        }
    }

    async fn closed_port() -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    }

    #[test]
    fn check_maps_a_rejected_login_to_auth() {
        assert_eq!(
            imap_error(SyncError::Auth, "secret"),
            UiMessage::new(Code::Auth)
        );
        assert_eq!(
            imap_error(SyncError::Protocol("x".into()), "secret"),
            UiMessage::new(Code::ServerUnexpected)
        );
    }

    #[tokio::test]
    async fn check_maps_an_unreachable_server_without_the_password() {
        let port = closed_port().await;
        let e = check_imap(&plain_cfg(port, "u")).await.unwrap_err();
        assert_eq!(e.code, Code::ServerUnreachable);
        assert!(!format!("{e:?}").contains("secret"));
        // A server text echoing the password is redacted.
        let e = imap_error(
            SyncError::Connection("login secret failed".into()),
            "secret",
        );
        assert!(!format!("{e:?}").contains("secret"));
    }

    #[tokio::test]
    async fn an_smtp_failure_does_not_fail_the_check() {
        use mailbrain_core::db::accounts::SmtpSettings;
        let mut new = validate(&input("a@example.com", "imap.example.com", 993)).unwrap();
        assert_eq!(check_smtp(&new, "secret").await, SmtpCheck::NotConfigured);
        new.smtp = Some(SmtpSettings {
            host: "127.0.0.1".into(),
            port: closed_port().await,
            security: SmtpSecurity::Plain,
        });
        assert_eq!(check_smtp(&new, "secret").await, SmtpCheck::Failed);
    }

    #[test]
    fn the_check_serialises_with_snake_case_smtp() {
        let c = AccountCheck {
            folders: 12,
            inbox_messages: 1840,
            smtp: SmtpCheck::NotConfigured,
        };
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            r#"{"folders":12,"inbox_messages":1840,"smtp":"not_configured"}"#
        );
    }

    /// Records whether the account row still existed when the password was deleted.
    struct OrderCheck {
        db: Db,
        id: i64,
        row_present_at_delete: std::sync::Mutex<Option<bool>>,
    }

    impl SecretStore for OrderCheck {
        fn set_password(&self, _: i64, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
        fn get_password(&self, _: i64) -> mailbrain_core::Result<Option<String>> {
            Ok(None)
        }
        fn delete_password(&self, _: i64) -> mailbrain_core::Result<()> {
            let present = self.db.read(|c| accounts::get(c, self.id)).is_ok();
            *self.row_present_at_delete.lock().unwrap() = Some(present);
            Err(Error::Secret("keyring locked".into()))
        }
        fn set_secret(&self, _: &str, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
        fn get_secret(&self, _: &str) -> mailbrain_core::Result<Option<String>> {
            Ok(None)
        }
        fn delete_secret(&self, _: &str) -> mailbrain_core::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn removal_deletes_the_row_before_the_password() {
        let db = Db::open_in_memory().unwrap();
        let new = validate(&input("a@b.at", "imap.b.at", 993)).unwrap();
        let id = db.write(|tx| accounts::insert(tx, &new, 1)).unwrap();
        let store = OrderCheck {
            db: db.clone(),
            id,
            row_present_at_delete: Default::default(),
        };
        // The keyring failure does not fail the removal.
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(tmp.path().join("cache"), Arc::new(|| 1_000));
        delete_account(&db, &store, &cache, id).unwrap();
        assert_eq!(*store.row_present_at_delete.lock().unwrap(), Some(false));
        assert!(db.read(accounts::list).unwrap().is_empty());
    }

    /// An account with one mail (key `key`, folder `INBOX`) that has one attachment, whose
    /// file is cached. Returns the account id, the message id and the attachment id.
    fn account_with_cached_attachment(
        db: &Db,
        cache: &AttachmentCache,
        address: &str,
        key: &str,
    ) -> (i64, i64, i64) {
        use mailbrain_core::db::{folders, messages};
        use mailbrain_core::mail::model::PartInfo;
        let new = validate(&input(address, "imap.b.at", 993)).unwrap();
        let account = db.write(|tx| accounts::insert(tx, &new, 1)).unwrap();
        let part = PartInfo {
            part: "2".into(),
            mime_type: "application/pdf".into(),
            charset: None,
            encoding: None,
            size: 10,
            filename: Some("a.pdf".into()),
            is_attachment: true,
            disposition: Some("attachment".into()),
        };
        let (message, attachment) = db
            .write(|tx| {
                let folder = folders::upsert(tx, account, "INBOX", None)?;
                let new_message = messages::NewMessage {
                    message_key: key.into(),
                    message_id_header: None,
                    from: None,
                    to: vec![],
                    cc: vec![],
                    subject: None,
                    date: Some(1),
                    in_reply_to: None,
                    references: None,
                };
                let (message, _) = messages::upsert_message(tx, &new_message, 1)?;
                messages::upsert_location(tx, message, folder, 1, &[], &[])?;
                attachments::sync_for_message(
                    tx,
                    message,
                    std::slice::from_ref(&part),
                    Some(1),
                    1_000_000,
                    |_, _| true,
                )?;
                let attachment = attachments::for_message(tx, message)?[0].id;
                Ok((message, attachment))
            })
            .unwrap();
        cache.put(attachment, b"original").unwrap().unwrap();
        (account, message, attachment)
    }

    #[test]
    fn removing_an_account_deletes_its_cached_attachments_only() {
        let db = Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(tmp.path().join("cache"), Arc::new(|| 1_000));
        let (first, _, first_att) = account_with_cached_attachment(&db, &cache, "a@b.at", "k1");
        let (_, _, second_att) = account_with_cached_attachment(&db, &cache, "c@d.at", "k2");
        let secrets = mailbrain_core::secrets::MemoryStore::default();

        delete_account(&db, &secrets, &cache, first).unwrap();

        assert_eq!(cache.get(first_att), None);
        assert!(cache.get(second_att).is_some());
    }

    #[test]
    fn a_mail_shared_with_another_account_keeps_its_cache_file() {
        use mailbrain_core::db::{folders, messages};
        let db = Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(tmp.path().join("cache"), Arc::new(|| 1_000));
        let (first, message, attachment) =
            account_with_cached_attachment(&db, &cache, "a@b.at", "shared");
        // The same mail (same key) is also located in a second account.
        let new = validate(&input("c@d.at", "imap.b.at", 993)).unwrap();
        db.write(|tx| {
            let second = accounts::insert(tx, &new, 1)?;
            let folder = folders::upsert(tx, second, "INBOX", None)?;
            messages::upsert_location(tx, message, folder, 1, &[], &[])
        })
        .unwrap();
        let secrets = mailbrain_core::secrets::MemoryStore::default();

        delete_account(&db, &secrets, &cache, first).unwrap();

        assert!(cache.get(attachment).is_some());
        assert_eq!(db.read(attachments::all_ids).unwrap().len(), 1);
    }

    #[test]
    fn rejects_port_zero() {
        let e = validate(&input("a@b.at", "imap.b.at", 0)).unwrap_err();
        assert_eq!(e, UiMessage::new(Code::InvalidPort));
    }

    fn live_account(db: &Db, address: &str) -> i64 {
        let new = validate(&input(address, "imap.b.at", 993)).unwrap();
        db.write(|tx| accounts::insert(tx, &new, 1)).unwrap()
    }

    #[test]
    fn account_access_lists_every_live_agent_with_zero_default() {
        let db = Db::open_in_memory().unwrap();
        let acc = live_account(&db, "a@example.com");
        let zed = create_client(&db, "Zed", &[]).unwrap().client;
        let amy = create_client(&db, "amy", &[]).unwrap().client;
        let gone = create_client(&db, "Gone", &[]).unwrap().client;
        set_access_body(&db, zed.id, acc, 2).unwrap();
        set_access_body(&db, gone.id, acc, 3).unwrap();
        revoke_client(&db, gone.id).unwrap();
        let got = account_access(&db, acc).unwrap();
        assert_eq!(
            got,
            vec![
                AgentAccess {
                    client_id: amy.id,
                    name: "amy".into(),
                    level: 0
                },
                AgentAccess {
                    client_id: zed.id,
                    name: "Zed".into(),
                    level: 2
                },
            ]
        );
        let per_client = client_access(&db, zed.id).unwrap();
        assert_eq!(
            per_client,
            vec![AccountAccess {
                account_id: acc,
                address: "a@example.com".into(),
                level: 2
            }]
        );
    }

    #[test]
    fn create_client_with_access_is_one_transaction() {
        let db = Db::open_in_memory().unwrap();
        let a = live_account(&db, "a@example.com");
        let b = live_account(&db, "b@example.com");
        let g = |account_id, level| AccessGrant { account_id, level };
        let ok = create_client(&db, "Agent", &[g(a, 1), g(b, 3)]).unwrap();
        let levels: Vec<u8> = client_access(&db, ok.client.id)
            .unwrap()
            .iter()
            .map(|x| x.level)
            .collect();
        assert_eq!(levels, vec![1, 3]);

        for bad in [
            vec![g(a, 1), g(b, 4)],
            vec![g(a, 1), g(b, -1)],
            vec![g(a, 1), g(999, 1)],
        ] {
            assert!(create_client(&db, "Other", &bad).is_err());
            assert_eq!(
                client_list(&db).unwrap().len(),
                1,
                "nothing created for {bad:?}"
            );
        }
    }

    #[test]
    fn set_access_zero_removes() {
        let db = Db::open_in_memory().unwrap();
        let acc = live_account(&db, "a@example.com");
        let cl = create_client(&db, "Agent", &[]).unwrap().client;
        set_access_body(&db, cl.id, acc, 3).unwrap();
        assert_eq!(client_access(&db, cl.id).unwrap()[0].level, 3);
        set_access_body(&db, cl.id, acc, 0).unwrap();
        assert_eq!(client_access(&db, cl.id).unwrap()[0].level, 0);
        assert_eq!(
            set_access_body(&db, cl.id, acc, 4).unwrap_err(),
            UiMessage::new(Code::Level)
        );
        assert!(set_access_body(&db, cl.id, 999, 1).is_err());
    }

    #[test]
    fn create_client_returns_token_and_list_never_does() {
        let db = Db::open_in_memory().unwrap();
        let created = create_client(&db, "  Claude Code  ", &[]).unwrap();
        assert_eq!(created.client.name, "Claude Code");
        assert!(created.token.starts_with("mb_"), "token shape");
        assert!(created.token.len() > 20);

        let listed = client_list(&db).unwrap();
        assert_eq!(listed, vec![created.client.clone()]);
        let json = serde_json::to_string(&listed).unwrap();
        assert!(!json.contains(&created.token));
        assert!(!json.contains("token"), "{json}");
    }

    #[test]
    fn revoke_unknown_client_is_a_coded_error() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(
            revoke_client(&db, 42).unwrap_err(),
            UiMessage::new(Code::ClientNotFound)
        );

        let created = create_client(&db, "agent", &[]).unwrap();
        revoke_client(&db, created.client.id).unwrap();
        assert!(client_list(&db).unwrap()[0].revoked_at.is_some());
    }

    #[test]
    fn empty_client_name_is_a_coded_error() {
        let db = Db::open_in_memory().unwrap();
        for name in ["", "   "] {
            let e = create_client(&db, name, &[]).err().unwrap();
            assert_eq!(e, UiMessage::new(Code::NoName), "{name:?}");
        }
        let e = create_client(&db, &"x".repeat(61), &[]).err().unwrap();
        assert_eq!(e, UiMessage::new(Code::NameTooLong));
        assert!(client_list(&db).unwrap().is_empty());
    }

    #[test]
    fn message_view_of_missing_mail_is_a_coded_error() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(
            message_view(&db, 4711).unwrap_err(),
            UiMessage::new(Code::MailGone)
        );
    }

    #[test]
    fn list_activity_rejects_unknown_kind() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(
            activity_page(&db, Some("delete"), None).unwrap_err(),
            UiMessage::new(Code::UnknownFilter)
        );
        assert!(activity_page(&db, Some("read"), None).unwrap().is_empty());
        assert!(activity_page(&db, Some("write"), Some(10))
            .unwrap()
            .is_empty());
        assert!(activity_page(&db, None, None).unwrap().is_empty());
    }

    fn write_file(path: &std::path::Path, len: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; len]).unwrap();
    }

    #[test]
    fn process_meter_returns_the_last_value_within_the_minimum_interval() {
        let mut meter = ProcessMeter::default();
        let first = meter.sample();
        // Memory changes between the calls; a refresh inside the interval would show it.
        let mut ballast = vec![0u8; 64 * 1024 * 1024];
        ballast.iter_mut().step_by(4096).for_each(|b| *b = 1);
        let second = meter.sample();
        assert_eq!(first, second);
        drop(ballast);
    }

    #[test]
    fn storage_sizes_sum_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DataPaths::new(tmp.path());
        write_file(&paths.db, 1000);
        write_file(&tmp.path().join("mailbrain.sqlite-wal"), 200);
        write_file(&tmp.path().join("mailbrain.sqlite-shm"), 30);
        write_file(&paths.vectors.join("a.lance"), 400);
        write_file(&paths.vectors.join("data").join("deep").join("b.lance"), 50);
        // `models/` does not exist: counts as 0

        let s = storage(&paths);
        assert_eq!(s.db_bytes, 1230);
        assert_eq!(s.vectors_bytes, 450);
        assert_eq!(s.model_bytes, 0);
        assert_eq!(s.attachment_cache_bytes, 0);
        write_file(&paths.attachment_cache.join("12"), 60);
        write_file(&paths.attachment_cache.join("13"), 5);
        assert_eq!(storage(&paths).attachment_cache_bytes, 65);

        write_file(&paths.models.join("m.onnx"), 7);
        assert_eq!(storage(&paths).model_bytes, 7);
    }

    #[test]
    fn dir_size_counts_a_file_that_is_still_being_written() {
        use std::io::Write;

        let tmp = tempfile::tempdir().unwrap();
        let mut file = std::fs::File::create(tmp.path().join("model.onnx.part")).unwrap();
        file.write_all(&vec![1u8; 1024 * 1024]).unwrap();
        file.flush().unwrap();
        // The handle stays open, as during a download.
        assert!(dir_size_live(tmp.path()) >= 1024 * 1024);
        drop(file);
    }

    #[test]
    fn dir_size_sums_nested_files_from_the_directory_entries() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(&tmp.path().join("a.lance"), 400);
        write_file(&tmp.path().join("data").join("deep").join("b.lance"), 50);
        assert_eq!(dir_size(tmp.path()), 450);
        assert_eq!(dir_size_live(tmp.path()), 450);
        assert_eq!(dir_size(&tmp.path().join("missing")), 0);
    }

    /// An action service that never reaches a server: no passwords are stored.
    fn offline_actions(db: &Db) -> Arc<mailbrain_core::actions::service::ActionService> {
        use mailbrain_core::actions::service::{ActionService, ImapActionConnector};
        use mailbrain_core::actions::smtp::LettreSender;
        Arc::new(ActionService::new(
            db.clone(),
            Arc::new(mailbrain_core::secrets::MemoryStore::default()),
            Arc::new(ImapActionConnector),
            Arc::new(LettreSender),
            Arc::new(|_| {}),
        ))
    }

    fn offline_attachments(
        db: &Db,
    ) -> Arc<mailbrain_core::attachments::service::AttachmentService> {
        use mailbrain_core::attachments::cache::AttachmentCache;
        use mailbrain_core::attachments::service::AttachmentService;
        let dir = std::env::temp_dir().join("mailbrain-test-attachments");
        Arc::new(AttachmentService::new(
            db.clone(),
            offline_actions(db),
            AttachmentCache::new(dir.join("cache"), Arc::new(|| 1_000_000)),
            Arc::new(move || dir.join("save")),
        ))
    }

    #[test]
    fn index_overview_reports_mcp_error_when_bind_failed() {
        use mailbrain_core::index::embed::FakeProvider;
        use mailbrain_core::index::vectors::MemoryStore;

        let tmp = tempfile::tempdir().unwrap();
        let paths = DataPaths::new(tmp.path());
        let db = Db::open(&paths.db).unwrap();
        let embedder = SharedEmbedder::new(Arc::new(FakeProvider::new("fake")));
        let deps = McpDeps {
            db: db.clone(),
            embedder: embedder.clone(),
            store: Arc::new(MemoryStore::default()),
            attachments: offline_attachments(&db),
            actions: offline_actions(&db),
        };
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();

        let started = tauri::async_runtime::block_on(start_mcp(deps, port));
        assert!(started.server.is_none());
        assert_eq!(started.url, None);
        let msg = UiMessage::new(Code::PortInUse).with("port", port);
        assert_eq!(started.error, Some(msg.clone()));

        let source = OverviewSource {
            db,
            embedder,
            mcp_url: started.url,
            mcp_error: started.error,
            stdio_path: None,
            vectors_error: Some(UiMessage::new(Code::Vectors)),
            paths,
            meter: Arc::default(),
            threads_lock: Arc::default(),
            storage_cache: OverviewSource::new_storage_cache(),
        };
        let overview = index_overview(&source).unwrap();
        assert_eq!(overview.mcp_url, None);
        assert_eq!(overview.mcp_error, Some(msg));
        assert_eq!(overview.vectors_error, Some(UiMessage::new(Code::Vectors)));
        assert_eq!(overview.index.messages, 0);
        assert_eq!(overview.model_state, ModelState::Unloaded);
        assert!(overview.storage.db_bytes > 0);
    }

    #[test]
    fn port_in_use_carries_the_port() {
        use mailbrain_core::index::embed::FakeProvider;
        use mailbrain_core::index::vectors::MemoryStore;

        let db = Db::open_in_memory().unwrap();
        let deps = McpDeps {
            db: db.clone(),
            embedder: SharedEmbedder::new(Arc::new(FakeProvider::new("fake"))),
            store: Arc::new(MemoryStore::default()),
            attachments: offline_attachments(&db),
            actions: offline_actions(&db),
        };
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        let started = tauri::async_runtime::block_on(start_mcp(deps, port));
        assert_eq!(
            started.error,
            Some(UiMessage::new(Code::PortInUse).with("port", port))
        );
    }

    fn fake_source(tmp: &std::path::Path) -> OverviewSource {
        use mailbrain_core::index::embed::FakeProvider;

        let paths = DataPaths::new(tmp);
        OverviewSource {
            db: Db::open(&paths.db).unwrap(),
            embedder: SharedEmbedder::new(Arc::new(FakeProvider::new("fake"))),
            mcp_url: None,
            mcp_error: None,
            stdio_path: None,
            vectors_error: None,
            paths,
            meter: Arc::default(),
            threads_lock: Arc::default(),
            storage_cache: OverviewSource::new_storage_cache(),
        }
    }

    #[test]
    fn index_overview_reuses_the_storage_sizes_within_the_ttl() {
        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        let first = index_overview(&src).unwrap().storage;
        // A file added after the first walk is not seen until the cache expires.
        std::fs::create_dir_all(&src.paths.attachment_cache).unwrap();
        std::fs::write(src.paths.attachment_cache.join("x.bin"), [0u8; 65]).unwrap();
        let second = index_overview(&src).unwrap().storage;
        assert_eq!(second.attachment_cache_bytes, first.attachment_cache_bytes);
        assert_eq!(first.attachment_cache_bytes, 0);
        assert_eq!(storage(&src.paths).attachment_cache_bytes, 65);
    }

    #[test]
    fn model_and_database_sizes_are_fresh_within_the_ttl() {
        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        let first = index_overview(&src).unwrap().storage;
        assert_eq!(first.model_bytes, 0);
        // The download bar follows the models folder on every overview.
        write_file(&src.paths.models.join("model.onnx.part"), 7);
        let db_before = first.db_bytes;
        let second = index_overview(&src).unwrap().storage;
        assert_eq!(second.model_bytes, 7);
        src.db
            .write(|tx| {
                tx.execute_batch(
                    "CREATE TABLE grow (x BLOB); INSERT INTO grow VALUES (zeroblob(100000));",
                )?;
                Ok(())
            })
            .unwrap();
        let third = index_overview(&src).unwrap().storage;
        assert!(
            third.db_bytes > db_before,
            "{} {}",
            third.db_bytes,
            db_before
        );
    }

    #[test]
    fn clearing_the_attachment_cache_drops_the_cached_size() {
        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        write_file(&src.paths.attachment_cache.join("12"), 65);
        assert_eq!(
            index_overview(&src).unwrap().storage.attachment_cache_bytes,
            65
        );
        std::fs::remove_file(src.paths.attachment_cache.join("12")).unwrap();
        assert_eq!(
            index_overview(&src).unwrap().storage.attachment_cache_bytes,
            65
        );
        src.invalidate_storage();
        assert_eq!(
            index_overview(&src).unwrap().storage.attachment_cache_bytes,
            0
        );
    }

    #[test]
    fn index_overview_reports_model_size_compute_and_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let overview = index_overview(&fake_source(tmp.path())).unwrap();
        assert_eq!(overview.model_expected_bytes, 1000);
        assert_eq!(
            overview.compute,
            Compute {
                device: "CPU".into(),
                threads: 1,
                logical_cpus: logical_cpus(),
            }
        );
        assert!(overview.usage.memory_bytes > 0);
    }

    #[test]
    fn embed_threads_default_is_half_and_setting_round_trips() {
        use mailbrain_core::db::settings;

        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        let cpus = logical_cpus();
        assert_eq!(embed_threads(&src.db).unwrap(), (cpus / 2).max(1));

        let overview = apply_embed_threads(&src, cpus).unwrap();
        assert_eq!(
            overview.compute,
            Compute {
                device: "CPU".into(),
                threads: cpus,
                logical_cpus: cpus,
            }
        );
        assert_eq!(src.embedder.threads(), cpus);
        assert_eq!(
            src.db.read(settings::get_embed_threads).unwrap(),
            Some(cpus)
        );
        assert_eq!(embed_threads(&src.db).unwrap(), cpus);

        // A value from a machine with more cores is capped to this one.
        src.db
            .write(|tx| settings::set_embed_threads(tx, cpus + 4))
            .unwrap();
        assert_eq!(embed_threads(&src.db).unwrap(), cpus);
    }

    #[test]
    fn two_saves_in_a_row_leave_database_provider_and_overview_in_agreement() {
        use mailbrain_core::db::settings;

        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        let cpus = logical_cpus();
        for n in [cpus, 1] {
            let overview = apply_embed_threads(&src, n).unwrap();
            assert_eq!(src.db.read(settings::get_embed_threads).unwrap(), Some(n));
            assert_eq!(src.embedder.threads(), n);
            assert_eq!(overview.compute.threads, n);
        }
    }

    #[test]
    fn set_embed_threads_rejects_out_of_range_with_a_coded_error() {
        use mailbrain_core::db::settings;

        let tmp = tempfile::tempdir().unwrap();
        let src = fake_source(tmp.path());
        let cpus = logical_cpus();
        let msg = UiMessage::new(Code::ThreadsRange).with("max", cpus);
        for n in [0, cpus + 1] {
            assert_eq!(apply_embed_threads(&src, n).unwrap_err(), msg, "{n}");
        }
        assert_eq!(src.db.read(settings::get_embed_threads).unwrap(), None);
        assert_eq!(src.embedder.threads(), 1);
    }

    #[test]
    fn cpu_percent_stays_within_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let source = fake_source(tmp.path());
        for _ in 0..2 {
            let u = index_overview(&source).unwrap().usage;
            assert!((0.0..=100.0).contains(&u.cpu_percent), "{}", u.cpu_percent);
        }
    }

    #[test]
    fn mcp_server_on_a_free_port_reports_its_url() {
        use mailbrain_core::index::embed::FakeProvider;
        use mailbrain_core::index::vectors::MemoryStore;

        let db = Db::open_in_memory().unwrap();
        let deps = McpDeps {
            db: db.clone(),
            embedder: SharedEmbedder::new(Arc::new(FakeProvider::new("fake"))),
            store: Arc::new(MemoryStore::default()),
            attachments: offline_attachments(&db),
            actions: offline_actions(&db),
        };
        tauri::async_runtime::block_on(async {
            let started = start_mcp(deps, 0).await;
            assert_eq!(started.error, None);
            let server = started.server.unwrap();
            let expected = format!("http://127.0.0.1:{}/mcp", server.local_addr().port());
            assert_eq!(started.url.as_deref(), Some(expected.as_str()));
            server.shutdown().await;
        });
    }
}
