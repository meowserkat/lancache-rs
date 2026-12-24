//! A week of per-minute activity, kept in `<cache_dir>/sessions/history.jsonl` so the
//! dashboard's longer time ranges survive a restart.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::stats::{HISTORY_MINUTES, MinuteSample};

fn file(cache_dir: &Path) -> PathBuf {
    cache_dir.join("sessions").join("history.jsonl")
}

/// The saved minutes of the last week, oldest first. Unreadable lines are skipped.
pub fn load(cache_dir: &Path, now: u64) -> Vec<MinuteSample> {
    let text = std::fs::read(file(cache_dir)).unwrap_or_default();
    let oldest = now.saturating_sub(HISTORY_MINUTES as u64 * 60);
    let minutes: BTreeMap<u64, MinuteSample> = text
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<MinuteSample>(line).ok())
        .filter(|m| m.t > oldest && m.t <= now)
        // A minute written again after a restart replaces its first part.
        .map(|m| (m.t, m))
        .collect();
    minutes.into_values().collect()
}

fn lines(minutes: &[MinuteSample]) -> Vec<u8> {
    let mut out = Vec::new();
    for m in minutes {
        let _ = serde_json::to_writer(&mut out, m);
        out.push(b'\n');
    }
    out
}

/// Write the whole history, dropping what is too old.
pub fn save(cache_dir: &Path, minutes: &[MinuteSample]) -> std::io::Result<()> {
    let path = file(cache_dir);
    std::fs::create_dir_all(cache_dir.join("sessions"))?;
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, lines(minutes))?;
    std::fs::rename(&tmp, &path)
}

/// Add one minute at the end.
pub fn append(cache_dir: &Path, minute: &MinuteSample) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file(cache_dir))?
        .write_all(&lines(std::slice::from_ref(minute)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_restarts_and_bad_lines() {
        let dir = tempfile::tempdir().unwrap();
        let m = |t, cache_bytes| MinuteSample {
            t,
            cache_bytes,
            ..Default::default()
        };
        let now = 10_000_000;
        assert!(load(dir.path(), now).is_empty());
        save(dir.path(), &[m(60, 1), m(now - 120, 2), m(now - 60, 3)]).unwrap();
        append(dir.path(), &m(now - 60, 5)).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(file(dir.path()))
            .unwrap();
        f.write_all(b"{\"t\":99").unwrap();
        let got = load(dir.path(), now);
        assert_eq!(got.len(), 2, "over a week old and broken lines are dropped");
        assert_eq!(got[0].cache_bytes, 2);
        assert_eq!(got[1].cache_bytes, 5);
    }
}
