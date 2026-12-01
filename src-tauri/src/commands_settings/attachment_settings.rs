//! The attachment settings: size limit, save folder and the cache.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mailbrain_core::attachments::cache::AttachmentCache;
use mailbrain_core::attachments::service::AttachmentService;
use mailbrain_core::db::attachments;
use mailbrain_core::db::settings;
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::State;

use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

const ATTACHMENT_MB_MIN: u32 = 1;
const ATTACHMENT_MB_MAX: u32 = 200;

/// What the attachment settings show. `save_dir` is the user's setting (`None` = default).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct AttachmentSettings {
    pub max_mb: u32,
    pub save_dir: Option<String>,
    pub default_save_dir: String,
    pub cache_bytes: u64,
    pub cache_limit_bytes: u64,
}

/// The cache limit in bytes (setting in MiB, default 500).
pub fn cache_limit_bytes(db: &Db) -> u64 {
    db.read(settings::get_attachment_cache_mb)
        .map(|mb| u64::from(mb) * 1024 * 1024)
        .unwrap_or(500 * 1024 * 1024)
}

/// `<Downloads>\Mailbrain`; without a Downloads folder `<data dir>\Downloads\Mailbrain`.
pub fn default_save_dir(download_dir: Option<PathBuf>, data_dir: &Path) -> PathBuf {
    download_dir
        .unwrap_or_else(|| data_dir.join("Downloads"))
        .join("Mailbrain")
}

/// The save folder right now: the setting, else the default. Read at every save.
pub fn save_dir_now(db: &Db, default: &Path) -> PathBuf {
    match db.read(settings::get_attachment_save_dir) {
        Ok(Some(dir)) => PathBuf::from(dir),
        _ => default.to_path_buf(),
    }
}

fn read_attachment_settings(
    db: &Db,
    cache: &AttachmentCache,
    default: &Path,
) -> Result<AttachmentSettings, UiMessage> {
    let (max_mb, save_dir) = db
        .read(|c| {
            Ok((
                settings::get_attachment_max_mb(c)?,
                settings::get_attachment_save_dir(c)?,
            ))
        })
        .map_err(|e| user_error(&e))?;
    Ok(AttachmentSettings {
        max_mb,
        save_dir,
        default_save_dir: default.display().to_string(),
        cache_bytes: cache.size(),
        cache_limit_bytes: cache_limit_bytes(db),
    })
}

/// Sets the size limit; returns how many `skipped_size` attachments now fit and were queued
/// again (only when the limit was raised).
fn apply_attachment_max_mb(db: &Db, mb: i64) -> Result<usize, UiMessage> {
    let mb = u32::try_from(mb)
        .ok()
        .filter(|m| (ATTACHMENT_MB_MIN..=ATTACHMENT_MB_MAX).contains(m))
        .ok_or_else(|| {
            UiMessage::new(Code::AttachmentMb)
                .with("min", ATTACHMENT_MB_MIN)
                .with("max", ATTACHMENT_MB_MAX)
        })?;
    db.write(|tx| {
        let old = settings::get_attachment_max_mb(tx)?;
        settings::set_attachment_max_mb(tx, mb)?;
        if mb > old {
            attachments::requeue_fitting(tx, settings::attachment_max_bytes(tx)?)
        } else {
            Ok(0)
        }
    })
    .map_err(|e| user_error(&e))
}

fn apply_attachment_save_dir(db: &Db, dir: Option<String>) -> Result<(), UiMessage> {
    db.write(|tx| settings::set_attachment_save_dir(tx, dir.as_deref()))
        .map_err(|e| match e {
            Error::Invalid(_) => UiMessage::new(Code::SaveDir),
            other => user_error(&other),
        })
}

fn apply_clear_attachment_cache(
    db: &Db,
    cache: &AttachmentCache,
    default: &Path,
) -> Result<AttachmentSettings, UiMessage> {
    cache
        .clear()
        .map_err(|_| UiMessage::new(Code::CacheClear))?;
    read_attachment_settings(db, cache, default)
}

fn attachment_state(state: &AppState) -> (Db, Arc<AttachmentService>, PathBuf) {
    (
        state.db.clone(),
        state.attachments.clone(),
        state.default_save_dir.clone(),
    )
}

#[tauri::command]
pub async fn get_attachment_settings(
    state: State<'_, AppState>,
) -> Result<AttachmentSettings, UiMessage> {
    let (db, att, default) = attachment_state(&state);
    blocking_msg(move || read_attachment_settings(&db, att.cache(), &default)).await
}

/// Sets the size limit (1-200 MB). A raised limit queues the fitting `skipped_size`
/// attachments again and wakes the sync of every account.
#[tauri::command]
pub async fn set_attachment_max_mb(
    mb: i64,
    state: State<'_, AppState>,
) -> Result<AttachmentSettings, UiMessage> {
    let (db, att, default) = attachment_state(&state);
    let (fresh, requeued) = blocking_msg(move || {
        let requeued = apply_attachment_max_mb(&db, mb)?;
        Ok((
            read_attachment_settings(&db, att.cache(), &default)?,
            requeued,
        ))
    })
    .await?;
    if requeued > 0 {
        // Requeued attachments belong to any account: every sync cycle picks up its own.
        state.supervisor.sync_all();
    }
    Ok(fresh)
}

/// Sets the save folder; `None` or an empty string returns to `<Downloads>\Mailbrain`.
#[tauri::command]
pub async fn set_attachment_save_dir(
    path: Option<String>,
    state: State<'_, AppState>,
) -> Result<AttachmentSettings, UiMessage> {
    let (db, att, default) = attachment_state(&state);
    blocking_msg(move || {
        apply_attachment_save_dir(&db, path)?;
        read_attachment_settings(&db, att.cache(), &default)
    })
    .await
}

#[tauri::command]
pub async fn clear_attachment_cache(
    state: State<'_, AppState>,
) -> Result<AttachmentSettings, UiMessage> {
    let (db, att, default) = attachment_state(&state);
    let overview = state.overview.clone();
    blocking_msg(move || {
        let out = apply_clear_attachment_cache(&db, att.cache(), &default);
        // Also after a partial failure: some files may be gone, so the cached size is stale.
        overview.invalidate_storage();
        out
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    fn att_fixture() -> (Db, tempfile::TempDir, AttachmentCache, PathBuf) {
        let db = Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let cache = AttachmentCache::new(tmp.path().join("cache"), Arc::new(|| 1_000_000));
        let default = default_save_dir(None, tmp.path());
        (db, tmp, cache, default)
    }

    #[test]
    fn default_save_dir_ends_with_mailbrain() {
        let tmp = tempfile::tempdir().unwrap();
        let dl = tmp.path().join("Downloads");
        assert_eq!(
            default_save_dir(Some(dl.clone()), tmp.path()),
            dl.join("Mailbrain")
        );
        let fallback = default_save_dir(None, tmp.path());
        assert!(fallback.ends_with("Mailbrain"), "{fallback:?}");
        assert!(fallback.starts_with(tmp.path()));
    }

    #[test]
    fn attachment_settings_defaults_and_save_dir_rules() {
        let (db, tmp, cache, default) = att_fixture();
        let s = read_attachment_settings(&db, &cache, &default).unwrap();
        assert_eq!(s.max_mb, 25);
        assert_eq!(s.save_dir, None);
        assert!(s.default_save_dir.ends_with("Mailbrain"));
        assert_eq!(s.cache_bytes, 0);
        assert_eq!(s.cache_limit_bytes, 500 * 1024 * 1024);

        for bad in ["Downloads", "rel/dir", "../x"] {
            assert_eq!(
                apply_attachment_save_dir(&db, Some(bad.into())).unwrap_err(),
                UiMessage::new(Code::SaveDir)
            );
        }
        let abs = tmp.path().join("Saved").to_str().unwrap().to_string();
        apply_attachment_save_dir(&db, Some(abs.clone())).unwrap();
        assert_eq!(
            read_attachment_settings(&db, &cache, &default)
                .unwrap()
                .save_dir,
            Some(abs.clone())
        );
        assert_eq!(save_dir_now(&db, &default), PathBuf::from(&abs));
        apply_attachment_save_dir(&db, None).unwrap();
        assert_eq!(save_dir_now(&db, &default), default);
        apply_attachment_save_dir(&db, Some("  ".into())).unwrap();
        assert_eq!(save_dir_now(&db, &default), default);
    }

    #[test]
    fn attachment_max_mb_bounds_and_coded_error() {
        let (db, _tmp, _cache, _d) = att_fixture();
        for bad in [0, 201, -3] {
            assert_eq!(
                apply_attachment_max_mb(&db, bad).unwrap_err(),
                UiMessage::new(Code::AttachmentMb)
                    .with("min", 1)
                    .with("max", 200)
            );
        }
        assert_eq!(db.read(settings::get_attachment_max_mb).unwrap(), 25);
        apply_attachment_max_mb(&db, 200).unwrap();
        apply_attachment_max_mb(&db, 1).unwrap();
        assert_eq!(db.read(settings::get_attachment_max_mb).unwrap(), 1);
    }

    #[test]
    fn raising_the_limit_requeues_skipped_size_rows_only_when_they_fit() {
        use mailbrain_core::db::attachments::{self, AttachmentStatus};
        use mailbrain_core::db::messages::NewMessage;
        use mailbrain_core::db::{folders, messages};
        use mailbrain_core::mail::model::PartInfo;

        let (db, _tmp, _cache, _d) = att_fixture();
        let acc = account(&db, "q@firma.at");
        let mid = db
            .write(|tx| {
                let f = folders::upsert(tx, acc, "INBOX", None)?;
                let new = NewMessage {
                    message_key: "k1".into(),
                    message_id_header: None,
                    from: None,
                    to: vec![],
                    cc: vec![],
                    subject: None,
                    date: Some(100),
                    in_reply_to: None,
                    references: None,
                };
                let (m, _) = messages::upsert_message(tx, &new, 1)?;
                messages::upsert_location(tx, m, f, 1, &[], &[])?;
                let part = |p: &str, size: u32| PartInfo {
                    part: p.into(),
                    mime_type: "application/pdf".into(),
                    charset: None,
                    encoding: None,
                    size,
                    filename: Some(format!("f{p}.pdf")),
                    is_attachment: true,
                    disposition: None,
                };
                attachments::sync_for_message(
                    tx,
                    m,
                    &[part("2", 30_000_000), part("3", 90_000_000)],
                    Some(100),
                    25_000_000,
                    |_, _| true,
                )?;
                Ok(m)
            })
            .unwrap();
        let status = |db: &Db| {
            db.read(|c| attachments::for_message(c, mid))
                .unwrap()
                .iter()
                .map(|a| a.status)
                .collect::<Vec<_>>()
        };
        assert_eq!(status(&db), vec![AttachmentStatus::SkippedSize; 2]);
        // lowering or keeping the limit changes nothing
        assert_eq!(apply_attachment_max_mb(&db, 10).unwrap(), 0);
        assert_eq!(apply_attachment_max_mb(&db, 40).unwrap(), 1);
        assert_eq!(
            status(&db),
            vec![AttachmentStatus::Pending, AttachmentStatus::SkippedSize]
        );
        assert_eq!(apply_attachment_max_mb(&db, 100).unwrap(), 1);
    }

    #[test]
    fn clearing_the_cache_empties_it_and_reports_the_size() {
        let (db, _tmp, cache, default) = att_fixture();
        cache.put(1, &[0u8; 100]).unwrap();
        cache.put(2, &[0u8; 50]).unwrap();
        assert_eq!(
            read_attachment_settings(&db, &cache, &default)
                .unwrap()
                .cache_bytes,
            150
        );
        let s = apply_clear_attachment_cache(&db, &cache, &default).unwrap();
        assert_eq!(s.cache_bytes, 0);
        assert_eq!(cache.size(), 0);
    }
}
