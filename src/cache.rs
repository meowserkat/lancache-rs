//! On-disk storage for cached downloads.
//!
//! Each download (service + URL path) is an object directory holding `meta.json` and one file
//! per slice. Slices let range requests, resumed downloads and several PCs share one copy,
//! the same way lancache uses nginx's slice module.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// Slice index used to lock an object's metadata.
pub const META_LOCK: u64 = u64::MAX;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub service: String,
    pub url: String,
    pub total_len: u64,
    pub slice_size: u64,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub stored_at: u64,
}

impl Meta {
    pub fn slice_count(&self) -> u64 {
        self.total_len.div_ceil(self.slice_size)
    }

    /// Byte range `[start, end)` covered by slice `idx`.
    pub fn slice_bounds(&self, idx: u64) -> (u64, u64) {
        let start = idx * self.slice_size;
        (start, (start + self.slice_size).min(self.total_len))
    }
}

type LockMap = HashMap<(String, u64), Weak<AsyncMutex<()>>>;

/// Objects whose metadata is kept in memory. Steam stores each ~1 MiB chunk as its own
/// download, so a busy cache sees many thousands; this saves a file read per request.
const META_MEMORY: usize = 200_000;
/// How often a cache hit refreshes an object's last-used time on disk. nginx's LRU is in
/// memory; writing a timestamp on every hit would double the disk work.
const TOUCH_EVERY: Duration = Duration::from_secs(600);

struct MetaEntry {
    meta: Meta,
    /// `None` until this run has used the object, so its first use is written to disk.
    touched: Option<std::time::Instant>,
}

pub struct Cache {
    root: PathBuf,
    slice_size: u64,
    locks: Mutex<LockMap>,
    tmp_counter: AtomicU64,
    metas: Mutex<HashMap<String, MetaEntry>>,
    /// Bytes stored, kept up to date between full scans.
    stored: AtomicU64,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Cache {
    pub fn new(root: impl Into<PathBuf>, slice_size: u64) -> Self {
        Self {
            root: root.into(),
            slice_size,
            locks: Mutex::new(HashMap::new()),
            tmp_counter: AtomicU64::new(0),
            metas: Mutex::new(HashMap::new()),
            stored: AtomicU64::new(0),
        }
    }

    /// Bytes stored, as of the last scan plus everything written since.
    pub fn stored_bytes(&self) -> u64 {
        self.stored.load(Ordering::Relaxed)
    }

    fn remember(&self, key: &str, meta: &Meta, touched: Option<std::time::Instant>) {
        let mut m = self.metas.lock().unwrap();
        if m.len() >= META_MEMORY {
            m.clear();
        }
        m.insert(
            key.to_string(),
            MetaEntry {
                meta: meta.clone(),
                touched,
            },
        );
    }

    pub fn slice_size(&self) -> u64 {
        self.slice_size
    }

    fn objects(&self) -> PathBuf {
        self.root.join("objects")
    }

    /// Cache key for a download: services keep separate copies, query strings are ignored
    /// (CDN auth tokens change between clients but the content does not).
    pub fn key(service: &str, path: &str) -> String {
        let mut h = Sha256::new();
        h.update(service.as_bytes());
        h.update(b"\n");
        h.update(path.as_bytes());
        hex::encode(h.finalize())
    }

    fn dir(&self, key: &str) -> PathBuf {
        self.objects().join(&key[0..2]).join(&key[2..4]).join(key)
    }

    fn slice_path(&self, key: &str, idx: u64) -> PathBuf {
        self.dir(key).join(format!("{idx}.slice"))
    }

    fn meta_path(&self, key: &str) -> PathBuf {
        self.dir(key).join("meta.json")
    }

    async fn write_atomic(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let n = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
        let written = async {
            tokio::fs::write(&tmp, data).await?;
            tokio::fs::rename(&tmp, path).await
        };
        if let Err(e) = written.await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
        Ok(())
    }

    pub async fn read_meta(&self, key: &str) -> Option<Meta> {
        if let Some(e) = self.metas.lock().unwrap().get(key) {
            return Some(e.meta.clone());
        }
        let data = tokio::fs::read(self.meta_path(key)).await.ok()?;
        let meta: Meta = serde_json::from_slice(&data).ok()?;
        if meta.slice_size != self.slice_size {
            return None;
        }
        self.remember(key, &meta, None);
        Some(meta)
    }

    pub async fn write_meta(&self, key: &str, meta: &Meta) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(meta).map_err(io::Error::other)?;
        self.write_atomic(&self.meta_path(key), &data).await?;
        self.stored.fetch_add(data.len() as u64, Ordering::Relaxed);
        self.remember(key, meta, Some(std::time::Instant::now()));
        Ok(())
    }

    /// Read a slice if it is stored and has the expected length.
    pub async fn read_slice(&self, key: &str, idx: u64, expected_len: u64) -> Option<Bytes> {
        let data = tokio::fs::read(self.slice_path(key, idx)).await.ok()?;
        (data.len() as u64 == expected_len).then(|| Bytes::from(data))
    }

    pub async fn has_slice(&self, key: &str, idx: u64) -> bool {
        tokio::fs::metadata(self.slice_path(key, idx)).await.is_ok()
    }

    pub async fn write_slice(&self, key: &str, idx: u64, data: &[u8]) -> io::Result<()> {
        self.write_atomic(&self.slice_path(key, idx), data).await?;
        self.stored.fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Remove a stored object, for example when the CDN's copy changed size.
    pub async fn remove(&self, key: &str) {
        self.metas.lock().unwrap().remove(key);
        let _ = tokio::fs::remove_dir_all(self.dir(key)).await;
    }

    /// Mark an object as recently used, so the size limit removes it last.
    /// Only writes to disk if the last mark is more than `TOUCH_EVERY` old.
    pub async fn touch(&self, key: &str) {
        {
            let mut m = self.metas.lock().unwrap();
            if let Some(e) = m.get_mut(key) {
                if e.touched.is_some_and(|t| t.elapsed() < TOUCH_EVERY) {
                    return;
                }
                e.touched = Some(std::time::Instant::now());
            }
        }
        let path = self.meta_path(key);
        let _ = tokio::task::spawn_blocking(move || {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|f| f.set_modified(SystemTime::now()))
        })
        .await;
    }

    /// Lock one slice (or `META_LOCK`) of an object so only one upstream fetch happens.
    pub async fn lock(&self, key: &str, idx: u64) -> OwnedMutexGuard<()> {
        let m = {
            let mut locks = self.locks.lock().unwrap();
            if locks.len() > 4096 {
                locks.retain(|_, w| w.strong_count() > 0);
            }
            let entry = locks.entry((key.to_string(), idx)).or_default();
            match entry.upgrade() {
                Some(m) => m,
                None => {
                    let m = Arc::new(AsyncMutex::new(()));
                    *entry = Arc::downgrade(&m);
                    m
                }
            }
        };
        m.lock_owned().await
    }

    /// Total bytes stored.
    pub async fn size(&self) -> u64 {
        let objects = self.objects();
        tokio::task::spawn_blocking(move || scan(&objects).iter().map(|o| o.bytes).sum())
            .await
            .unwrap_or(0)
    }

    /// Remove least recently used objects until the cache is at most 90% of `max_bytes` and
    /// at least `min_free_bytes` of disk space is free (lancache's CACHE_DISK_SIZE and
    /// MIN_FREE_DISK). Returns (bytes stored afterwards, objects removed).
    ///
    /// With `full_scan` false, the disk is only walked when the tracked size or the free
    /// space says something must go; walking millions of slice files every minute is slow.
    pub async fn evict(
        &self,
        max_bytes: u64,
        min_free_bytes: u64,
        full_scan: bool,
    ) -> (u64, usize) {
        let objects = self.objects();
        let root = self.root.clone();
        if !full_scan {
            let stored = self.stored_bytes();
            let free = free_space(&root, min_free_bytes);
            if stored <= max_bytes && free >= min_free_bytes {
                return (stored, 0);
            }
        }
        let (total, removed) = tokio::task::spawn_blocking(move || {
            let mut list = scan(&objects);
            let mut total: u64 = list.iter().map(|o| o.bytes).sum();
            let free = free_space(&root, min_free_bytes);
            let free_shortfall = min_free_bytes.saturating_sub(free);
            if total <= max_bytes && free_shortfall == 0 {
                return (total, 0);
            }
            let size_target = if total > max_bytes {
                max_bytes / 10 * 9
            } else {
                total
            };
            let target = size_target.min(total.saturating_sub(free_shortfall));
            list.sort_by_key(|o| o.last_used);
            let mut removed = 0;
            for o in list {
                if total <= target {
                    break;
                }
                if std::fs::remove_dir_all(&o.dir).is_ok() {
                    total = total.saturating_sub(o.bytes);
                    removed += 1;
                }
            }
            (total, removed)
        })
        .await
        .unwrap_or((0, 0));
        self.stored.store(total, Ordering::Relaxed);
        if removed > 0 {
            self.metas.lock().unwrap().clear();
        }
        (total, removed)
    }
}

/// Free disk space where the cache lives; `u64::MAX` when no minimum is set.
pub fn free_space(root: &Path, min_free_bytes: u64) -> u64 {
    if min_free_bytes == 0 {
        return u64::MAX;
    }
    let _ = std::fs::create_dir_all(root);
    fs4::available_space(root).unwrap_or(u64::MAX)
}

struct ObjectInfo {
    dir: PathBuf,
    bytes: u64,
    last_used: SystemTime,
}

fn read_dir(p: &Path) -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(p)
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
}

/// Walk objects/aa/bb/<key>/, also deleting temp files left by a crash.
fn scan(objects: &Path) -> Vec<ObjectInfo> {
    let stale = SystemTime::now() - Duration::from_secs(3600);
    let mut out = Vec::new();
    for a in read_dir(objects) {
        for b in read_dir(&a.path()) {
            for obj in read_dir(&b.path()) {
                let mut bytes = 0;
                let mut last_used = SystemTime::UNIX_EPOCH;
                for f in read_dir(&obj.path()) {
                    let Ok(md) = f.metadata() else { continue };
                    let modified = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    let name = f.file_name();
                    let name = name.to_string_lossy();
                    if name.contains(".tmp") && modified < stale {
                        let _ = std::fs::remove_file(f.path());
                        continue;
                    }
                    bytes += md.len();
                    if name == "meta.json" || modified > last_used {
                        last_used = last_used.max(modified);
                    }
                }
                out.push(ObjectInfo {
                    dir: obj.path(),
                    bytes,
                    last_used,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(total: u64, slice: u64) -> Meta {
        Meta {
            service: "steam".into(),
            url: "http://x/y".into(),
            total_len: total,
            slice_size: slice,
            content_type: None,
            etag: None,
            last_modified: None,
            stored_at: now_secs(),
        }
    }

    #[test]
    fn slice_math() {
        let m = meta(2500, 1000);
        assert_eq!(m.slice_count(), 3);
        assert_eq!(m.slice_bounds(0), (0, 1000));
        assert_eq!(m.slice_bounds(2), (2000, 2500));
        assert_eq!(meta(0, 1000).slice_count(), 0);
    }

    #[test]
    fn keys_differ_by_service_and_path() {
        assert_ne!(Cache::key("steam", "/a"), Cache::key("epic", "/a"));
        assert_ne!(Cache::key("steam", "/a"), Cache::key("steam", "/b"));
        assert_eq!(Cache::key("steam", "/a").len(), 64);
    }

    #[tokio::test]
    async fn store_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::new(dir.path(), 1000);
        let k = Cache::key("steam", "/depot/1");
        assert!(c.read_meta(&k).await.is_none());
        c.write_meta(&k, &meta(1500, 1000)).await.unwrap();
        assert_eq!(c.read_meta(&k).await.unwrap().total_len, 1500);
        c.write_slice(&k, 1, &[7u8; 500]).await.unwrap();
        assert!(c.read_slice(&k, 1, 500).await.is_some());
        assert!(
            c.read_slice(&k, 1, 400).await.is_none(),
            "wrong length is a miss"
        );
        assert!(c.has_slice(&k, 1).await);
        assert!(!c.has_slice(&k, 0).await);
        // A different slice size makes old objects invisible.
        let c2 = Cache::new(dir.path(), 2000);
        assert!(c2.read_meta(&k).await.is_none());
        c.remove(&k).await;
        assert!(c.read_meta(&k).await.is_none());
    }

    #[tokio::test]
    async fn eviction_removes_least_recently_used() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::new(dir.path(), 1000);
        let keys: Vec<String> = (0..3).map(|i| Cache::key("s", &format!("/{i}"))).collect();
        for k in &keys {
            c.write_meta(k, &meta(1000, 1000)).await.unwrap();
            c.write_slice(k, 0, &[0u8; 1000]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Use the oldest one again so it is kept. A fresh Cache (as after a restart) loads the
        // metadata first, as the proxy does, and must still write the use to disk.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let c = Cache::new(dir.path(), 1000);
        c.read_meta(&keys[0]).await.unwrap();
        c.touch(&keys[0]).await;
        let before = c.size().await;
        let per_object = before / 3;
        let (after, removed) = c.evict(per_object * 2 + 10, 0, true).await;
        assert_eq!(removed, 2, "evict down to 90% of the limit");
        assert!(after <= per_object * 2);
        assert!(c.read_meta(&keys[0]).await.is_some());
        assert!(c.read_meta(&keys[1]).await.is_none());
    }

    #[tokio::test]
    async fn lock_serializes() {
        let dir = tempfile::tempdir().unwrap();
        let c = Arc::new(Cache::new(dir.path(), 1000));
        let g = c.lock("k", 0).await;
        let c2 = c.clone();
        let t = tokio::spawn(async move { c2.lock("k", 0).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!t.is_finished());
        drop(g);
        t.await.unwrap();
        let _other = c.lock("k", 1).await; // different slice is independent
    }
}
