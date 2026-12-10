//! SQLite wrapper: WAL mode, foreign keys, embedded migrations.
//! Methods are synchronous; async callers use `Db::off_thread`.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction};
use rusqlite_migration::{HookError, Migrations, M};

use crate::Result;

pub mod access;
pub mod accounts;
pub mod activity;
pub mod attachments;
pub mod chunks;
pub mod clients;
pub mod drafts;
pub mod folders;
pub mod llm_servers;
pub mod messages;
pub mod processed;
pub mod queue;
pub mod recipients;
pub mod settings;
pub mod signatures;
pub mod spam;
pub mod style_guides;
pub mod threads;

fn migration_list() -> Vec<M<'static>> {
    vec![
        M::up(include_str!("migrations/001_init.sql")),
        M::up(include_str!("migrations/002_folder_sync_markers.sql")),
        M::up(include_str!("migrations/003_search_index.sql")),
        M::up(include_str!("migrations/004_write_actions.sql")),
        M::up(include_str!("migrations/005_signature_images.sql")),
        M::up(include_str!("migrations/006_attachments.sql")),
        M::up(include_str!("migrations/007_automation.sql")),
        M::up(include_str!("migrations/008_status_indexes.sql")),
        M::up(include_str!("migrations/009_folder_skip_sync.sql")),
        M::up(include_str!("migrations/010_signature_source.sql")),
        M::up(include_str!("migrations/011_style_guides.sql")),
        M::up(include_str!("migrations/012_location_seen.sql")),
        M::up(include_str!("migrations/013_list_order_index.sql")),
        M::up(include_str!("migrations/014_reply_headers.sql")),
        M::up_with_hook(
            include_str!("migrations/015_own_sender_threads.sql"),
            |tx: &rusqlite::Transaction| {
                threads::rebuild(tx).map_err(|e| HookError::Hook(e.to_string()))
            },
        ),
        M::up(include_str!("migrations/016_mail_language.sql")),
        M::up(include_str!("migrations/017_draft_language.sql")),
        M::up(include_str!("migrations/018_agent_access.sql")),
        M::up(include_str!("migrations/019_processed_per_account.sql")),
        M::up(include_str!("migrations/020_agent_keyword.sql")),
        M::up(include_str!("migrations/021_signature_file.sql")),
        M::up(include_str!("migrations/022_spam_filter.sql")),
        M::up(include_str!("migrations/023_llm_servers.sql")),
    ]
}

fn migrations() -> Migrations<'static> {
    Migrations::new(migration_list())
}

/// Number of `backup-schema*.sqlite` files kept next to the database.
pub const BACKUPS_KEPT: usize = 2;

const BACKUP_PREFIX: &str = "backup-schema";
const BACKUP_SUFFIX: &str = ".sqlite";

/// UTC timestamp `YYYYMMDD-HHMMSS` for backup file names.
fn backup_stamp() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Sort key of a file name `backup-schema{n}-{YYYYMMDD-HHMMSS}[-{k}].sqlite`, if it is one:
/// the timestamp, then the same-second counter (absent = 1).
fn backup_file_key(name: &str) -> Option<(String, u32)> {
    let rest = name
        .strip_prefix(BACKUP_PREFIX)?
        .strip_suffix(BACKUP_SUFFIX)?;
    let mut parts = rest.split('-');
    let (version, date, clock) = (parts.next()?, parts.next()?, parts.next()?);
    let counter = match parts.next() {
        None => 1,
        Some(k) if !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => k.parse().ok()?,
        Some(_) => return None,
    };
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    (parts.next().is_none()
        && !version.is_empty()
        && digits(version, version.len())
        && digits(date, 8)
        && digits(clock, 6))
    .then(|| (format!("{date}-{clock}"), counter))
}

/// The schema version of an existing database file, or `None` when it has no
/// `meta`/`schema_version` (fresh or empty file: nothing to protect).
fn existing_schema_version(path: &Path) -> Result<Option<usize>> {
    if !path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(None);
    }
    let v: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    match v {
        None => Ok(None),
        // Fail closed: an unreadable version must not lead to a migration without a backup.
        Some(v) => v.trim().parse().map(Some).map_err(|_| {
            crate::Error::Internal("schema_version in meta is not a number".to_string())
        }),
    }
}

const BACKUP_TMP_SUFFIX: &str = ".sqlite.tmp";

/// Removes partial backups (`backup-schema*.sqlite.tmp`) left by a killed run.
fn remove_stale_backup_tmp(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let is_file = e.file_type().map(|t| t.is_file()).unwrap_or(false);
        let name = e.file_name().to_string_lossy().into_owned();
        if is_file && name.starts_with(BACKUP_PREFIX) && name.ends_with(BACKUP_TMP_SUFFIX) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Free bytes available to this user on the volume holding `dir`; `None` when unknown.
#[cfg(windows)]
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call; the two optional
    // out-pointers may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// No free-space query on other platforms: the backup is attempted and fails on its own.
#[cfg(not(windows))]
fn free_space(_dir: &Path) -> Option<u64> {
    None
}

/// Size of the database including its write-ahead log: about what `VACUUM INTO` writes.
fn db_size(path: &Path) -> u64 {
    let len = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    len(path) + len(Path::new(&wal))
}

/// Writes `backup-schema{old}-{stamp}.sqlite` next to `path` when the file database has a
/// pending migration. Returns the backup path, or `None` when none is needed. Any failure
/// is an error: a migration must never run without its backup. `free_space` reports the free
/// bytes of a folder's volume (`None`: unknown, the backup is attempted).
fn backup_before_migration(
    path: &Path,
    stamp: &str,
    free_space: fn(&Path) -> Option<u64>,
) -> Result<Option<std::path::PathBuf>> {
    let fail = |e: &dyn std::fmt::Display| {
        crate::Error::Internal(format!("backup before migration failed: {e}"))
    };
    let Some(old) = existing_schema_version(path).map_err(|e| fail(&e))? else {
        return Ok(None);
    };
    if old >= migration_list().len() {
        return Ok(None);
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    remove_stale_backup_tmp(dir);
    // Checked before VACUUM starts: a full disk must not be found out halfway through.
    let size = db_size(path);
    let need = size + size / 10;
    if free_space(dir).is_some_and(|free| free < need) {
        let mb = need.div_ceil(1024 * 1024);
        return Err(fail(&format!(
            "not enough free disk space (need about {mb} MB)"
        )));
    }
    // Never overwrite an existing backup: a same-second collision gets `-2`, `-3`, ...
    let base = format!("{BACKUP_PREFIX}{old}-{stamp}");
    let mut target = dir.join(format!("{base}{BACKUP_SUFFIX}"));
    let mut n = 2;
    while target.exists() {
        target = dir.join(format!("{base}-{n}{BACKUP_SUFFIX}"));
        n += 1;
    }
    // Write under a name the pruning pattern does not match and rename only on success, so a
    // crash can never leave a partial file that looks like a good backup.
    let mut tmp_name = target.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp_name);
    let result = Connection::open(path).and_then(|conn| {
        conn.busy_timeout(Duration::from_millis(5000))?;
        // `VACUUM INTO` needs a target that does not exist yet.
        conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
    });
    if let Err(e) = result {
        // Only a file can be our partial output; an occupied directory is left alone.
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(&e));
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(&e));
    }
    Ok(Some(target))
}

/// Deletes all but the [`BACKUPS_KEPT`] newest `backup-schema*.sqlite` files in `dir`;
/// files with other names are never touched.
fn prune_backups(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut found: Vec<((String, u32), std::path::PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            Some((backup_file_key(&name)?, e.path()))
        })
        .collect();
    found.sort();
    let excess = found.len().saturating_sub(BACKUPS_KEPT);
    for (_, p) in found.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/// The next id for `table` (`messages` or `threads`): one above the high-water mark in
/// `meta` (`<table>_last_id`) and above every existing id; records it as the new mark.
/// Ids are never reused, so an id held outside the process never points at another row.
/// Runs inside the caller's write transaction, so a rolled-back insert keeps the old mark.
pub(crate) fn next_id(c: &Connection, table: &'static str) -> Result<i64> {
    debug_assert!(matches!(table, "messages" | "threads"));
    let key = format!("{table}_last_id");
    // The cache keys on the SQL text: one entry per table, as `table` is one of two literals.
    let id: i64 = c
        .prepare_cached(&format!(
            "SELECT MAX(COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1), 0),
                        COALESCE((SELECT MAX(id) FROM {table}), 0)) + 1"
        ))?
        .query_row([&key], |r| r.get(0))?;
    c.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute(rusqlite::params![key, id.to_string()])?;
    Ok(id)
}

/// Runs `f` on a read-only connection to an existing database file. Never creates the database
/// file and runs no migration or backup; SQLite may create empty `-wal`/`-shm` side files of a
/// WAL database. `None` when the file is missing, cannot be opened, or `f` fails (e.g. a table
/// that does not exist yet).
pub fn read_existing<T>(path: &Path, f: impl FnOnce(&Connection) -> Result<T>) -> Option<T> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_millis(5000)).ok()?;
    f(&conn).ok()
}

/// Read-only connections next to the single writer (file databases only).
const READERS: usize = 4;

/// The blocking task panicked or was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskFailed;

#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    writer: Mutex<Connection>,
    /// Empty for in-memory databases: `read` then uses the writer.
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
    /// The one-time upgrade step ran in this open.
    upgraded: bool,
}

/// `meta` key set by the one-time upgrade step for databases of the version before review
/// package 1.
const UPGRADE_REVIEW1_KEY: &str = "upgrade_review1_done";

/// One-time data fix, once per database: the old version stored the examined HIGHESTMODSEQ
/// before the flag reconcile, the current one reads it as "the reconcile for this value
/// finished". Forgetting every stored value makes each folder reconcile once. One write
/// transaction with the key; `true` when it ran (also for a fresh database, where it only sets
/// the key).
fn upgrade_review1(conn: &mut Connection) -> Result<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let done: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
        [UPGRADE_REVIEW1_KEY],
        |r| r.get(0),
    )?;
    if done {
        return Ok(false);
    }
    tx.execute("UPDATE folders SET highestmodseq = NULL", [])?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '1')",
        [UPGRADE_REVIEW1_KEY],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, '1')",
        [CACHE_CLEAR_PENDING_KEY],
    )?;
    tx.commit()?;
    Ok(true)
}

/// `meta` key set by the upgrade step and removed once the app cleared the attachment cache.
/// It outlives a start that died between the two, so a later start still clears.
const CACHE_CLEAR_PENDING_KEY: &str = "attachment_cache_clear_pending";

/// `synchronous` of the single writer. Deliberately FULL, not NORMAL: with NORMAL a power loss
/// or OS crash can roll back the last commits, and the message/thread/chunk ids they handed out
/// (to an agent, or into LanceDB) would be issued again for other rows ("ids are never reused").
const WRITER_SYNCHRONOUS: &str = "FULL";
/// Readers never commit, so their setting only matters for checkpoints; NORMAL is harmless.
const READER_SYNCHRONOUS: &str = "NORMAL";

/// Distinct `prepare_cached` statements per connection stay below this (rusqlite's default is 16).
const STATEMENT_CACHE_CAPACITY: usize = 64;

fn configure(conn: &Connection, synchronous: &str) -> Result<()> {
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", synchronous)?;
    Ok(())
}

impl Db {
    /// Runs `f` with a clone of this handle on tokio's blocking pool.
    pub async fn off_thread<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> T + Send + 'static,
    ) -> std::result::Result<T, TaskFailed> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db))
            .await
            .map_err(|_| TaskFailed)
    }

    pub fn open(path: &Path) -> Result<Db> {
        Self::open_stamped(path, &backup_stamp())
    }

    fn open_stamped(path: &Path, stamp: &str) -> Result<Db> {
        Self::open_checked(path, stamp, free_space)
    }

    fn open_checked(path: &Path, stamp: &str, free_space: fn(&Path) -> Option<u64>) -> Result<Db> {
        let backup = backup_before_migration(path, stamp, free_space)?;
        let writer = Self::init(Connection::open(path)?)?;
        if backup.is_some() {
            prune_backups(path.parent().unwrap_or_else(|| Path::new(".")));
        }
        // Readers are opened after the migration so they see the final schema.
        let mut readers = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&conn, READER_SYNCHRONOUS)?;
            readers.push(Mutex::new(conn));
        }
        Ok(Self::build(writer, readers))
    }

    pub fn open_in_memory() -> Result<Db> {
        Ok(Self::build(
            Self::init(Connection::open_in_memory()?)?,
            Vec::new(),
        ))
    }

    /// Configures the writer and migrates; also reports whether the upgrade step ran.
    fn init(mut conn: Connection) -> Result<(Connection, bool)> {
        configure(&conn, WRITER_SYNCHRONOUS)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        migrations().to_latest(&mut conn)?;
        let upgraded = upgrade_review1(&mut conn)?;
        // Cheap; gives the planner fresh statistics. Plain `PRAGMA optimize` analyses a table
        // once and never again; 0x10012 re-checks every table and re-analyses one whose size
        // changed tenfold, under the analysis row limit (0x10002 would analyse without it).
        // Best effort: statistics are optional, so a busy database must not fail the open.
        let _ = conn.execute_batch("PRAGMA optimize=0x10012");
        Ok((conn, upgraded))
    }

    fn build(writer: (Connection, bool), readers: Vec<Mutex<Connection>>) -> Db {
        let (writer, upgraded) = writer;
        Db {
            inner: Arc::new(Inner {
                writer: Mutex::new(writer),
                readers,
                next_reader: AtomicUsize::new(0),
                upgraded,
            }),
        }
    }

    /// Whether this open ran the one-time upgrade step ([`UPGRADE_REVIEW1_KEY`]).
    pub fn upgraded_on_open(&self) -> bool {
        self.inner.upgraded
    }

    /// Whether the attachment cache still has to be cleared after the upgrade step: it may
    /// hold undecoded copies of the old version. Stays true until
    /// [`Db::attachment_cache_cleared`], also across starts.
    pub fn attachment_cache_clear_pending(&self) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
                [CACHE_CLEAR_PENDING_KEY],
                |r| r.get(0),
            )?)
        })
    }

    /// Records that the app cleared the attachment cache after the upgrade step.
    pub fn attachment_cache_cleared(&self) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM meta WHERE key = ?1", [CACHE_CLEAR_PENDING_KEY])?;
            Ok(())
        })
    }

    fn lock_writer(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock must not brick the database handle.
        self.inner.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on a read-only connection (file databases) so reads never queue
    /// behind the writer; in-memory databases use the single connection.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let readers = &self.inner.readers;
        if readers.is_empty() {
            return f(&self.lock_writer());
        }
        for r in readers {
            match r.try_lock() {
                Ok(g) => return f(&g),
                Err(TryLockError::Poisoned(e)) => return f(&e.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
        }
        let i = self.inner.next_reader.fetch_add(1, Ordering::Relaxed) % readers.len();
        let g = readers[i].lock().unwrap_or_else(|e| e.into_inner());
        f(&g)
    }

    /// Runs `f` in one transaction; commits on `Ok`, rolls back on `Err`.
    pub fn write<T>(&self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut conn = self.lock_writer();
        let tx = conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn off_thread_runs_with_the_db_and_reports_a_panic() {
        let db = Db::open_in_memory().unwrap();
        let n = db
            .off_thread(|db| {
                db.read(|c| Ok(c.query_row("SELECT 41 + 1", [], |r| r.get::<_, i64>(0))?))
                    .unwrap()
            })
            .await;
        assert_eq!(n, Ok(42));
        let r = db.off_thread(|_| -> i64 { panic!("boom") }).await;
        assert_eq!(r, Err(TaskFailed));
    }

    #[test]
    fn open_applies_schema() {
        let db = Db::open_in_memory().unwrap();
        let v: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(v, migration_list().len().to_string());
    }

    #[test]
    fn migrations_are_valid() {
        migrations().validate().unwrap();
    }

    #[test]
    fn version_1_database_with_meta_markers_upgrades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![M::up(include_str!("migrations/001_init.sql"))])
                .to_latest(&mut conn)
                .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       created_at) VALUES ('a@x.de', 'h', 993, 'tls', 'a', 1);
                 INSERT INTO folders (account_id, path, uidvalidity) VALUES (1, 'INBOX', 7);
                 INSERT INTO meta (key, value) VALUES ('synced_uidnext:1:7', '50'),
                                                      ('backfill_done:1:7', '1'),
                                                      ('other', 'kept');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let (version, markers, other): (String, i64, i64) = db
            .read(|c| {
                Ok((
                    c.query_row(
                        "SELECT value FROM meta WHERE key='schema_version'",
                        [],
                        |r| r.get(0),
                    )?,
                    c.query_row(
                        "SELECT COUNT(*) FROM meta WHERE key LIKE 'synced_uidnext:%'
                           OR key LIKE 'backfill_done:%'",
                        [],
                        |r| r.get(0),
                    )?,
                    c.query_row("SELECT COUNT(*) FROM meta WHERE key='other'", [], |r| {
                        r.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!(
            (version, markers, other),
            (migration_list().len().to_string(), 0, 1)
        );
        let f = db.read(|c| folders::list(c, 1)).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].uidvalidity, Some(7));
        assert_eq!((f[0].synced_uidnext, f[0].backfill_done), (None, false));
    }

    #[test]
    fn version_3_database_upgrades_to_4_and_keeps_all_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![
                M::up(include_str!("migrations/001_init.sql")),
                M::up(include_str!("migrations/002_folder_sync_markers.sql")),
                M::up(include_str!("migrations/003_search_index.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       permission_level, created_at)
                   VALUES ('a@x.de', 'h', 993, 'tls', 'a', 2, 1);
                 INSERT INTO folders (account_id, path, role, uidvalidity)
                   VALUES (1, 'INBOX', 'inbox', 7);
                 INSERT INTO messages (id, message_key, created_at, subject) VALUES (1, 'k', 1, 'S');
                 INSERT INTO message_locations (message_id, folder_id, uid) VALUES (1, 1, 5);
                 INSERT INTO activity_log (ts, client_name, tool, kind, params_json, ok, result)
                   VALUES (5, 'c', 't', 'read', '{}', 1, 'ok');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let (version, msgs, locs, folders_n, acts): (String, i64, i64, i64, i64) = db
            .read(|c| {
                let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
                Ok((
                    c.query_row(
                        "SELECT value FROM meta WHERE key='schema_version'",
                        [],
                        |r| r.get(0),
                    )?,
                    n("SELECT COUNT(*) FROM messages"),
                    n("SELECT COUNT(*) FROM message_locations"),
                    n("SELECT COUNT(*) FROM folders"),
                    n("SELECT COUNT(*) FROM activity_log"),
                ))
            })
            .unwrap();
        assert_eq!(
            (version, msgs, locs, folders_n, acts),
            (migration_list().len().to_string(), 1, 1, 1, 1)
        );
        let a = db.read(|c| accounts::get(c, 1)).unwrap();
        assert_eq!(
            (a.permission_level, a.smtp, a.display_name),
            (2, None, None)
        );
        // old activity rows carry no undo data
        let log = db.read(|c| activity::list(c, None, None, 10, 100)).unwrap();
        assert_eq!(
            (log.len(), log[0].undo_available, log[0].undone),
            (1, false, false)
        );
        // new tables exist and work
        db.write(|c| {
            signatures::create(c, 1, "S", "t", None, 1)?;
            recipients::add(c, 1, "@x.de", 1)?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn version_4_database_upgrades_to_5_and_keeps_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![
                M::up(include_str!("migrations/001_init.sql")),
                M::up(include_str!("migrations/002_folder_sync_markers.sql")),
                M::up(include_str!("migrations/003_search_index.sql")),
                M::up(include_str!("migrations/004_write_actions.sql")),
                M::up(include_str!("migrations/005_signature_images.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       permission_level, created_at)
                   VALUES ('a@x.de', 'h', 993, 'tls', 'a', 2, 1);
                 INSERT INTO signatures (account_id, name, text, html, is_default, created_at)
                   VALUES (1, 'Std', 'Gruss', '<b>x</b>', 1, 5);
                 INSERT INTO allowed_recipients (account_id, entry, created_at)
                   VALUES (1, '@x.de', 1);
                 INSERT INTO activity_log (ts, client_name, tool, kind, params_json, ok, result)
                   VALUES (5, 'c', 't', 'read', '{}', 1, 'ok');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let version: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(version, migration_list().len().to_string());
        db.write(|c| {
            let all = signatures::list(c, 1)?;
            assert_eq!(all.len(), 1);
            assert_eq!(
                (
                    all[0].text.as_str(),
                    all[0].html.as_deref(),
                    all[0].is_default
                ),
                ("Gruss", Some("<b>x</b>"), true)
            );
            assert!(signatures::images(c, all[0].id)?.is_empty());
            signatures::add_image(c, all[0].id, "logo", "image/png", &[1, 2])?;
            assert_eq!(signatures::images(c, all[0].id)?.len(), 1);
            let n: i64 =
                c.query_row("SELECT COUNT(*) FROM allowed_recipients", [], |r| r.get(0))?;
            assert_eq!(n, 1);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM activity_log", [], |r| r.get(0))?;
            assert_eq!(n, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn version_5_database_upgrades_to_6_and_keeps_chunks_fts_and_id_mark() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![
                M::up(include_str!("migrations/001_init.sql")),
                M::up(include_str!("migrations/002_folder_sync_markers.sql")),
                M::up(include_str!("migrations/003_search_index.sql")),
                M::up(include_str!("migrations/004_write_actions.sql")),
                M::up(include_str!("migrations/005_signature_images.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       created_at) VALUES ('a@x.de', 'h', 993, 'tls', 'a', 1);
                 INSERT INTO folders (account_id, path, uidvalidity) VALUES (1, 'INBOX', 7);
                 INSERT INTO messages (id, message_key, created_at) VALUES (1, 'k', 1);
                 INSERT INTO chunks (message_id, seq, context, text)
                   VALUES (1, 0, 'Betreff: Rechnung', 'Größe und Ärger'),
                          (1, 1, 'Betreff: Rechnung', 'Lieferung'),
                          (1, 2, 'Betreff: Rechnung', 'zuletzt');
                 DELETE FROM chunks WHERE id = 3;
                 DELETE FROM vector_tombstones;",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.write(|tx| {
            let v: String = tx.query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(v, migration_list().len().to_string());
            let rows: Vec<(i64, String, Option<i64>)> = tx
                .prepare("SELECT id, text, attachment_id FROM chunks ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?;
            assert_eq!(
                rows,
                vec![
                    (1, "Größe und Ärger".to_string(), None),
                    (2, "Lieferung".to_string(), None)
                ]
            );
            assert_eq!(fts_hits(tx, "arger"), 1);
            assert_eq!(fts_hits(tx, "lieferung"), 1);
            assert_eq!(fts_hits(tx, "zuletzt"), 0);
            let tombs: i64 =
                tx.query_row("SELECT COUNT(*) FROM vector_tombstones", [], |r| r.get(0))?;
            assert_eq!(tombs, 0);
            // the high-water mark survives: the next id is above the deleted highest id
            tx.execute(
                "INSERT INTO chunks (message_id, seq, context, text) VALUES (1, 5, 'c', 'neu')",
                [],
            )?;
            assert_eq!(tx.last_insert_rowid(), 4);
            // triggers were recreated: delete leaves a tombstone and leaves the FTS
            tx.execute("DELETE FROM chunks WHERE id = 1", [])?;
            assert_eq!(fts_hits(tx, "arger"), 0);
            let tombs: i64 =
                tx.query_row("SELECT COUNT(*) FROM vector_tombstones", [], |r| r.get(0))?;
            assert_eq!(tombs, 1);
            let sf: Option<i64> =
                tx.query_row("SELECT structure_from FROM folders WHERE id = 1", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(sf, Some(1));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn version_7_database_upgrades_to_8_and_gets_the_status_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(migration_list().into_iter().take(7).collect())
                .to_latest(&mut conn)
                .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       created_at) VALUES ('a@x.de', 'h', 993, 'tls', 'a', 1);
                 INSERT INTO messages (id, message_key, created_at) VALUES (1, 'k', 1);
                 INSERT INTO attachments (message_id, part, mime_type, size, status)
                   VALUES (1, '2', 'application/pdf', 5, 'pending');",
            )
            .unwrap();
            assert_eq!(schema_version_of(&path), "7");
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
        let (msgs, atts, accs, idx): (i64, i64, i64, i64) = db
            .read(|c| {
                let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
                Ok((
                    n("SELECT COUNT(*) FROM messages")?,
                    n("SELECT COUNT(*) FROM attachments")?,
                    n("SELECT COUNT(*) FROM accounts")?,
                    n(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN
                       ('messages_clean_state', 'attachments_state',
                        'message_locations_message_folder')",
                    )?,
                ))
            })
            .unwrap();
        assert_eq!((msgs, atts, accs, idx), (1, 1, 1, 3));
    }

    #[test]
    fn version_6_database_upgrades_to_7_and_keeps_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![
                M::up(include_str!("migrations/001_init.sql")),
                M::up(include_str!("migrations/002_folder_sync_markers.sql")),
                M::up(include_str!("migrations/003_search_index.sql")),
                M::up(include_str!("migrations/004_write_actions.sql")),
                M::up(include_str!("migrations/005_signature_images.sql")),
                M::up(include_str!("migrations/006_attachments.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       created_at) VALUES ('a@x.de', 'h', 993, 'tls', 'a', 1);
                 INSERT INTO messages (id, message_key, created_at) VALUES (1, 'k', 1);
                 INSERT INTO drafts (account_id, message_id_header, to_json, cc_json, bcc_json,
                                     subject, text, created_at)
                   VALUES (1, '<d@x.de>', '[]', '[]', '[]', 'S', 'T', 5);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.write(|tx| {
            let v: String = tx.query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(v, migration_list().len().to_string());
            let acc = accounts::get(tx, 1)?;
            assert_eq!(acc.address, "a@x.de");
            assert_eq!((acc.instructions, acc.processed_keyword), (None, false));
            let d = drafts::get(tx, 1)?;
            assert_eq!(d.subject, "S");
            assert_eq!(
                (d.forward_of, d.forward_attachments, d.is_forward),
                (None, false, false)
            );
            assert!(processed::get(tx, 1, None)?.is_none());
            processed::mark(tx, 1, 1, Some("n"), "c", 9)?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn foreign_keys_are_enforced() {
        let db = Db::open_in_memory().unwrap();
        let missing_folder = db.write(|tx| {
            tx.execute(
                "INSERT INTO messages (message_key, created_at) VALUES ('k', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO message_locations (message_id, folder_id, uid) VALUES (1, 999, 1)",
                [],
            )?;
            Ok(())
        });
        assert!(missing_folder.is_err());
        db.write(|tx| {
            let a = accounts::insert(tx, &testutil::new_account("a@x.de"), 1)?;
            let f = folders::upsert(tx, a, "INBOX", None)?;
            testutil::add_msg(tx, "k", 1, f, 1);
            tx.execute("DELETE FROM folders WHERE id = ?1", [f])?;
            let n: i64 =
                tx.query_row("SELECT COUNT(*) FROM message_locations", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn file_db_uses_wal_and_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        let (mode, fk): (String, i64) = db
            .read(|c| {
                Ok((
                    c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                    c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(fk, 1);
    }

    fn schema_version_of(path: &Path) -> String {
        Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A file database one version behind the newest migration, holding one account.
    fn old_db(path: &Path) -> usize {
        db_at_version(path, migration_list().len() - 1)
    }

    /// A file database migrated to exactly `old`, holding one account.
    fn db_at_version(path: &Path, old: usize) -> usize {
        let mut conn = Connection::open(path).unwrap();
        Migrations::new(migration_list().into_iter().take(old).collect())
            .to_latest(&mut conn)
            .unwrap();
        conn.execute(
            "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                   created_at) VALUES ('a@x.de', 'h', 993, 'tls', 'a', 1)",
            [],
        )
        .unwrap();
        old
    }

    #[test]
    fn migration_backfills_live_clients_at_the_account_level() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 17);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "UPDATE accounts SET permission_level = 1 WHERE id = 1;
                 INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       permission_level, created_at)
                   VALUES ('b@x.de', 'h', 993, 'tls', 'b', 3, 1);
                 INSERT INTO mcp_clients (id, name, token_hash, created_at, revoked_at)
                   VALUES (1, 'live', 'h1', 1, NULL), (2, 'gone', 'h2', 1, 5);",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
        let (live, revoked) = db
            .read(|c| Ok((access::for_client(c, 1)?, access::for_client(c, 2)?)))
            .unwrap();
        assert_eq!(live, std::collections::BTreeMap::from([(1, 1), (2, 3)]));
        assert!(revoked.is_empty());
    }

    fn set_meta_rows(path: &Path, rows: &[(&str, &str)]) {
        let conn = Connection::open(path).unwrap();
        for (k, v) in rows {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [k, v],
            )
            .unwrap();
        }
    }

    /// Servers, tasks (task, server id, model, no_thinking) and left-over `llm.*` meta rows.
    type LlmState = (
        Vec<llm_servers::Server>,
        Vec<(String, i64, String, bool)>,
        i64,
    );

    /// Servers, tasks and the three old meta rows of a database after the upgrade to 23.
    fn llm_state(db: &Db) -> LlmState {
        db.read(|c| {
            let tasks = c
                .prepare(
                    "SELECT task, server_id, model, no_thinking <> 0 FROM llm_tasks ORDER BY task",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let meta_left: i64 = c.query_row(
                "SELECT COUNT(*) FROM meta WHERE key LIKE 'llm.%'",
                [],
                |r| r.get(0),
            )?;
            Ok((llm_servers::list(c)?, tasks, meta_left))
        })
        .unwrap()
    }

    #[test]
    fn version_22_database_turns_its_endpoint_into_server_1_with_both_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 22);
        assert_eq!(schema_version_of(&path), "22");
        set_meta_rows(
            &path,
            &[
                ("llm.base_url", "http://lm/v1"),
                ("llm.model", "qwen"),
                ("llm.no_thinking", "1"),
            ],
        );
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), "23");
        let (servers, tasks, meta_left) = llm_state(&db);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "Server 1");
        assert_eq!(servers[0].base_url, "http://lm/v1");
        assert_eq!(servers[0].key_ref, "llm-endpoint");
        let id = servers[0].id;
        assert_eq!(
            tasks,
            vec![
                ("spam".to_string(), id, "qwen".to_string(), true),
                ("style".to_string(), id, "qwen".to_string(), true),
            ]
        );
        assert_eq!(meta_left, 0);
        assert_eq!(db.read(|c| spam::threshold(c, 1)).unwrap(), 80);
    }

    #[test]
    fn version_22_database_with_only_an_url_gets_a_server_but_no_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 22);
        set_meta_rows(&path, &[("llm.base_url", "http://lm/v1")]);
        let db = Db::open(&path).unwrap();
        let (servers, tasks, meta_left) = llm_state(&db);
        assert_eq!(servers.len(), 1);
        assert!(tasks.is_empty());
        assert_eq!(meta_left, 0);
    }

    #[test]
    fn version_22_database_without_or_with_an_empty_endpoint_gets_no_server() {
        for rows in [
            vec![],
            vec![("llm.base_url", ""), ("llm.model", "m")],
            vec![("llm.model", "m")],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("mailbrain.sqlite");
            db_at_version(&path, 22);
            set_meta_rows(&path, &rows);
            let db = Db::open(&path).unwrap();
            let (servers, tasks, meta_left) = llm_state(&db);
            assert!(servers.is_empty() && tasks.is_empty(), "{rows:?}");
            assert_eq!(meta_left, 0);
        }
    }

    #[test]
    fn version_22_database_without_no_thinking_gets_tasks_that_think() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 22);
        set_meta_rows(&path, &[("llm.base_url", "http://lm"), ("llm.model", "m")]);
        let db = Db::open(&path).unwrap();
        let (_, tasks, _) = llm_state(&db);
        assert_eq!(tasks.len(), 2);
        assert!(tasks.iter().all(|t| !t.3));
    }

    #[test]
    fn version_21_database_keeps_its_folder_role_overrides_and_accepts_junk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 21);
        assert_eq!(schema_version_of(&path), "21");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO folder_role_overrides (account_id, role, folder_path)
                   VALUES (1, 'sent', 'Gesendet'), (1, 'archive', 'Ablage');",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), "23");
        let rows = |db: &Db| -> Vec<(String, String)> {
            db.read(|c| {
                Ok(c.prepare(
                    "SELECT role, folder_path FROM folder_role_overrides
                     WHERE account_id = 1 ORDER BY role",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?)
            })
            .unwrap()
        };
        let pair = |r: &str, p: &str| (r.to_string(), p.to_string());
        assert_eq!(
            rows(&db),
            vec![pair("archive", "Ablage"), pair("sent", "Gesendet")]
        );
        db.write(|c| folders::set_role_override(c, 1, folders::FolderRole::Junk, Some("Spam")))
            .unwrap();
        assert_eq!(
            rows(&db),
            vec![
                pair("archive", "Ablage"),
                pair("junk", "Spam"),
                pair("sent", "Gesendet")
            ]
        );
    }

    #[test]
    fn version_19_database_gets_an_empty_agent_keyword() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 19);
        assert_eq!(schema_version_of(&path), "19");
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), "23");
        assert_eq!(
            db.read(|c| accounts::get(c, 1)).unwrap().agent_keyword,
            None
        );
    }

    #[test]
    fn version_18_database_copies_each_processed_mark_to_every_mailbox_of_the_mail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 18);
        assert_eq!(schema_version_of(&path), "18");
        // mail 1 lies in a (two folders) and b, mail 2 only in b, mail 3 nowhere any more,
        // mail 4 in a without a mark
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO accounts (address, imap_host, imap_port, imap_security, username,
                                       created_at) VALUES ('b@x.de', 'h', 993, 'tls', 'b', 1);
                 INSERT INTO folders (id, account_id, path) VALUES (1, 1, 'INBOX'),
                   (2, 1, 'Archiv'), (3, 2, 'INBOX');
                 INSERT INTO messages (id, message_key, created_at) VALUES (1, 'k1', 1),
                   (2, 'k2', 1), (3, 'k3', 1), (4, 'k4', 1);
                 INSERT INTO message_locations (message_id, folder_id, uid) VALUES (1, 1, 1),
                   (1, 2, 1), (1, 3, 1), (2, 3, 2), (4, 1, 4);
                 INSERT INTO processed (message_id, note, client_name, processed_at)
                   VALUES (1, 'erledigt', 'Claude', 50), (2, NULL, '', 60), (3, 'weg', 'x', 70);",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), "23");
        let rows: Vec<(i64, i64, Option<String>, String, i64)> = db
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT message_id, account_id, note, client_name, processed_at
                     FROM processed ORDER BY message_id, account_id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        let mark = |m, a, note: Option<&str>, client: &str, at| {
            (m, a, note.map(str::to_string), client.to_string(), at)
        };
        assert_eq!(
            rows,
            vec![
                mark(1, 1, Some("erledigt"), "Claude", 50),
                mark(1, 2, Some("erledigt"), "Claude", 50),
                mark(2, 2, None, "", 60),
            ]
        );
        db.read(|c| {
            assert!(processed::get(c, 4, None)?.is_none());
            assert!(processed::get(c, 2, Some(&[1]))?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn version_8_database_upgrades_to_9_and_folders_default_to_synced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        assert_eq!(db_at_version(&path, 8), 8);
        assert_eq!(schema_version_of(&path), "8");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO folders (account_id, path, role, uidvalidity)
                   VALUES (1, 'INBOX', 'inbox', 7);
                 INSERT INTO messages (id, message_key, created_at) VALUES (1, 'k', 1);
                 INSERT INTO message_locations (message_id, folder_id, uid) VALUES (1, 1, 5);",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
        let f = db.read(|c| folders::list(c, 1)).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].uidvalidity, f[0].skip_sync), (Some(7), false));
        let locs: i64 = db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM message_locations", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(locs, 1);
    }

    #[test]
    fn version_11_database_upgrades_to_12_and_seen_follows_the_stored_flags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        db_at_version(&path, 11);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                r#"INSERT INTO folders (account_id, path, uidvalidity) VALUES (1, 'INBOX', 7);
               INSERT INTO messages (id, message_key, created_at) VALUES (1, 'a', 1), (2, 'b', 1);
               INSERT INTO message_locations (message_id, folder_id, uid, flags)
                 VALUES (1, 1, 1, '["\\Seen","\\Flagged"]'), (2, 1, 2, '["\\Flagged"]');"#,
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
        let (seen, idx): (Vec<(i64, bool)>, i64) = db
            .read(|c| {
                Ok((
                    c.prepare("SELECT uid, seen FROM message_locations ORDER BY uid")?
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<std::result::Result<_, _>>()?,
                    c.query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index'
                         AND name = 'message_locations_folder_seen'",
                        [],
                        |r| r.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!((seen, idx), (vec![(1, true), (2, false)], 1));
    }

    #[test]
    fn version_13_database_upgrades_to_14_and_old_mails_have_no_reply_headers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        assert_eq!(db_at_version(&path, 13), 13);
        assert_eq!(schema_version_of(&path), "13");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO messages (id, message_key, message_id_header, created_at)
                   VALUES (1, 'k', '<m@x>', 1);",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
        let (n, irt, refs): (i64, Option<String>, Option<String>) = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*), MAX(in_reply_to_header), MAX(references_header)
                     FROM messages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap();
        assert_eq!((n, irt, refs), (1, None, None));
    }

    #[test]
    fn a_build_with_fewer_migrations_refuses_the_newer_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        drop(Db::open(&path).unwrap());
        let mut conn = Connection::open(&path).unwrap();
        let older = Migrations::new(migration_list().into_iter().take(11).collect());
        assert!(older.to_latest(&mut conn).is_err());
        assert_eq!(schema_version_of(&path), migration_list().len().to_string());
    }

    fn backups(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|n| n.starts_with("backup-"))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn old_database_is_backed_up_before_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        let db = Db::open_stamped(&path, "20260101-000000").unwrap();
        let newest = migration_list().len().to_string();
        assert_eq!(schema_version_of(&path), newest);
        let b = backups(dir.path());
        assert_eq!(
            b,
            vec![format!("backup-schema{old}-20260101-000000.sqlite")]
        );
        let backup = dir.path().join(&b[0]);
        assert_eq!(schema_version_of(&backup), old.to_string());
        let n: i64 = Connection::open(&backup)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        drop(db);
    }

    #[test]
    fn current_and_fresh_databases_write_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        drop(Db::open(&path).unwrap()); // fresh
        assert!(backups(dir.path()).is_empty());
        drop(Db::open(&path).unwrap()); // up to date
        assert!(backups(dir.path()).is_empty());
        // An existing file without a meta table needs no backup either.
        let empty = dir.path().join("empty.sqlite");
        std::fs::write(&empty, b"").unwrap();
        drop(Db::open(&empty).unwrap());
        assert!(backups(dir.path()).is_empty());
    }

    #[test]
    fn only_the_newest_backups_are_kept_and_other_files_are_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        for n in [
            "backup-schema3-20250101-000000.sqlite",
            "backup-schema4-20250102-000000.sqlite",
            "backup-schema5-20250103-000000.sqlite",
            "backup-manual.sqlite",
            "backup-schema5-notastamp.sqlite",
        ] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("backup-schema2-20250101-000000.sqlite")).unwrap();
        drop(Db::open_stamped(&path, "20260101-000000").unwrap());
        let mut expected = vec![
            "backup-manual.sqlite".to_string(),
            "backup-schema2-20250101-000000.sqlite".to_string(),
            "backup-schema5-20250103-000000.sqlite".to_string(),
            "backup-schema5-notastamp.sqlite".to_string(),
            format!("backup-schema{old}-20260101-000000.sqlite"),
        ];
        expected.sort();
        assert_eq!(backups(dir.path()), expected);
    }

    #[test]
    fn failed_vacuum_aborts_open_keeps_old_version_and_old_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        for n in [
            "backup-schema3-20250101-000000.sqlite",
            "backup-schema4-20250102-000000.sqlite",
            "backup-schema5-20250103-000000.sqlite",
        ] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        // The temporary target is occupied by a directory, so VACUUM INTO itself fails.
        let tmp = format!("backup-schema{old}-20260101-000000.sqlite.tmp");
        std::fs::create_dir(dir.path().join(&tmp)).unwrap();
        let err = Db::open_stamped(&path, "20260101-000000").err().unwrap();
        assert!(
            err.to_string().contains("backup before migration failed"),
            "{err}"
        );
        assert_eq!(schema_version_of(&path), old.to_string());
        // Only the three old backups remain (the directory is not a backup file).
        assert_eq!(backups(dir.path()).len(), 4);
        assert!(dir.path().join(&tmp).is_dir());
        assert!(!dir
            .path()
            .join(format!("backup-schema{old}-20260101-000000.sqlite"))
            .exists());
    }

    #[test]
    fn backup_is_written_atomically_and_stale_tmp_files_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        // A partial leftover from a killed run, newer than every real backup.
        let stale = "backup-schema3-20990101-000000.sqlite.tmp";
        std::fs::write(dir.path().join(stale), b"partial").unwrap();
        for n in [
            "backup-schema3-20250101-000000.sqlite",
            "backup-schema4-20250102-000000.sqlite",
        ] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        drop(Db::open_stamped(&path, "20260101-000000").unwrap());
        // `backups` sorts by name, so "schema10" sorts before "schema4".
        let mut expected = vec![
            "backup-schema4-20250102-000000.sqlite".to_string(),
            format!("backup-schema{old}-20260101-000000.sqlite"),
        ];
        expected.sort();
        assert_eq!(backups(dir.path()), expected);
        assert!(backups(dir.path()).iter().all(|n| !n.ends_with(".tmp")));
    }

    #[test]
    fn too_little_free_space_aborts_before_the_backup_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        let size = db_size(&path);
        assert!(size > 0);
        let err = Db::open_checked(&path, "20260101-000000", |_| Some(0))
            .err()
            .unwrap();
        let mb = (size + size / 10).div_ceil(1024 * 1024);
        assert_eq!(
            err.to_string(),
            crate::Error::Internal(format!(
                "backup before migration failed: not enough free disk space (need about {mb} MB)"
            ))
            .to_string()
        );
        assert_eq!(schema_version_of(&path), old.to_string());
        // VACUUM never started: no backup and no partial file.
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|n| n.starts_with("backup-"))
            .collect();
        assert!(names.is_empty(), "{names:?}");

        // An unknown amount lets the backup run (the platform has no query).
        drop(Db::open_checked(&path, "20260101-000000", |_| None).unwrap());
        assert_eq!(backups(dir.path()).len(), 1);
        // Enough space lets it run too.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        old_db(&path);
        drop(Db::open_checked(&path, "20260101-000000", |_| Some(u64::MAX)).unwrap());
        assert_eq!(backups(dir.path()).len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn free_space_of_a_real_folder_is_known() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(dir.path()).is_some_and(|n| n > 0));
        assert!(free_space(Path::new("")).is_some());
    }

    #[test]
    fn unparsable_schema_version_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        old_db(&path);
        Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE meta SET value = 'garbage' WHERE key = 'schema_version'",
                [],
            )
            .unwrap();
        let err = Db::open_stamped(&path, "20260101-000000").err().unwrap();
        assert!(
            err.to_string().contains("backup before migration failed"),
            "{err}"
        );
        assert_eq!(schema_version_of(&path), "garbage");
        assert!(backups(dir.path()).is_empty());
    }

    #[test]
    fn same_second_backups_get_a_numeric_suffix_and_sort_after_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let old = old_db(&path);
        std::fs::write(
            dir.path()
                .join(format!("backup-schema{old}-20260101-000000.sqlite")),
            b"x",
        )
        .unwrap();
        std::fs::write(
            dir.path()
                .join(format!("backup-schema{old}-20260101-000000-2.sqlite")),
            b"x",
        )
        .unwrap();
        drop(Db::open_stamped(&path, "20260101-000000").unwrap());
        // -3 was written; pruning keeps the two newest (-2 and -3), not the plain name.
        assert_eq!(
            backups(dir.path()),
            vec![
                format!("backup-schema{old}-20260101-000000-2.sqlite"),
                format!("backup-schema{old}-20260101-000000-3.sqlite"),
            ]
        );
    }

    #[test]
    fn writer_is_synchronous_full_readers_normal_and_wal_stays() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        let read: (i64, String) = db
            .read(|c| {
                Ok((
                    c.query_row("PRAGMA synchronous", [], |r| r.get(0))?,
                    c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(read, (1, "wal".to_string()));
        // FULL (2): a power loss must not roll back commits whose ids were already handed out.
        let w: i64 = db
            .write(|tx| Ok(tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(w, 2);
        let mem = Db::open_in_memory().unwrap();
        let w: i64 = mem
            .write(|tx| Ok(tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(w, 2);
    }

    fn add_messages(db: &Db, from: i64, n: i64) {
        db.write(|tx| {
            tx.execute(
                "WITH RECURSIVE s(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM s WHERE i < ?2)
                 INSERT INTO messages (message_key, created_at) SELECT 'k' || i, 1 FROM s",
                [from, from + n - 1],
            )?;
            Ok(())
        })
        .unwrap();
    }

    /// The row count `sqlite_stat1` records for `messages`, 0 when not analysed.
    fn analysed_rows(path: &Path) -> i64 {
        let stat: Option<String> = Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT stat FROM sqlite_stat1 WHERE tbl = 'messages' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        stat.and_then(|s| s.split(' ').next()?.parse().ok())
            .unwrap_or(0)
    }

    #[test]
    fn open_refreshes_statistics_of_a_table_that_grew_tenfold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let db = Db::open(&path).unwrap();
        add_messages(&db, 1, 10);
        db.write(|tx| Ok(tx.execute_batch("ANALYZE messages")?))
            .unwrap();
        drop(db);
        assert_eq!(analysed_rows(&path), 10);
        let db = Db::open(&path).unwrap();
        add_messages(&db, 11, 200);
        drop(db);
        drop(Db::open(&path).unwrap());
        assert!(analysed_rows(&path) >= 200, "{}", analysed_rows(&path));
    }

    #[test]
    fn open_twice_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        drop(Db::open(&path).unwrap());
        let db = Db::open(&path).unwrap();
        let v: String = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(v, migration_list().len().to_string());
    }

    fn msg_row(tx: &Transaction, key: &str) -> i64 {
        tx.execute(
            "INSERT INTO messages (message_key, created_at) VALUES (?1, 1)",
            [key],
        )
        .unwrap();
        tx.last_insert_rowid()
    }

    fn fts_hits(c: &Connection, q: &str) -> i64 {
        c.query_row(
            "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
            [q],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn version_2_database_upgrades_and_backfills_the_index_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            Migrations::new(vec![
                M::up(include_str!("migrations/001_init.sql")),
                M::up(include_str!("migrations/002_folder_sync_markers.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO messages (id, message_key, created_at, body_text, date)
                   VALUES (1, 'a', 1, 'x', 50);
                 INSERT INTO messages (id, message_key, created_at) VALUES (2, 'b', 1), (3, 'c', 1);
                 INSERT INTO messages (id, message_key, created_at, date) VALUES (4, 'd', 1, 70);
                 INSERT INTO index_queue (object_type, object_id, stage) VALUES ('message', 2, 'text');
                 -- text failed for good: indexed with its header only
                 INSERT INTO index_queue (object_type, object_id, stage, attempts)
                   VALUES ('message', 4, 'text', 5);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let rows: Vec<(i64, i64)> = db
            .read(|c| {
                Ok(c.prepare(
                    "SELECT object_id, priority FROM index_queue WHERE stage='index' ORDER BY object_id",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?)
            })
            .unwrap();
        assert_eq!(rows, vec![(1, 50), (3, 0), (4, 70)]);
        // id high-water marks start at the largest existing id
        let marks: Vec<(String, String)> = db
            .read(|c| {
                Ok(c.prepare(
                    "SELECT key, value FROM meta WHERE key LIKE '%_last_id' ORDER BY key",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?)
            })
            .unwrap();
        assert_eq!(
            marks,
            vec![
                ("messages_last_id".to_string(), "4".to_string()),
                ("threads_last_id".to_string(), "0".to_string()),
            ]
        );
    }

    #[test]
    fn fts_follows_chunks() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let m = msg_row(tx, "k");
            tx.execute(
                "INSERT INTO chunks (message_id, seq, context, text)
                 VALUES (?1, 0, 'Betreff: Rechnung', 'Größe und Ärger')",
                [m],
            )?;
            let id = tx.last_insert_rowid();
            assert_eq!(fts_hits(tx, "arger"), 1);
            assert_eq!(fts_hits(tx, "rechnung"), 1);
            tx.execute("UPDATE chunks SET text = 'Lieferung' WHERE id = ?1", [id])?;
            assert_eq!(fts_hits(tx, "arger"), 0);
            assert_eq!(fts_hits(tx, "lieferung"), 1);
            assert_eq!(fts_hits(tx, "rechnung"), 1);
            tx.execute("DELETE FROM chunks WHERE id = ?1", [id])?;
            assert_eq!(fts_hits(tx, "lieferung"), 0);
            assert_eq!(fts_hits(tx, "rechnung"), 0);
            let tombs: Vec<i64> = tx
                .prepare("SELECT chunk_id FROM vector_tombstones")?
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            assert_eq!(tombs, vec![id]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn chunk_ids_are_not_reused() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let m = msg_row(tx, "k");
            let ins = || -> i64 {
                tx.execute(
                    "INSERT INTO chunks (message_id, seq, context, text) VALUES (?1, 0, 'c', 't')",
                    [m],
                )
                .unwrap();
                tx.last_insert_rowid()
            };
            let first = ins();
            tx.execute("DELETE FROM chunks WHERE id = ?1", [first])?;
            assert!(ins() > first);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_a_message_cascades_chunks_and_fts() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            let m = msg_row(tx, "k");
            tx.execute(
                "INSERT INTO chunks (message_id, seq, context, text) VALUES (?1, 0, 'c', 'Hallo')",
                [m],
            )?;
            tx.execute("DELETE FROM messages WHERE id = ?1", [m])?;
            let n: i64 = tx.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))?;
            assert_eq!((n, fts_hits(tx, "hallo")), (0, 0));
            let t: i64 =
                tx.query_row("SELECT COUNT(*) FROM vector_tombstones", [], |r| r.get(0))?;
            assert_eq!(t, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn activity_log_is_append_only() {
        let db = Db::open_in_memory().unwrap();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO activity_log (ts, client_name, tool, kind, params_json, ok, result)
                 VALUES (1, 'c', 't', 'read', '{}', 1, 'ok')",
                [],
            )?;
            for sql in ["UPDATE activity_log SET ok = 0", "DELETE FROM activity_log"] {
                let err = tx.execute(sql, []).unwrap_err().to_string();
                assert!(err.contains("append-only"), "{err}");
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn reader_sees_committed_writes_and_does_not_block_behind_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        db.write(|tx| {
            tx.execute("INSERT INTO meta (key, value) VALUES ('k', 'v1')", [])?;
            Ok(())
        })
        .unwrap();
        let get = |db: &Db| -> String {
            db.read(|c| Ok(c.query_row("SELECT value FROM meta WHERE key='k'", [], |r| r.get(0))?))
                .unwrap()
        };
        assert_eq!(get(&db), "v1");

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer_db = db.clone();
        let handle = std::thread::spawn(move || {
            writer_db
                .write(|tx| {
                    tx.execute("UPDATE meta SET value='v2' WHERE key='k'", [])?;
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        started_rx.recv().unwrap();
        let t = std::time::Instant::now();
        assert_eq!(get(&db), "v1"); // the uncommitted write is invisible
        assert!(t.elapsed() < Duration::from_secs(1));
        release_tx.send(()).unwrap();
        handle.join().unwrap();
        assert_eq!(get(&db), "v2");
    }

    #[test]
    fn read_only_connection_rejects_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        assert!(db.read(|c| Ok(c.execute("DELETE FROM meta", [])?)).is_err());
    }

    #[test]
    fn a_database_from_the_old_version_reconciles_once_after_the_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbrain.sqlite");
        let stored = |db: &Db| -> (Option<i64>, i64) {
            db.read(|c| {
                Ok((
                    c.query_row("SELECT highestmodseq FROM folders", [], |r| r.get(0))?,
                    c.query_row(
                        "SELECT COUNT(*) FROM meta WHERE key = 'upgrade_review1_done'",
                        [],
                        |r| r.get(0),
                    )?,
                ))
            })
            .unwrap()
        };
        {
            // A database as the old version left it: a stored HIGHESTMODSEQ, no upgrade key.
            let db = Db::open(&path).unwrap();
            db.write(|tx| {
                let acc = accounts::insert(tx, &testutil::new_account("a@x.de"), 1)?;
                tx.execute(
                    "INSERT INTO folders (account_id, path, uidvalidity, highestmodseq)
                     VALUES (?1, 'INBOX', 7, 42)",
                    [acc],
                )?;
                tx.execute("DELETE FROM meta WHERE key = 'upgrade_review1_done'", [])?;
                Ok(())
            })
            .unwrap();
            assert_eq!(stored(&db), (Some(42), 0));
        }
        let db = Db::open(&path).unwrap();
        assert!(db.upgraded_on_open());
        assert_eq!(stored(&db), (None, 1));
        // A value written after the upgrade survives the next open.
        db.write(|tx| {
            tx.execute("UPDATE folders SET highestmodseq = 43", [])?;
            Ok(())
        })
        .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert!(!db.upgraded_on_open());
        assert_eq!(stored(&db), (Some(43), 1));
    }

    #[test]
    fn a_fresh_database_just_sets_the_upgrade_key() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.upgraded_on_open());
        let n: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM meta WHERE key = 'upgrade_review1_done'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn write_rolls_back_on_error() {
        let db = Db::open_in_memory().unwrap();
        let res: crate::Result<()> = db.write(|tx| {
            tx.execute("INSERT INTO meta (key, value) VALUES ('x', 'y')", [])?;
            Err(crate::Error::Invalid("boom".into()))
        });
        assert!(res.is_err());
        let n: i64 = db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM meta WHERE key='x'", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 0);
    }
}

/// Shared fixtures for repository tests.
#[cfg(test)]
pub(crate) mod testutil {
    use rusqlite::Connection;

    use super::accounts::{ImapSecurity, NewAccount};
    use super::messages::{self, NewMessage};

    /// The `EXPLAIN QUERY PLAN` detail lines of `sql`.
    pub fn plan(c: &Connection, sql: &str, params: impl rusqlite::Params) -> Vec<String> {
        c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(params, |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `seen` equals what the JSON says, for every location.
    pub fn assert_seen_matches_flags(c: &Connection) {
        let bad: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_locations
                 WHERE seen <> EXISTS (SELECT 1 FROM json_each(flags) WHERE value = '\\Seen')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bad, 0);
    }

    pub fn new_account(addr: &str) -> NewAccount {
        NewAccount {
            address: addr.into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            imap_security: ImapSecurity::Tls,
            username: addr.into(),
            smtp: None,
        }
    }

    pub fn new_message(key: &str, date: i64) -> NewMessage {
        NewMessage {
            message_key: key.into(),
            message_id_header: None,
            from: None,
            to: vec![],
            cc: vec![],
            subject: None,
            date: Some(date),
            in_reply_to: None,
            references: None,
        }
    }

    /// Inserts a message and one location; returns the message id.
    pub fn add_msg(c: &Connection, key: &str, date: i64, folder: i64, uid: u32) -> i64 {
        let (id, _) = messages::upsert_message(c, &new_message(key, date), 1).unwrap();
        messages::upsert_location(c, id, folder, uid, &[], &[]).unwrap();
        id
    }

    /// Like `add_msg`, plus recipients (To/Cc as addresses), subject and indexed clean text
    /// (`None` leaves the text unindexed).
    #[allow(clippy::too_many_arguments)]
    pub fn add_sent(
        c: &Connection,
        key: &str,
        date: i64,
        folder: i64,
        uid: u32,
        to: &[&str],
        cc: &[&str],
        subject: &str,
        clean_text: Option<&str>,
    ) -> i64 {
        let id = add_msg(c, key, date, folder, uid);
        let json = |v: &[&str]| {
            let list: Vec<_> = v
                .iter()
                .map(|a| serde_json::json!({"name": "", "addr": a}))
                .collect();
            serde_json::to_string(&list).unwrap()
        };
        c.execute(
            "UPDATE messages SET to_json = ?1, cc_json = ?2, subject = ?3, clean_text = ?4
             WHERE id = ?5",
            rusqlite::params![json(to), json(cc), subject, clean_text, id],
        )
        .unwrap();
        id
    }
}
