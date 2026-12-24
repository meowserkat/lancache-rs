//! Sessions: one per run of the cache, from start to stop.
//!
//! Each session keeps its totals and a per-minute record of traffic from cache and from the
//! internet. It is saved to `<cache_dir>/sessions/` every minute and at shutdown, so past
//! LAN parties can be looked back on after a restart.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::stats::Sample;

/// Past sessions kept on disk.
const KEEP_SESSIONS: usize = 100;
/// Most minutes stored per session (30 days).
const MAX_MINUTES: usize = 30 * 24 * 60;

/// One minute of traffic.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Minute {
    /// Unix time of the minute's start.
    pub t: u64,
    pub cache_bytes: u64,
    pub internet_bytes: u64,
    /// Busiest second in the minute, bytes per second.
    pub cache_peak: u64,
    pub internet_peak: u64,
}

/// A session's totals, without its minutes.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    /// The start time in Unix seconds, as a string.
    pub id: String,
    pub started: u64,
    /// When the session was last saved; for a stopped session, its end.
    pub last_update: u64,
    /// Set when the cache shut down cleanly.
    pub ended: Option<u64>,
    pub version: String,
    /// Bytes served from the cache.
    pub cache_bytes: u64,
    /// Bytes downloaded from the internet (cache misses, uncached HTTP and HTTPS).
    pub internet_bytes: u64,
    pub cache_peak: u64,
    pub internet_peak: u64,
    #[serde(default)]
    pub current: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Session {
    #[serde(flatten)]
    pub summary: Summary,
    pub minutes: Vec<Minute>,
}

struct State {
    current: Session,
    /// The minute being filled.
    open: Option<Minute>,
    past: Vec<Summary>,
}

pub struct Sessions {
    dir: Mutex<Option<PathBuf>>,
    state: Mutex<State>,
}

fn load(path: &Path) -> Option<Session> {
    let data = std::fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

fn file_name(id: &str) -> String {
    format!("session-{id}.json")
}

impl Sessions {
    /// Start a new session. `dir` is where sessions are saved; `None` keeps them in memory.
    pub fn start(dir: Option<PathBuf>, now: u64) -> Self {
        let mut past = Vec::new();
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
            let mut files: Vec<PathBuf> = std::fs::read_dir(d)
                .map(|it| {
                    it.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.starts_with("session-") && n.ends_with(".json"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            files.sort();
            // Keep the newest KEEP_SESSIONS - 1, leaving room for this one.
            while files.len() >= KEEP_SESSIONS {
                let _ = std::fs::remove_file(files.remove(0));
            }
            for f in files {
                if let Some(s) = load(&f) {
                    let mut sum = s.summary;
                    sum.current = false;
                    past.push(sum);
                }
            }
            past.sort_by_key(|s| std::cmp::Reverse(s.started));
        }
        let current = Session {
            summary: Summary {
                id: now.to_string(),
                started: now,
                last_update: now,
                ended: None,
                version: env!("CARGO_PKG_VERSION").to_string(),
                current: true,
                ..Default::default()
            },
            minutes: Vec::new(),
        };
        Self {
            dir: Mutex::new(dir),
            state: Mutex::new(State {
                current,
                open: None,
                past,
            }),
        }
    }

    fn dir(&self) -> Option<PathBuf> {
        self.dir.lock().unwrap().clone()
    }

    /// Save sessions in another folder from now on, with a copy of the past ones.
    pub fn move_to(&self, new: PathBuf) -> std::io::Result<()> {
        std::fs::create_dir_all(&new)?;
        if let Some(old) = self.dir() {
            for s in &self.state.lock().unwrap().past {
                let (from, to) = (old.join(file_name(&s.id)), new.join(file_name(&s.id)));
                if !to.exists() {
                    let _ = std::fs::copy(from, to);
                }
            }
        }
        *self.dir.lock().unwrap() = Some(new);
        self.save();
        Ok(())
    }

    /// Add one second of traffic. Returns true when a minute was completed (time to save).
    pub fn record(&self, s: &Sample) -> bool {
        let mut st = self.state.lock().unwrap();
        let minute_start = s.t - s.t % 60;
        let mut closed = false;
        if let Some(open) = st.open
            && open.t != minute_start
        {
            if st.current.minutes.len() >= MAX_MINUTES {
                st.current.minutes.remove(0);
            }
            st.current.minutes.push(open);
            st.open = None;
            closed = true;
        }
        let m = st.open.get_or_insert(Minute {
            t: minute_start,
            ..Default::default()
        });
        m.cache_bytes += s.cache_bytes;
        m.internet_bytes += s.internet_bytes;
        m.cache_peak = m.cache_peak.max(s.cache_bytes);
        m.internet_peak = m.internet_peak.max(s.internet_bytes);
        let sum = &mut st.current.summary;
        sum.cache_bytes += s.cache_bytes;
        sum.internet_bytes += s.internet_bytes;
        sum.cache_peak = sum.cache_peak.max(s.cache_bytes);
        sum.internet_peak = sum.internet_peak.max(s.internet_bytes);
        sum.last_update = s.t;
        closed
    }

    /// The current session including the minute being filled.
    pub fn current(&self) -> Session {
        let st = self.state.lock().unwrap();
        let mut s = st.current.clone();
        if let Some(open) = st.open {
            s.minutes.push(open);
        }
        s
    }

    /// All sessions, newest (the running one) first.
    pub fn list(&self) -> Vec<Summary> {
        let st = self.state.lock().unwrap();
        let mut out = vec![st.current.summary.clone()];
        out.extend(st.past.iter().cloned());
        out
    }

    /// One session with its minutes.
    pub fn get(&self, id: &str) -> Option<Session> {
        if self.state.lock().unwrap().current.summary.id == id {
            return Some(self.current());
        }
        if !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut s = load(&self.dir()?.join(file_name(id)))?;
        s.summary.current = false;
        Some(s)
    }

    /// Save the current session to disk.
    pub fn save(&self) {
        let Some(dir) = self.dir() else { return };
        let s = self.current();
        let path = dir.join(file_name(&s.summary.id));
        let tmp = path.with_extension("json.tmp");
        let res = serde_json::to_vec(&s)
            .map_err(std::io::Error::other)
            .and_then(|data| std::fs::write(&tmp, data))
            .and_then(|_| std::fs::rename(&tmp, &path));
        if let Err(e) = res {
            warn!(path = %path.display(), "could not save session: {e}");
        }
    }

    /// Mark the session ended and save it (at shutdown).
    pub fn finish(&self, now: u64) {
        {
            let mut st = self.state.lock().unwrap();
            st.current.summary.ended = Some(now);
            st.current.summary.last_update = now;
        }
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: u64, cache: u64, internet: u64) -> Sample {
        Sample {
            t,
            cache_bytes: cache,
            internet_bytes: internet,
            ..Default::default()
        }
    }

    #[test]
    fn records_minutes_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let s = Sessions::start(Some(dir.path().to_path_buf()), 1000);
        assert!(!s.record(&sample(1000, 10, 1)));
        assert!(!s.record(&sample(1019, 30, 2)));
        assert!(
            s.record(&sample(1020, 5, 0)),
            "a new minute closes the last one"
        );
        let cur = s.current();
        assert_eq!(cur.minutes.len(), 2);
        assert_eq!(cur.minutes[0].t, 960);
        assert_eq!(cur.minutes[0].cache_bytes, 40);
        assert_eq!(cur.minutes[0].cache_peak, 30);
        assert_eq!(cur.summary.cache_bytes, 45);
        assert_eq!(cur.summary.internet_bytes, 3);
        s.finish(1030);

        // After a restart the old session is listed and can be opened.
        let s2 = Sessions::start(Some(dir.path().to_path_buf()), 2000);
        let list = s2.list();
        assert_eq!(list.len(), 2);
        assert!(list[0].current);
        assert_eq!(list[1].id, "1000");
        assert_eq!(list[1].ended, Some(1030));
        assert!(!list[1].current);
        let old = s2.get("1000").unwrap();
        assert_eq!(old.minutes.len(), 2);
        assert_eq!(old.summary.cache_bytes, 45);
        assert!(s2.get("../x").is_none());
    }
}
