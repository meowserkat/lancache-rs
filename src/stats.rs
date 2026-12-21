//! Counters for cache hits, misses and DNS answers.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use serde::Serialize;

#[derive(Debug, Default)]
pub struct Stats {
    dns_cached: AtomicU64,
    dns_forwarded: AtomicU64,
    http_requests: AtomicU64,
    passthrough_requests: AtomicU64,
    https_connections: AtomicU64,
    services: Mutex<BTreeMap<String, ServiceStats>>,
    cache_size_bytes: AtomicU64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ServiceStats {
    pub hit_bytes: u64,
    pub miss_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub version: &'static str,
    pub dns_cached_answers: u64,
    pub dns_forwarded: u64,
    pub http_requests: u64,
    pub passthrough_requests: u64,
    pub https_connections: u64,
    pub hit_bytes: u64,
    pub miss_bytes: u64,
    /// Share of bytes served from the cache, 0.0 to 1.0.
    pub hit_ratio: f64,
    pub cache_size_bytes: u64,
    pub services: BTreeMap<String, ServiceStats>,
}

impl Stats {
    pub fn dns_cached(&self) {
        self.dns_cached.fetch_add(1, Relaxed);
    }
    pub fn dns_forwarded(&self) {
        self.dns_forwarded.fetch_add(1, Relaxed);
    }
    pub fn http_request(&self) {
        self.http_requests.fetch_add(1, Relaxed);
    }
    pub fn passthrough(&self) {
        self.passthrough_requests.fetch_add(1, Relaxed);
    }
    pub fn https_connection(&self) {
        self.https_connections.fetch_add(1, Relaxed);
    }
    pub fn set_cache_size(&self, bytes: u64) {
        self.cache_size_bytes.store(bytes, Relaxed);
    }
    pub fn add_cache_size(&self, bytes: u64) {
        self.cache_size_bytes.fetch_add(bytes, Relaxed);
    }

    pub fn hit(&self, service: &str, bytes: u64) {
        let mut s = self.services.lock().unwrap();
        s.entry(service.to_string()).or_default().hit_bytes += bytes;
    }

    pub fn miss(&self, service: &str, bytes: u64) {
        let mut s = self.services.lock().unwrap();
        s.entry(service.to_string()).or_default().miss_bytes += bytes;
    }

    pub fn snapshot(&self) -> Snapshot {
        let services = self.services.lock().unwrap().clone();
        let hit: u64 = services.values().map(|s| s.hit_bytes).sum();
        let miss: u64 = services.values().map(|s| s.miss_bytes).sum();
        let total = hit + miss;
        Snapshot {
            version: env!("CARGO_PKG_VERSION"),
            dns_cached_answers: self.dns_cached.load(Relaxed),
            dns_forwarded: self.dns_forwarded.load(Relaxed),
            http_requests: self.http_requests.load(Relaxed),
            passthrough_requests: self.passthrough_requests.load(Relaxed),
            https_connections: self.https_connections.load(Relaxed),
            hit_bytes: hit,
            miss_bytes: miss,
            hit_ratio: if total == 0 {
                0.0
            } else {
                hit as f64 / total as f64
            },
            cache_size_bytes: self.cache_size_bytes.load(Relaxed),
            services,
        }
    }
}

/// Format a byte count for log lines.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_and_format() {
        let s = Stats::default();
        s.hit("steam", 300);
        s.miss("steam", 100);
        let snap = s.snapshot();
        assert_eq!(snap.hit_bytes, 300);
        assert!((snap.hit_ratio - 0.75).abs() < 1e-9);
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
    }
}
