//! Size-limited file cache of decoded attachment originals (`attachment-cache/` next to the
//! database). Files are named by attachment id; least recently used (file modification time,
//! touched on every hit) go first. Eviction runs after every insert; a file larger than the
//! whole limit is not cached.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone)]
pub struct AttachmentCache {
    dir: PathBuf,
    /// The size limit in bytes, read on every insert (the setting may change).
    limit: Arc<dyn Fn() -> u64 + Send + Sync>,
}

/// One cached file.
struct Entry {
    path: PathBuf,
    id: i64,
    len: u64,
    modified: SystemTime,
}

/// Distinguishes temp files of concurrent inserts.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl AttachmentCache {
    pub fn new(dir: PathBuf, limit: Arc<dyn Fn() -> u64 + Send + Sync>) -> AttachmentCache {
        AttachmentCache { dir, limit }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: i64) -> PathBuf {
        self.dir.join(id.to_string())
    }

    /// The cached file of the attachment, touched as most recently used.
    pub fn get(&self, id: i64) -> Option<PathBuf> {
        let path = self.path(id);
        if !path.is_file() {
            return None;
        }
        // A failed touch only weakens the LRU order.
        if let Ok(f) = fs::File::options().write(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(path)
    }

    /// Caches the bytes (written to a temp file, then renamed) and evicts the least recently
    /// used files above the limit. `None` (nothing cached) when the bytes alone exceed it.
    pub fn put(&self, id: i64, bytes: &[u8]) -> io::Result<Option<PathBuf>> {
        let limit = (self.limit)();
        if bytes.len() as u64 > limit {
            return Ok(None);
        }
        fs::create_dir_all(&self.dir)?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .dir
            .join(format!("{id}.tmp-{}-{seq}", std::process::id()));
        let written = fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        });
        let path = self.path(id);
        if let Err(e) = written.and_then(|()| fs::rename(&tmp, &path)) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        self.evict(limit, id)?;
        Ok(Some(path))
    }

    /// Total bytes of the cached files.
    pub fn size(&self) -> u64 {
        self.entries().iter().map(|e| e.len).sum()
    }

    /// Removes every cached file (and leftover temp files).
    pub fn clear(&self) -> io::Result<()> {
        let rd = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for item in rd {
            let item = item?;
            if item.file_type()?.is_file() && is_cache_name(&item.file_name().to_string_lossy()) {
                remove(&item.path())?;
            }
        }
        Ok(())
    }

    /// Removes the cached files of every attachment not in `live` (ids that no longer exist);
    /// returns the bytes freed (a file that cannot be removed does not stop the sweep; the first
    /// such error is returned at the end). Files with other names, such as temp files of a
    /// running insert, are left alone.
    pub fn sweep(&self, live: &HashSet<i64>) -> io::Result<u64> {
        let mut freed = 0;
        let mut first_error = None;
        for e in self.entries() {
            if live.contains(&e.id) {
                continue;
            }
            // Best effort: a file that cannot be removed does not keep the others.
            match remove(&e.path) {
                Ok(()) => freed += e.len,
                Err(err) => {
                    first_error.get_or_insert(err);
                }
            }
        }
        first_error.map_or(Ok(freed), Err)
    }

    fn entries(&self) -> Vec<Entry> {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return vec![];
        };
        rd.filter_map(Result::ok)
            .filter_map(|item| {
                let id = item.file_name().to_str()?.parse::<i64>().ok()?;
                let meta = item.metadata().ok().filter(|m| m.is_file())?;
                Some(Entry {
                    path: item.path(),
                    id,
                    len: meta.len(),
                    modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                })
            })
            .collect()
    }

    /// Removes the oldest files until the total fits `limit`; `keep` (just inserted) stays.
    fn evict(&self, limit: u64, keep: i64) -> io::Result<()> {
        let mut entries = self.entries();
        let mut total: u64 = entries.iter().map(|e| e.len).sum();
        entries.sort_by_key(|e| (e.modified, e.id));
        for e in entries {
            if total <= limit {
                break;
            }
            if e.id != keep {
                remove(&e.path)?;
                total -= e.len;
            }
        }
        Ok(())
    }
}

/// Removes a file; one that is already gone counts as removed.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A cache file (`{id}`) or one of its temp files (`{id}.tmp-…`).
fn is_cache_name(name: &str) -> bool {
    let id = name.split_once(".tmp-").map_or(name, |(id, _)| id);
    id.parse::<i64>().is_ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn cache(dir: &Path, limit: u64) -> AttachmentCache {
        AttachmentCache::new(dir.join("attachment-cache"), Arc::new(move || limit))
    }

    /// Lets modification times differ on file systems with coarse timestamps.
    fn tick() {
        std::thread::sleep(Duration::from_millis(30));
    }

    fn cached(c: &AttachmentCache) -> Vec<i64> {
        let mut ids: Vec<i64> = c.entries().iter().map(|e| e.id).collect();
        ids.sort();
        ids
    }

    #[test]
    fn put_and_get_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let c = cache(tmp.path(), 1000);
        assert_eq!(c.get(1), None);
        let p = c.put(1, b"hello").unwrap().unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"hello");
        assert_eq!(c.get(1), Some(p));
        assert_eq!(c.size(), 5);
    }

    #[test]
    fn least_recently_used_goes_first_under_a_three_file_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let c = cache(tmp.path(), 30);
        for id in 1..=3 {
            c.put(id, &[b'x'; 10]).unwrap().unwrap();
            tick();
        }
        // a hit makes 1 the most recently used: 2 is now the oldest
        assert!(c.get(1).is_some());
        tick();
        c.put(4, &[b'y'; 10]).unwrap().unwrap();
        assert_eq!(cached(&c), vec![1, 3, 4]);
        tick();
        c.put(5, &[b'z'; 10]).unwrap().unwrap();
        assert_eq!(cached(&c), vec![1, 4, 5]);
        assert_eq!(c.size(), 30);
        // one larger file pushes out as many as needed
        tick();
        c.put(6, &[b'w'; 25]).unwrap().unwrap();
        assert_eq!(cached(&c), vec![6]);
    }

    #[test]
    fn a_file_larger_than_the_limit_is_not_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let c = cache(tmp.path(), 10);
        c.put(1, b"small").unwrap().unwrap();
        assert_eq!(c.put(2, &[0; 11]).unwrap(), None);
        assert_eq!(c.get(2), None);
        assert_eq!(cached(&c), vec![1]);
    }

    #[test]
    fn clear_removes_every_cached_file_but_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let c = cache(tmp.path(), 1000);
        // clearing a cache that was never written is fine
        c.clear().unwrap();
        c.put(1, b"a").unwrap();
        c.put(2, b"b").unwrap();
        fs::write(c.dir().join("3.tmp-1-1"), b"left over").unwrap();
        fs::write(c.dir().join("notes.txt"), b"not ours").unwrap();
        c.clear().unwrap();
        assert_eq!(c.size(), 0);
        assert_eq!(c.get(1), None);
        assert!(!c.dir().join("3.tmp-1-1").exists());
        assert!(c.dir().join("notes.txt").exists());
    }

    #[test]
    fn sweep_removes_only_files_of_unknown_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        let c = cache(tmp.path(), 1000);
        c.put(12, b"twelve").unwrap();
        c.put(13, b"13").unwrap();
        fs::write(c.dir().join("x.bin"), b"not ours").unwrap();
        let freed = c.sweep(&HashSet::from([13])).unwrap();
        assert_eq!(freed, 6);
        assert_eq!(c.get(12), None);
        assert!(c.get(13).is_some());
        assert!(c.dir().join("x.bin").exists());
        // a cache that was never written has nothing to sweep
        let empty = AttachmentCache::new(tmp.path().join("none"), Arc::new(|| 1));
        assert_eq!(empty.sweep(&HashSet::new()).unwrap(), 0);
    }

    #[test]
    fn the_limit_is_read_on_every_insert() {
        let tmp = tempfile::tempdir().unwrap();
        let limit = Arc::new(AtomicU64::new(100));
        let l = limit.clone();
        let c = AttachmentCache::new(
            tmp.path().join("c"),
            Arc::new(move || l.load(Ordering::SeqCst)),
        );
        c.put(1, &[0; 40]).unwrap();
        tick();
        c.put(2, &[0; 40]).unwrap();
        limit.store(50, Ordering::SeqCst);
        tick();
        c.put(3, &[0; 10]).unwrap();
        assert_eq!(cached(&c), vec![2, 3]);
    }
}
