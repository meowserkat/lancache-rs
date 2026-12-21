//! Loading and matching the cache-domains hostname lists.
//!
//! Format: <https://github.com/uklans/cache-domains>. `cache_domains.json` lists services,
//! each with text files of hostnames. A line starting with `*.` matches any subdomain.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tracing::{info, warn};

use crate::config::Config;

#[derive(Debug, Default, Clone)]
pub struct DomainMap {
    exact: HashMap<String, String>,
    wildcard: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct Index {
    cache_domains: Vec<IndexEntry>,
}

#[derive(Debug, Deserialize)]
struct IndexEntry {
    name: String,
    domain_files: Vec<String>,
}

fn normalize(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

impl DomainMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add the hostnames in one cache-domains text file for `service`.
    pub fn add_list(&mut self, service: &str, text: &str) {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("*.") {
                self.wildcard.insert(normalize(rest), service.to_string());
            } else {
                self.exact.insert(normalize(line), service.to_string());
            }
        }
    }

    /// The service a hostname belongs to, if it is cached.
    pub fn lookup(&self, host: &str) -> Option<&str> {
        let host = normalize(host);
        if let Some(s) = self.exact.get(&host) {
            return Some(s);
        }
        let mut rest = host.as_str();
        while let Some(idx) = rest.find('.') {
            rest = &rest[idx + 1..];
            if let Some(s) = self.wildcard.get(rest) {
                return Some(s);
            }
        }
        None
    }

    pub fn len(&self) -> usize {
        self.exact.len() + self.wildcard.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn services(&self) -> Vec<String> {
        let mut s: Vec<String> = self
            .exact
            .values()
            .chain(self.wildcard.values())
            .cloned()
            .collect();
        s.sort();
        s.dedup();
        s
    }

    /// Build a map from a directory holding `cache_domains.json` and its text files.
    pub fn from_dir(dir: &Path, cfg: &Config) -> Result<Self> {
        let index_text = std::fs::read_to_string(dir.join("cache_domains.json"))
            .with_context(|| format!("reading {}", dir.join("cache_domains.json").display()))?;
        let index: Index =
            serde_json::from_str(&index_text).context("parsing cache_domains.json")?;
        let mut map = DomainMap::new();
        for entry in index.cache_domains {
            if !cfg.service_enabled(&entry.name) {
                continue;
            }
            for file in &entry.domain_files {
                let path = dir.join(safe_file_name(file)?);
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                map.add_list(&entry.name, &text);
            }
        }
        if map.is_empty() {
            bail!("no hostnames loaded from {}", dir.display());
        }
        Ok(map)
    }
}

/// cache-domains file names are plain names like `steam.txt`; refuse anything else.
fn safe_file_name(name: &str) -> Result<&str> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('.');
    if !ok {
        bail!("unexpected file name in cache_domains.json: {name:?}");
    }
    Ok(name)
}

fn download_dir(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("cache-domains")
}

async fn download(cfg: &Config, dest: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let base = cfg.cache_domains.url.trim_end_matches('/');
    let get = |name: String| {
        let client = client.clone();
        let url = format!("{base}/{name}");
        async move {
            let resp = client.get(&url).send().await?.error_for_status()?;
            anyhow::Ok(resp.text().await?)
        }
    };
    let index_text = get("cache_domains.json".into()).await?;
    let index: Index = serde_json::from_str(&index_text).context("parsing cache_domains.json")?;
    let tmp = dest.with_extension("tmp");
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    tokio::fs::create_dir_all(&tmp).await?;
    for entry in &index.cache_domains {
        for file in &entry.domain_files {
            let file = safe_file_name(file)?;
            let text = get(file.to_string()).await?;
            tokio::fs::write(tmp.join(file), text).await?;
        }
    }
    tokio::fs::write(tmp.join("cache_domains.json"), index_text).await?;
    let _ = tokio::fs::remove_dir_all(dest).await;
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}

/// Load the hostname lists: a local copy if configured, otherwise download them, falling back
/// to the last downloaded copy when offline.
pub async fn load(cfg: &Config) -> Result<DomainMap> {
    if let Some(path) = &cfg.cache_domains.path {
        let map = DomainMap::from_dir(path, cfg)?;
        info!(hostnames = map.len(), path = %path.display(), "loaded cache-domains");
        return Ok(map);
    }
    let dir = download_dir(cfg);
    match download(cfg, &dir).await {
        Ok(()) => info!(url = %cfg.cache_domains.url, "downloaded cache-domains"),
        Err(e) => warn!("could not download cache-domains ({e:#}); trying the saved copy"),
    }
    let map = DomainMap::from_dir(&dir, cfg).context(
        "no cache-domains lists available; connect to the internet once or set cache_domains.path",
    )?;
    info!(
        hostnames = map.len(),
        services = map.services().len(),
        "loaded cache-domains"
    );
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> DomainMap {
        let mut m = DomainMap::new();
        m.add_list("steam", "lancache.steamcontent.com\n");
        m.add_list(
            "blizzard",
            "# comment\n*.cdn.blizzard.com\ncdn.blizzard.com\nlevel3.blizzard.com # trailing\n",
        );
        m
    }

    #[test]
    fn exact_and_wildcard() {
        let m = sample();
        assert_eq!(m.lookup("lancache.steamcontent.com"), Some("steam"));
        assert_eq!(m.lookup("LANCACHE.SteamContent.com."), Some("steam"));
        assert_eq!(m.lookup("cdn.blizzard.com"), Some("blizzard"));
        assert_eq!(m.lookup("us.cdn.blizzard.com"), Some("blizzard"));
        assert_eq!(m.lookup("a.b.cdn.blizzard.com"), Some("blizzard"));
        assert_eq!(m.lookup("level3.blizzard.com"), Some("blizzard"));
        assert_eq!(m.lookup("blizzard.com"), None);
        assert_eq!(m.lookup("example.com"), None);
        assert_eq!(m.services(), vec!["blizzard", "steam"]);
    }

    #[test]
    fn wildcard_does_not_match_bare_domain() {
        let mut m = DomainMap::new();
        m.add_list("x", "*.example.net\n");
        assert_eq!(m.lookup("example.net"), None);
        assert_eq!(m.lookup("a.example.net"), Some("x"));
    }

    #[test]
    fn from_dir_respects_filters() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("cache_domains.json"),
            r#"{"cache_domains":[
                {"name":"steam","description":"s","domain_files":["steam.txt"]},
                {"name":"riot","description":"r","domain_files":["riot.txt"]}]}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("steam.txt"), "lancache.steamcontent.com\n").unwrap();
        std::fs::write(dir.path().join("riot.txt"), "riot.example\n").unwrap();
        let cfg = Config::from_toml(
            "cache_ip = \"10.0.0.2\"\n[cache_domains]\ndisabled_services=[\"riot\"]",
        )
        .unwrap();
        let m = DomainMap::from_dir(dir.path(), &cfg).unwrap();
        assert_eq!(m.lookup("riot.example"), None);
        assert_eq!(m.lookup("lancache.steamcontent.com"), Some("steam"));
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(safe_file_name("../etc/passwd").is_err());
        assert!(safe_file_name("steam.txt").is_ok());
    }
}
