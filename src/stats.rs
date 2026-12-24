//! Counters, a one-second time series for the admin dashboard, and recent requests.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Seconds of history kept for the dashboard charts.
pub const HISTORY_SECS: usize = 3600;
/// Minutes of history kept for the longer time ranges: a week.
pub const HISTORY_MINUTES: usize = 7 * 24 * 60;
/// Recent requests kept for the dashboard.
pub const RECENT_REQUESTS: usize = 200;

#[derive(Debug)]
pub struct Stats {
    started: Instant,
    dns_cached: AtomicU64,
    dns_forwarded: AtomicU64,
    dns_cache_hits: AtomicU64,
    http_requests: AtomicU64,
    passthrough_requests: AtomicU64,
    https_connections: AtomicU64,
    /// Bytes served to clients from disk.
    hit_bytes: AtomicU64,
    /// Bytes of cacheable downloads fetched from the internet.
    miss_bytes: AtomicU64,
    /// Bytes passed through uncached over HTTP (errors, special cases, other methods).
    bypass_bytes: AtomicU64,
    /// Bytes downloaded through the HTTPS pass-through.
    https_bytes: AtomicU64,
    active_requests: AtomicI64,
    services: Mutex<BTreeMap<String, ServiceStats>>,
    cache_size_bytes: AtomicU64,
    history: Mutex<History>,
    recent: Mutex<VecDeque<RequestEntry>>,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            dns_cached: AtomicU64::new(0),
            dns_forwarded: AtomicU64::new(0),
            dns_cache_hits: AtomicU64::new(0),
            http_requests: AtomicU64::new(0),
            passthrough_requests: AtomicU64::new(0),
            https_connections: AtomicU64::new(0),
            hit_bytes: AtomicU64::new(0),
            miss_bytes: AtomicU64::new(0),
            bypass_bytes: AtomicU64::new(0),
            https_bytes: AtomicU64::new(0),
            active_requests: AtomicI64::new(0),
            services: Mutex::new(BTreeMap::new()),
            cache_size_bytes: AtomicU64::new(0),
            history: Mutex::new(History::default()),
            recent: Mutex::new(VecDeque::with_capacity(RECENT_REQUESTS)),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ServiceStats {
    pub hit_bytes: u64,
    pub miss_bytes: u64,
    pub requests: u64,
}

/// One second of activity.
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct Sample {
    /// Unix time, seconds.
    pub t: u64,
    pub cache_bytes: u64,
    pub internet_bytes: u64,
    pub bypass_bytes: u64,
    pub https_bytes: u64,
    pub requests: u64,
    pub dns_cached: u64,
    pub dns_forwarded: u64,
    pub dns_cache_hits: u64,
    pub active_requests: i64,
}

/// One minute of activity: the totals of its seconds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MinuteSample {
    /// Unix time of the minute's start.
    pub t: u64,
    /// Seconds recorded in this minute.
    pub secs: u64,
    pub cache_bytes: u64,
    pub internet_bytes: u64,
    pub bypass_bytes: u64,
    pub https_bytes: u64,
    pub requests: u64,
    pub dns_cached: u64,
    pub dns_forwarded: u64,
    pub dns_cache_hits: u64,
    /// Busiest second, bytes per second.
    pub cache_peak: u64,
    pub internet_peak: u64,
}

impl MinuteSample {
    fn add(&mut self, s: &Sample) {
        self.secs += 1;
        self.cache_bytes += s.cache_bytes;
        self.internet_bytes += s.internet_bytes;
        self.bypass_bytes += s.bypass_bytes;
        self.https_bytes += s.https_bytes;
        self.requests += s.requests;
        self.dns_cached += s.dns_cached;
        self.dns_forwarded += s.dns_forwarded;
        self.dns_cache_hits += s.dns_cache_hits;
        self.cache_peak = self.cache_peak.max(s.cache_bytes);
        self.internet_peak = self.internet_peak.max(s.internet_bytes);
    }
}

#[derive(Debug, Default)]
struct History {
    samples: VecDeque<Sample>,
    /// The last one is still being filled.
    minutes: VecDeque<MinuteSample>,
    last: Totals,
}

#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    hit: u64,
    miss: u64,
    bypass: u64,
    https: u64,
    requests: u64,
    dns_cached: u64,
    dns_forwarded: u64,
    dns_cache_hits: u64,
}

/// One finished HTTP request, for the dashboard's request list.
#[derive(Debug, Clone, Serialize)]
pub struct RequestEntry {
    pub t: u64,
    pub client: String,
    pub service: String,
    pub method: String,
    pub host: String,
    pub path: String,
    pub status: u16,
    pub cache: String,
    pub bytes: u64,
    pub ms: u64,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub version: &'static str,
    pub uptime_secs: u64,
    pub dns_cached_answers: u64,
    pub dns_forwarded: u64,
    pub dns_cache_hits: u64,
    pub http_requests: u64,
    pub passthrough_requests: u64,
    pub https_connections: u64,
    pub active_requests: i64,
    /// Bytes served from the cache's disk.
    pub hit_bytes: u64,
    /// Bytes of cacheable downloads pulled from the internet.
    pub miss_bytes: u64,
    pub bypass_bytes: u64,
    pub https_bytes: u64,
    /// Share of cacheable bytes served from the cache, 0.0 to 1.0.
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
    pub fn dns_cache_hit(&self) {
        self.dns_cache_hits.fetch_add(1, Relaxed);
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
    pub fn bypass_bytes(&self, n: u64) {
        self.bypass_bytes.fetch_add(n, Relaxed);
    }
    pub fn https_bytes(&self, n: u64) {
        self.https_bytes.fetch_add(n, Relaxed);
    }
    pub fn request_started(&self) {
        self.active_requests.fetch_add(1, Relaxed);
    }
    pub fn request_finished(&self) {
        self.active_requests.fetch_sub(1, Relaxed);
    }
    pub fn set_cache_size(&self, bytes: u64) {
        self.cache_size_bytes.store(bytes, Relaxed);
    }
    pub fn cache_size(&self) -> u64 {
        self.cache_size_bytes.load(Relaxed)
    }

    pub fn hit(&self, service: &str, bytes: u64) {
        self.hit_bytes.fetch_add(bytes, Relaxed);
        let mut s = self.services.lock().unwrap();
        s.entry(service.to_string()).or_default().hit_bytes += bytes;
    }

    pub fn miss(&self, service: &str, bytes: u64) {
        self.miss_bytes.fetch_add(bytes, Relaxed);
        let mut s = self.services.lock().unwrap();
        s.entry(service.to_string()).or_default().miss_bytes += bytes;
    }

    /// Record a finished request for the dashboard's request list.
    pub fn record_request(&self, e: RequestEntry) {
        if e.cache == "HIT" || e.cache == "MISS" {
            let mut s = self.services.lock().unwrap();
            s.entry(e.service.clone()).or_default().requests += 1;
        }
        let mut r = self.recent.lock().unwrap();
        if r.len() == RECENT_REQUESTS {
            r.pop_front();
        }
        r.push_back(e);
    }

    pub fn recent_requests(&self) -> Vec<RequestEntry> {
        self.recent.lock().unwrap().iter().rev().cloned().collect()
    }

    fn totals(&self) -> Totals {
        Totals {
            hit: self.hit_bytes.load(Relaxed),
            miss: self.miss_bytes.load(Relaxed),
            bypass: self.bypass_bytes.load(Relaxed),
            https: self.https_bytes.load(Relaxed),
            requests: self.http_requests.load(Relaxed),
            dns_cached: self.dns_cached.load(Relaxed),
            dns_forwarded: self.dns_forwarded.load(Relaxed),
            dns_cache_hits: self.dns_cache_hits.load(Relaxed),
        }
    }

    /// Take a one-second sample (called once a second).
    pub fn sample(&self, now_unix: u64) -> Sample {
        let t = self.totals();
        let mut h = self.history.lock().unwrap();
        let l = h.last;
        let sample = Sample {
            t: now_unix,
            cache_bytes: t.hit.saturating_sub(l.hit),
            internet_bytes: t.miss.saturating_sub(l.miss)
                + t.bypass.saturating_sub(l.bypass)
                + t.https.saturating_sub(l.https),
            bypass_bytes: t.bypass.saturating_sub(l.bypass),
            https_bytes: t.https.saturating_sub(l.https),
            requests: t.requests.saturating_sub(l.requests),
            dns_cached: t.dns_cached.saturating_sub(l.dns_cached),
            dns_forwarded: t.dns_forwarded.saturating_sub(l.dns_forwarded),
            dns_cache_hits: t.dns_cache_hits.saturating_sub(l.dns_cache_hits),
            active_requests: self.active_requests.load(Relaxed),
        };
        h.last = t;
        if h.samples.len() == HISTORY_SECS {
            h.samples.pop_front();
        }
        h.samples.push_back(sample);
        let minute = now_unix - now_unix % 60;
        // Also adds to the last minute if the clock was set back.
        if h.minutes.back().is_none_or(|m| m.t < minute) {
            if h.minutes.len() == HISTORY_MINUTES {
                h.minutes.pop_front();
            }
            h.minutes.push_back(MinuteSample {
                t: minute,
                ..Default::default()
            });
        }
        if let Some(m) = h.minutes.back_mut() {
            m.add(&sample);
        }
        sample
    }

    /// The last `seconds` of samples, oldest first.
    pub fn series(&self, seconds: usize) -> Vec<Sample> {
        let h = self.history.lock().unwrap();
        let skip = h.samples.len().saturating_sub(seconds);
        h.samples.iter().skip(skip).copied().collect()
    }

    /// The last `count` minutes, oldest first. The newest is still being filled.
    pub fn minutes(&self, count: usize) -> Vec<MinuteSample> {
        let h = self.history.lock().unwrap();
        let skip = h.minutes.len().saturating_sub(count);
        h.minutes.iter().skip(skip).copied().collect()
    }

    /// Put back minutes saved by an earlier run.
    pub fn restore_minutes(&self, minutes: Vec<MinuteSample>) {
        self.history.lock().unwrap().minutes = minutes.into();
    }

    pub fn snapshot(&self) -> Snapshot {
        let services = self.services.lock().unwrap().clone();
        let t = self.totals();
        let total = t.hit + t.miss;
        Snapshot {
            version: env!("CARGO_PKG_VERSION"),
            uptime_secs: self.started.elapsed().as_secs(),
            dns_cached_answers: t.dns_cached,
            dns_forwarded: t.dns_forwarded,
            dns_cache_hits: t.dns_cache_hits,
            http_requests: t.requests,
            passthrough_requests: self.passthrough_requests.load(Relaxed),
            https_connections: self.https_connections.load(Relaxed),
            active_requests: self.active_requests.load(Relaxed),
            hit_bytes: t.hit,
            miss_bytes: t.miss,
            bypass_bytes: t.bypass,
            https_bytes: t.https,
            hit_ratio: if total == 0 {
                0.0
            } else {
                t.hit as f64 / total as f64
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

    #[test]
    fn minutes_add_up_and_continue_after_a_restart() {
        let s = Stats::default();
        s.restore_minutes(vec![MinuteSample {
            t: 60,
            secs: 10,
            cache_bytes: 7,
            ..Default::default()
        }]);
        s.hit("steam", 1000);
        s.sample(118);
        s.hit("steam", 500);
        s.sample(119);
        s.sample(120);
        let m = s.minutes(10);
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].t, m[0].secs), (60, 12));
        assert_eq!((m[0].cache_bytes, m[0].cache_peak), (1507, 1000));
        assert_eq!((m[1].t, m[1].secs), (120, 1));
        assert_eq!(s.minutes(1)[0].t, 120);
    }

    #[test]
    fn samples_are_per_second_deltas() {
        let s = Stats::default();
        s.sample(1);
        s.hit("steam", 1000);
        s.miss("epic", 200);
        s.bypass_bytes(30);
        s.https_bytes(5);
        s.sample(2);
        s.sample(3);
        let series = s.series(10);
        assert_eq!(series.len(), 3);
        assert_eq!(series[1].cache_bytes, 1000);
        assert_eq!(series[1].internet_bytes, 235);
        assert_eq!(series[2].cache_bytes, 0);
        assert_eq!(s.series(1).len(), 1);
    }
}
