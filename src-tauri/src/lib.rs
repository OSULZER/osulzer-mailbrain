//! Desktop shell: tray, single instance and the commands the frontend calls.

mod bridge;
mod build_info;
mod commands;
mod events;
mod sound;
mod startup;
mod tray;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mailbrain_backends::{FastembedProvider, LanceStore};
use mailbrain_core::actions::service::{ActionService, AttachmentSource, ImapActionConnector};
use mailbrain_core::actions::smtp::LettreSender;
use mailbrain_core::attachments::cache::AttachmentCache;
use mailbrain_core::attachments::service::AttachmentService;
use mailbrain_core::db::{accounts, settings};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::i18n::{startup_db_error, system_lang, UiLanguage};
use mailbrain_core::index::embed::SharedEmbedder;
use mailbrain_core::index::service::IndexService;
use mailbrain_core::index::vectors::{VectorError, VectorFilter, VectorRow, VectorStore};
use mailbrain_core::secrets::{KeyringStore, SecretStore};
use mailbrain_core::spam::service::SpamFilter;
use mailbrain_core::sync::supervisor::{ImapFactory, Supervisor};
use mailbrain_core::Db;
use mailbrain_mcp::McpDeps;
use tauri::{Manager, WindowEvent};

use commands::{AppState, DataPaths, OverviewSource};

/// Environment variable with which lance-core sizes its CPU pool.
const LANCE_THREADS: &str = "LANCE_CPU_THREADS";

/// How often the idle model is checked for unloading.
const UNLOAD_CHECK: Duration = Duration::from_secs(60);

/// Stand-in when the vector store cannot be opened: every call is `Unavailable`, so the
/// embed stage waits without charging mails and search falls back to full text.
struct NullStore;

fn unavailable() -> VectorError {
    VectorError::Unavailable("vector store not opened".into())
}

#[async_trait]
impl VectorStore for NullStore {
    async fn upsert(&self, _: Vec<VectorRow>) -> Result<(), VectorError> {
        Err(unavailable())
    }
    async fn delete(&self, _: &[i64]) -> Result<(), VectorError> {
        Err(unavailable())
    }
    async fn search(
        &self,
        _: &[f32],
        _: usize,
        _: VectorFilter,
    ) -> Result<Vec<(i64, f32)>, VectorError> {
        Err(unavailable())
    }
    async fn reset(&self) -> Result<(), VectorError> {
        Err(unavailable())
    }
    async fn maintain(&self) -> Result<(), VectorError> {
        Err(unavailable())
    }
    async fn count(&self) -> Result<u64, VectorError> {
        Err(unavailable())
    }
}

/// Unloads the model when only searches loaded it (the index service checks too).
fn spawn_unload_timer(embedder: SharedEmbedder) {
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(UNLOAD_CHECK);
        loop {
            tick.tick().await;
            embedder.unload_if_idle(Instant::now());
        }
    });
}

/// Builds the app's one action service and the MCP dependencies around that same instance.
fn wire_actions(
    db: Db,
    secrets: Arc<dyn SecretStore>,
    embedder: SharedEmbedder,
    store: Arc<dyn VectorStore>,
    on_change: Arc<dyn Fn(i64) + Send + Sync>,
    attachment_cache: PathBuf,
    default_save_dir: PathBuf,
) -> (Arc<ActionService>, McpDeps) {
    let actions = Arc::new(ActionService::new(
        db.clone(),
        secrets,
        Arc::new(ImapActionConnector),
        Arc::new(LettreSender),
        on_change,
    ));
    // Both closures read the settings at call time: a change applies without a restart.
    let limit_db = db.clone();
    let dir_db = db.clone();
    let attachments = Arc::new(AttachmentService::new(
        db.clone(),
        actions.clone(),
        AttachmentCache::new(
            attachment_cache,
            Arc::new(move || {
                commands::settings_commands::attachment_settings::cache_limit_bytes(&limit_db)
            }),
        ),
        Arc::new(move || {
            commands::settings_commands::attachment_settings::save_dir_now(
                &dir_db,
                &default_save_dir,
            )
        }),
    ));
    actions.set_attachment_source(Arc::downgrade(&attachments) as Weak<dyn AttachmentSource>);
    let deps = McpDeps {
        db,
        embedder,
        store,
        actions: actions.clone(),
        attachments,
    };
    (actions, deps)
}

/// Clears the attachment cache once after the database ran its one-time upgrade step: the old
/// version may have cached base64 attachments undecoded. The database remembers the clear as
/// pending until it succeeded, so a start that died before it or a failed clear leaves it to
/// the next start. Errors do not fail the start; the cache is refetched on demand.
fn clear_cache_after_upgrade(db: &Db, cache: &AttachmentCache) {
    if db.attachment_cache_clear_pending().unwrap_or(false) && cache.clear().is_ok() {
        let _ = db.attachment_cache_cleared();
    }
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let dir = app.path().app_data_dir()?;
    std::fs::create_dir_all(&dir)?;
    let paths = DataPaths::new(&dir);
    std::fs::create_dir_all(&paths.models)?;
    let db = open_database(&dir, &paths.db);
    // Computed once; the save-folder closure falls back to it when no folder is set.
    let default_save_dir = commands::settings_commands::attachment_settings::default_save_dir(
        app.path().download_dir().ok(),
        &dir,
    );
    let secrets: Arc<dyn SecretStore> = Arc::new(KeyringStore);
    let supervisor = Arc::new(Supervisor::new(db.clone(), secrets.clone(), ImapFactory));
    let (change_tx, change_rx) = tokio::sync::mpsc::unbounded_channel();
    let changes = supervisor.subscribe();
    // The thread setting is in place before the index service can load the model.
    let threads = commands::embed_threads(&db)?;
    let embedder = SharedEmbedder::new(Arc::new(FastembedProvider::new(
        paths.models.clone(),
        threads,
    )));

    // Everything below spawns tasks, so it needs the runtime context of Tauri's runtime
    // (multi-threaded, as LanceDB requires).
    let existing = db.read(accounts::list)?;
    let spam_hook = events::spam_hook(app.handle().clone(), db.clone());
    let spam_rated_hook = events::spam_rated_hook(app.handle().clone());
    let (index, spam, mcp, vectors_error, actions, attachments) =
        tauri::async_runtime::block_on(async {
            for a in &existing {
                supervisor.start_account(a.id).await;
            }
            let (store, vectors_error): (Arc<dyn VectorStore>, Option<UiMessage>) =
                match LanceStore::open(&paths.vectors, embedder.dim()).await {
                    Ok(store) => (Arc::new(store), None),
                    Err(_) => (Arc::new(NullStore), Some(UiMessage::new(Code::Vectors))),
                };
            let index = IndexService::start(
                db.clone(),
                embedder.clone(),
                store.clone(),
                supervisor.subscribe(),
            );
            let (actions, deps) = wire_actions(
                db.clone(),
                secrets.clone(),
                embedder.clone(),
                store,
                events::change_hook(change_tx),
                paths.attachment_cache.clone(),
                default_save_dir.clone(),
            );
            let attachments = deps.attachments.clone();
            let spam = SpamFilter::start(
                db.clone(),
                secrets.clone(),
                actions.clone(),
                supervisor.subscribe(),
                spam_hook,
                spam_rated_hook,
            );
            clear_cache_after_upgrade(&db, attachments.cache());
            // Files of attachments that no longer exist (left by a removal that failed to sweep).
            if let Ok(live) = db.read(mailbrain_core::db::attachments::all_ids) {
                let _ = attachments.cache().sweep(&live);
            }
            let mcp = commands::start_mcp(deps, build_info::mcp_port()).await;
            (index, spam, mcp, vectors_error, actions, attachments)
        });

    let overview = OverviewSource {
        db: db.clone(),
        embedder: embedder.clone(),
        mcp_url: mcp.url,
        mcp_error: mcp.error,
        stdio_path: bridge::installed_bridge(&dir),
        vectors_error,
        paths,
        meter: Default::default(),
        threads_lock: Default::default(),
        storage_cache: OverviewSource::new_storage_cache(),
    };
    let handle = app.handle();
    // The forwarders emit only while the main window is shown (not while it is in the tray).
    let visible = events::Visibility::new(
        handle
            .get_webview_window(tray::MAIN_WINDOW)
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(true),
    );
    let visible_rx = visible.subscribe();
    app.manage(visible);
    events::spawn_status_forwarder(handle.clone(), db.clone(), changes, visible_rx.clone());
    events::spawn_change_forwarder(handle.clone(), supervisor.clone(), change_rx);
    actions.set_style_hook(events::style_hook(handle.clone()));
    events::spawn_index_forwarder(
        handle.clone(),
        overview.clone(),
        events::merge(vec![index.subscribe(), supervisor.subscribe()]),
        visible_rx,
    );
    if let Some(server) = &mcp.server {
        events::spawn_activity_forwarder(handle.clone(), server.subscribe());
    }
    spawn_unload_timer(embedder);
    let lang = db
        .read(settings::get_ui_language)
        .unwrap_or(UiLanguage::System)
        .effective(system_lang());
    let db_for_updates = db.clone();
    // A dev build must not register itself for the login start or record its own path: it must
    // not touch the installed release's login entry (and a misconfigured `pnpm tauri dev` would
    // even share its data folder; `pnpm app:dev` uses its own).
    if !cfg!(debug_assertions) {
        startup::on_release_start(app.handle(), &db, &dir);
    }
    app.manage(AppState {
        db,
        supervisor,
        secrets,
        actions,
        index,
        spam,
        mcp: Mutex::new(mcp.server),
        overview,
        attachments,
        default_save_dir,
        style_jobs: Default::default(),
    });
    let updates = updates::create(app.handle());
    app.manage(updates.clone());
    // A dev build must not check on its own or offer installs (it would replace itself with a
    // release); "check now" in the settings still works.
    if !cfg!(debug_assertions) {
        updates::spawn_loop(app.handle().clone(), db_for_updates, updates);
    }
    tray::build(app.handle(), lang)?;
    // The window is created hidden (`tauri.conf.json`); the login start keeps it in the tray.
    if !startup::starts_hidden(&std::env::args().collect::<Vec<_>>()) {
        tray::show_main_window(app.handle());
    }
    Ok(())
}

/// Where Tauri puts `app_data_dir()`: the platform data folder plus the app identifier.
fn data_dir_for(identifier: &str) -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join(identifier))
}

/// Process-wide settings of the native libraries. Runs first in `run()`, before Tauri starts
/// any thread, because changing the environment of a running multi-threaded process is unsafe.
/// `data_dir` is where the database lives; the thread setting is read from it.
fn configure_native_libraries(data_dir: Option<&Path>) {
    // fastembed lets HF_HOME silently override the cache dir and has no option that wins over
    // it, so the variable is dropped from this process: the model must land in the models
    // folder (and `is_cached` must look where `load` writes).
    std::env::remove_var("HF_HOME");
    // The tokenizer would otherwise encode each batch on its own rayon pool over all cores,
    // past the thread setting.
    std::env::set_var("TOKENIZERS_PARALLELISM", "false");
    // LanceDB's compaction, prune and index builds run on a pool of its own that defaults to
    // all cores. lance-core reads this variable once, lazily, on first use, so it must be set
    // before the vector store is opened; a changed setting reaches it after a restart.
    if let Some(threads) = data_dir.and_then(stored_threads) {
        std::env::set_var(LANCE_THREADS, threads.to_string());
    }
}

/// The effective thread setting from the database in `data_dir`: the stored value, else the
/// default. Read without migrating or backing up: the one real `Db::open` happens in `setup`,
/// after the single-instance guard.
fn stored_threads(data_dir: &Path) -> Option<u32> {
    Some(commands::threads_setting(read_thread_setting(
        &DataPaths::new(data_dir).db,
    )))
}

/// The stored thread setting through a read-only connection; `None` when the file, the table
/// or the key is missing. Never creates the database file and runs no migration or backup.
fn read_thread_setting(path: &Path) -> Option<u32> {
    mailbrain_core::db::read_existing(path, settings::get_embed_threads).flatten()
}

/// Written to the data folder when the database cannot be opened at start; removed after a
/// successful start.
const STARTUP_ERROR_FILE: &str = "letzter-startfehler.txt";

/// In the system language: the database that holds the setting is unreadable here.
fn startup_error_text(reason: &str) -> String {
    startup_db_error(system_lang(), reason)
}

/// Best effort: the dialog (where available) is the main way the user learns about it.
fn write_startup_error(data_dir: &Path, message: &str) {
    let _ = std::fs::write(data_dir.join(STARTUP_ERROR_FILE), message);
}

fn clear_startup_error(data_dir: &Path) {
    let _ = std::fs::remove_file(data_dir.join(STARTUP_ERROR_FILE));
}

/// A native error box; blocks until it is closed.
#[cfg(windows)]
fn show_startup_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(message), wide("OSULZER Mailbrain"));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_startup_error(message: &str) {
    eprintln!("{message}");
}

/// Opens the database (backup and migration included). On failure the message, in the
/// system language, is written to `letzter-startfehler.txt` and returned; on success that file is removed.
fn try_open_database(data_dir: &Path, path: &Path) -> Result<Db, String> {
    match Db::open(path) {
        Ok(db) => {
            clear_startup_error(data_dir);
            Ok(db)
        }
        Err(e) => {
            let message = startup_error_text(&e.to_string());
            write_startup_error(data_dir, &message);
            Err(message)
        }
    }
}

/// Opens the database or tells the user why it failed and ends the process with code 1.
/// Tauri panics on any error returned from `setup`, so the process is ended here; nothing else
/// runs yet at this point of `setup`.
fn open_database(data_dir: &Path, path: &Path) -> Db {
    match try_open_database(data_dir, path) {
        Ok(db) => db,
        Err(message) => {
            show_startup_error(&message);
            std::process::exit(1);
        }
    }
}

pub fn run() {
    // reqwest has no built-in crypto provider (see `mailbrain_core::tls`).
    mailbrain_core::tls::install_ring_provider();
    let context = tauri::generate_context!();
    // Before any secret access: the keyring entries follow the app identifier (a dev build has its own).
    mailbrain_core::secrets::set_service(&context.config().identifier);
    let build = build_info::build_info(cfg!(debug_assertions), &context.config().identifier);
    if build.is_misconfigured() {
        eprintln!(
            "Mailbrain: debug build with the release identity; it would use the real data, keyring and port. Start it with `pnpm app:dev`."
        );
    }
    let data_dir = data_dir_for(&context.config().identifier);
    if let Some(dir) = &data_dir {
        let _ = std::fs::create_dir_all(dir);
    }
    configure_native_libraries(data_dir.as_deref());
    let result = tauri::Builder::default()
        // Must be registered first: a second start shows the running window and exits (a second
        // start with `--hidden` leaves the window as it is).
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !startup::starts_hidden(&args) {
                tray::show_main_window(app);
            }
        }))
        // Used only from Rust (`updates`); the window gets no updater permissions.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Used only from Rust (`open_release_page`); the window gets no opener permissions.
        .plugin(tauri_plugin_opener::init())
        // The login entry (`startup`), named after the product as before. The login start passes
        // `--hidden`, so the app comes up in the tray; on macOS as a LaunchAgent.
        .manage(startup::LoginStart::new(&context.package_info().name))
        .setup(setup)
        .on_window_event(|window, event| {
            // Closing only hides the window; "Beenden" in the tray ends the app.
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let _ = window.hide();
                    events::set_window_visible(window.app_handle(), false);
                }
                // Any focus means the window is shown (also after a show by the OS).
                WindowEvent::Focused(true) => events::set_window_visible(window.app_handle(), true),
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::add_account,
            commands::check_account,
            commands::remove_account,
            commands::update_password,
            commands::get_status,
            commands::sync_now,
            commands::get_index_status,
            commands::set_embed_threads,
            commands::list_activity,
            commands::get_activity_unseen,
            commands::mark_activity_seen,
            commands::get_message_view,
            commands::list_mcp_clients,
            commands::create_mcp_client,
            commands::get_account_access,
            commands::get_client_access,
            commands::set_access,
            commands::revoke_mcp_client,
            commands::settings_commands::get_account_settings,
            commands::settings_commands::language::get_language,
            commands::settings_commands::language::set_ui_language,
            commands::settings_commands::smtp::save_smtp,
            commands::settings_commands::account::set_display_name,
            commands::settings_commands::account::set_mail_language,
            commands::settings_commands::signatures::create_signature,
            commands::settings_commands::signatures::update_signature,
            commands::settings_commands::signature_import::list_signature_candidates,
            commands::settings_commands::signature_import::import_signature,
            commands::settings_commands::signatures::delete_signature,
            commands::settings_commands::signatures::set_default_signature,
            commands::settings_commands::recipients::add_allowed_recipient,
            commands::settings_commands::recipients::remove_allowed_recipient,
            commands::settings_commands::folder_roles::set_folder_role,
            commands::settings_commands::undo::undo_action,
            commands::settings_commands::attachment_settings::get_attachment_settings,
            commands::settings_commands::attachment_settings::set_attachment_max_mb,
            commands::settings_commands::attachment_settings::set_attachment_save_dir,
            commands::settings_commands::attachment_settings::clear_attachment_cache,
            commands::settings_commands::instructions::get_instructions_settings,
            commands::settings_commands::instructions::set_general_instructions,
            commands::settings_commands::instructions::set_account_instructions,
            commands::settings_commands::account::set_processed_keyword,
            commands::settings_commands::account::set_agent_keyword,
            commands::settings_commands::account::mark_all_processed,
            commands::spam_commands::get_spam_settings,
            commands::spam_commands::set_spam_filter,
            commands::spam_commands::set_spam_threshold,
            commands::spam_commands::get_spam_ratings,
            commands::spam_commands::set_spam_sound,
            commands::spam_commands::get_spam_today,
            commands::style_commands::get_style_settings,
            commands::style_commands::set_style_generator,
            commands::style_commands::save_style_guide_text,
            commands::style_commands::reset_style_guide_edit,
            commands::style_commands::generate_style_guides,
            commands::llm_commands::list_llm_servers,
            commands::llm_commands::add_llm_server,
            commands::llm_commands::update_llm_server,
            commands::llm_commands::set_llm_server_key,
            commands::llm_commands::remove_llm_server,
            commands::llm_commands::list_llm_server_models,
            commands::llm_commands::test_llm_server,
            commands::llm_commands::get_llm_tasks,
            commands::llm_commands::set_llm_task,
            commands::llm_commands::set_style_char_budget,
            updates::get_update_status,
            updates::check_for_update,
            updates::set_update_check,
            updates::dismiss_update,
            updates::install_update,
            updates::open_release_page,
            build_info::get_build_info,
            startup::get_autostart,
            startup::set_autostart,
        ])
        .run(context);
    // A failed build ends the process with an error code instead of a panic. (A failed database
    // open never gets here: `open_database` ends the process itself.)
    if let Err(e) = result {
        eprintln!("Mailbrain: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use mailbrain_core::index::vectors::{VectorError, VectorFilter, VectorStore};

    use super::{configure_native_libraries, wire_actions, NullStore};

    /// Every command in `generate_handler!` must also be in `build.rs` and allowed in the
    /// default capability; otherwise Tauri rejects the call at runtime (UI tests mock the
    /// backend and would not notice).
    #[test]
    fn every_registered_command_is_permitted() {
        let lib = include_str!("lib.rs");
        let start =
            lib.find("generate_handler![").expect("handler list") + "generate_handler![".len();
        let end = start + lib[start..].find(']').expect("end of handler list");
        let build = include_str!("../build.rs");
        let caps = include_str!("../capabilities/default.json");
        let names: Vec<&str> = lib[start..end]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|path| path.rsplit("::").next().unwrap())
            .collect();
        for command in [
            "get_spam_settings",
            "set_spam_filter",
            "set_spam_sound",
            "get_spam_today",
            "set_spam_threshold",
            "get_spam_ratings",
            "list_llm_servers",
            "add_llm_server",
            "update_llm_server",
            "set_llm_server_key",
            "remove_llm_server",
            "list_llm_server_models",
            "test_llm_server",
            "get_llm_tasks",
            "set_llm_task",
            "set_style_char_budget",
        ] {
            assert!(names.contains(&command), "{command} is not registered");
        }
        for removed in [
            "get_llm_settings",
            "set_llm_settings",
            "set_llm_api_key",
            "list_llm_models",
            "test_llm_endpoint",
        ] {
            assert!(!names.contains(&removed), "{removed} is still registered");
            assert!(
                !build.contains(&format!("\"{removed}\"")),
                "{removed} is still in build.rs"
            );
            assert!(
                !caps.contains(&format!("\"allow-{}\"", removed.replace('_', "-"))),
                "{removed} is still allowed"
            );
        }
        let mut missing = Vec::new();
        for name in names {
            if !build.contains(&format!("\"{name}\"")) {
                missing.push(format!("{name}: build.rs"));
            }
            if !caps.contains(&format!("\"allow-{}\"", name.replace('_', "-"))) {
                missing.push(format!("{name}: capabilities/default.json"));
            }
        }
        assert!(
            missing.is_empty(),
            "commands without permission: {missing:?}"
        );
    }

    #[test]
    fn mcp_and_app_share_one_action_service() {
        use std::sync::Arc;

        use mailbrain_core::index::embed::{FakeProvider, SharedEmbedder};
        use mailbrain_core::index::vectors::MemoryStore;
        use mailbrain_core::Db;

        let db = Db::open_in_memory().unwrap();
        let (actions, deps) = wire_actions(
            db,
            Arc::new(mailbrain_core::secrets::MemoryStore::default()),
            SharedEmbedder::new(Arc::new(FakeProvider::new("fake"))),
            Arc::new(MemoryStore::default()),
            Arc::new(|_| {}),
            std::env::temp_dir().join("mailbrain-wire-test"),
            std::env::temp_dir().join("Mailbrain"),
        );
        // One instance: the per-account locks are shared by agent and app actions.
        assert!(Arc::ptr_eq(&actions, &deps.actions));
    }

    #[test]
    fn null_store_is_unavailable_for_every_call() {
        let unavailable =
            |r: Result<(), VectorError>| matches!(r, Err(VectorError::Unavailable(_)));
        tauri::async_runtime::block_on(async {
            let s = NullStore;
            assert!(unavailable(s.upsert(Vec::new()).await));
            assert!(unavailable(s.delete(&[1]).await));
            assert!(unavailable(
                s.search(&[0.0], 5, VectorFilter::default())
                    .await
                    .map(|_| ())
            ));
            assert!(unavailable(s.reset().await));
            assert!(unavailable(s.maintain().await));
            assert!(unavailable(s.count().await.map(|_| ())));
        });
    }

    #[test]
    fn native_library_settings_are_set_before_anything_starts() {
        use crate::commands::{embed_threads, DataPaths};
        use mailbrain_core::db::settings;
        use mailbrain_core::Db;

        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&DataPaths::new(tmp.path()).db).unwrap();
        db.write(|tx| settings::set_embed_threads(tx, 1)).unwrap();
        let expected = embed_threads(&db).unwrap().to_string();
        drop(db);

        std::env::set_var("HF_HOME", tmp.path());
        std::env::remove_var("TOKENIZERS_PARALLELISM");
        std::env::remove_var("LANCE_CPU_THREADS");
        configure_native_libraries(Some(tmp.path()));
        assert!(std::env::var_os("HF_HOME").is_none());
        assert_eq!(
            std::env::var("TOKENIZERS_PARALLELISM").as_deref(),
            Ok("false")
        );
        assert_eq!(
            std::env::var("LANCE_CPU_THREADS").as_deref(),
            Ok(expected.as_str())
        );

        // No readable data folder: LanceDB keeps its default.
        std::env::remove_var("LANCE_CPU_THREADS");
        configure_native_libraries(None);
        assert!(std::env::var_os("LANCE_CPU_THREADS").is_none());
    }

    #[test]
    fn the_attachment_cache_is_cleared_only_in_the_start_of_the_upgrade() {
        use std::sync::Arc;

        use mailbrain_core::attachments::cache::AttachmentCache;
        use mailbrain_core::Db;

        use crate::commands::DataPaths;

        let tmp = tempfile::tempdir().unwrap();
        let paths = DataPaths::new(tmp.path());
        let cache = AttachmentCache::new(paths.attachment_cache.clone(), Arc::new(|| 1000));
        // Left by the old version, possibly undecoded.
        cache.put(1, b"raw").unwrap().unwrap();
        let db = Db::open(&paths.db).unwrap();
        super::clear_cache_after_upgrade(&db, &cache);
        assert_eq!(cache.get(1), None);
        drop(db);

        cache.put(1, b"decoded").unwrap().unwrap();
        let db = Db::open(&paths.db).unwrap();
        super::clear_cache_after_upgrade(&db, &cache);
        assert!(cache.get(1).is_some());
    }

    #[test]
    fn a_start_that_died_before_the_clear_leaves_it_to_the_next_start() {
        use std::sync::Arc;

        use mailbrain_core::attachments::cache::AttachmentCache;
        use mailbrain_core::Db;

        use crate::commands::DataPaths;

        let tmp = tempfile::tempdir().unwrap();
        let paths = DataPaths::new(tmp.path());
        let cache = AttachmentCache::new(paths.attachment_cache.clone(), Arc::new(|| 1000));
        cache.put(1, b"raw").unwrap().unwrap();
        // The upgrade step ran, then the app died before it reached the clear.
        drop(Db::open(&paths.db).unwrap());

        let db = Db::open(&paths.db).unwrap();
        assert!(!db.upgraded_on_open());
        super::clear_cache_after_upgrade(&db, &cache);
        assert_eq!(cache.get(1), None);
    }

    fn files_in(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn thread_setting_is_read_without_migrating_or_backing_up() {
        use crate::commands::DataPaths;
        use mailbrain_core::db::settings;
        use mailbrain_core::Db;

        let tmp = tempfile::tempdir().unwrap();
        let path = DataPaths::new(tmp.path()).db;
        let db = Db::open(&path).unwrap();
        db.write(|tx| {
            settings::set_embed_threads(tx, 1)?;
            // Looks like a database one version behind: a real open would back it up.
            tx.execute(
                "UPDATE meta SET value = '7' WHERE key = 'schema_version'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        drop(db);
        let before = files_in(tmp.path());

        assert_eq!(super::read_thread_setting(&path), Some(1));
        assert_eq!(super::stored_threads(tmp.path()), Some(1));
        assert_eq!(files_in(tmp.path()), before);
        let version = mailbrain_core::db::read_existing(&path, |c| {
            Ok(c.query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get::<_, String>(0),
            )?)
        });
        assert_eq!(version.as_deref(), Some("7"));
    }

    #[test]
    fn missing_database_gives_no_setting_and_creates_nothing() {
        use crate::commands::DataPaths;

        let tmp = tempfile::tempdir().unwrap();
        let path = DataPaths::new(tmp.path()).db;
        assert_eq!(super::read_thread_setting(&path), None);
        // Without a stored value the default applies, as for a fresh database.
        assert_eq!(
            super::stored_threads(tmp.path()),
            Some(crate::commands::threads_setting(None))
        );
        assert!(files_in(tmp.path()).is_empty());
        // A file without the settings table gives no setting either.
        std::fs::write(&path, b"").unwrap();
        assert_eq!(super::read_thread_setting(&path), None);
        assert_eq!(files_in(tmp.path()), vec!["mailbrain.sqlite".to_string()]);
    }

    #[test]
    fn startup_error_file_is_written_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let msg = super::startup_error_text("disk full");
        assert_eq!(
            msg,
            mailbrain_core::i18n::startup_db_error(
                mailbrain_core::i18n::system_lang(),
                "disk full"
            )
        );
        super::write_startup_error(tmp.path(), "erste");
        super::write_startup_error(tmp.path(), &msg);
        let file = tmp.path().join(super::STARTUP_ERROR_FILE);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), msg);
        super::clear_startup_error(tmp.path());
        assert!(!file.exists());
        // Nothing to remove is fine.
        super::clear_startup_error(tmp.path());
    }

    #[test]
    fn a_failed_open_writes_the_message_file_and_a_good_open_removes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(super::STARTUP_ERROR_FILE);
        // A directory where the database file should be cannot be opened.
        let blocked = tmp.path().join("blocked.sqlite");
        std::fs::create_dir(&blocked).unwrap();
        let message = super::try_open_database(tmp.path(), &blocked)
            .err()
            .unwrap();
        // The text follows the system language, so take its frame from the same function.
        let frame = super::startup_db_error(super::system_lang(), "\u{0}");
        let (head, tail) = frame.split_once('\u{0}').unwrap();
        assert!(
            message.starts_with(head) && message.ends_with(tail) && message.len() > frame.len(),
            "{message}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), message);
        let good = tmp.path().join("mailbrain.sqlite");
        drop(super::try_open_database(tmp.path(), &good).unwrap());
        assert!(!file.exists());
    }

    fn security() -> serde_json::Value {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        conf["app"]["security"].clone()
    }

    #[test]
    fn dev_csp_allows_the_vite_dev_server_and_its_hmr_socket() {
        let dev = security()["devCsp"].as_str().unwrap().to_string();
        assert!(dev.contains("ws://localhost:1420"), "{dev}");
        assert!(
            dev.contains("script-src 'self' http://localhost:1420"),
            "{dev}"
        );
        assert!(dev.contains("object-src 'none'"), "{dev}");
    }

    #[test]
    fn production_csp_stays_strict() {
        let csp = security()["csp"].as_str().unwrap().to_string();
        assert!(!csp.contains("localhost:1420"), "{csp}");
        assert!(!csp.contains("ws:"), "{csp}");
        assert!(csp.contains("script-src 'self';"), "{csp}");
    }
}
