//! Configuration file (TOML).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Default location of cache-domains, the community list of CDN hostnames.
pub const DEFAULT_CACHE_DOMAINS_URL: &str =
    "https://raw.githubusercontent.com/uklans/cache-domains/master";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// IP address of this machine on the LAN. DNS answers for cached services point here.
    pub cache_ip: Ipv4Addr,
    /// Address the DNS, HTTP and HTTPS listeners bind to. Defaults to `cache_ip`.
    /// Binding the LAN IP (not 0.0.0.0) avoids clashing with systemd-resolved on Ubuntu.
    #[serde(default)]
    pub listen_ip: Option<IpAddr>,
    /// Real DNS servers used for everything that is not cached, and by the cache itself
    /// to find the real CDN servers.
    #[serde(default = "default_upstream_dns")]
    pub upstream_dns: Vec<IpAddr>,
    /// Where cached downloads are stored.
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    /// Maximum disk space for the cache, in GB. Least recently used downloads are removed
    /// when the cache grows past this.
    #[serde(default = "default_cache_max_size_gb")]
    pub cache_max_size_gb: u64,
    /// Free disk space to keep at all times, in GB (lancache's MIN_FREE_DISK). Least recently
    /// used downloads are removed when free space drops below this.
    #[serde(default = "default_cache_min_free_gb")]
    pub cache_min_free_gb: u64,
    /// lancache-style access log (`cachelog` format). Defaults to `<cache_dir>/logs/access.log`.
    /// Set to "" to turn it off.
    #[serde(default)]
    pub access_log: Option<PathBuf>,
    /// Only serve clients on local networks (private, loopback, link-local and CGNAT
    /// addresses). Keeps the cache from becoming an open DNS resolver or open proxy if its
    /// ports are ever reachable from the internet.
    #[serde(default = "default_true")]
    pub lan_only: bool,
    #[serde(default)]
    pub dns: DnsConfig,
    #[serde(default)]
    pub http: HttpConfig,
    #[serde(default)]
    pub https_passthrough: HttpsConfig,
    #[serde(default)]
    pub cache_domains: CacheDomainsConfig,
    #[serde(default)]
    pub stats: StatsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DnsConfig {
    pub enabled: bool,
    pub port: u16,
    /// TTL in seconds of the A records that point at the cache (lancache-dns uses 600).
    pub ttl: u32,
    /// IPs given out for cached hostnames (lancache's LANCACHE_IP). Several IPs can speed up
    /// Steam. Defaults to `cache_ip`.
    pub answer_ips: Vec<Ipv4Addr>,
    /// Per-service IPs (lancache's <SERVICE>CACHE_IP), for example `steam = ["10.0.0.5"]`.
    pub service_ips: BTreeMap<String, Vec<Ipv4Addr>>,
    /// Clients whose lookups are never pointed at the cache (lancache's PASSTHRU_IPS).
    /// The cache's own IPs are always passed through, as in lancache-dns.
    pub passthru_ips: Vec<IpAddr>,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 53,
            ttl: 600,
            answer_ips: Vec::new(),
            service_ips: BTreeMap::new(),
            passthru_ips: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    pub enabled: bool,
    pub port: u16,
    /// Downloads are stored in slices of this many MiB, like lancache's nginx slice module.
    pub slice_size_mib: u64,
    /// Port of the real CDN servers. Only changed for testing.
    pub upstream_port: u16,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 80,
            slice_size_mib: 1,
            upstream_port: 80,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpsConfig {
    pub enabled: bool,
    pub port: u16,
    /// Port of the real CDN servers. Only changed for testing.
    pub upstream_port: u16,
}

impl Default for HttpsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 443,
            upstream_port: 443,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CacheDomainsConfig {
    /// Base URL of the cache-domains repository (raw files).
    pub url: String,
    /// Use a local copy of cache-domains instead of downloading it.
    pub path: Option<PathBuf>,
    /// Services to leave out, by their cache-domains name (for example "riot").
    pub disabled_services: Vec<String>,
    /// If set, only these services are cached.
    pub enabled_services: Option<Vec<String>>,
}

impl Default for CacheDomainsConfig {
    fn default() -> Self {
        Self {
            url: DEFAULT_CACHE_DOMAINS_URL.to_string(),
            path: None,
            disabled_services: Vec::new(),
            enabled_services: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StatsConfig {
    /// Address for the JSON stats page. Set to "" to turn it off.
    pub listen: String,
    /// How often to log a stats summary, in seconds. 0 turns it off.
    pub log_interval_secs: u64,
}

impl Default for StatsConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:9581".to_string(),
            log_interval_secs: 300,
        }
    }
}

/// Same default as lancache (Google DNS).
fn default_true() -> bool {
    true
}

fn default_upstream_dns() -> Vec<IpAddr> {
    vec![
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)),
    ]
}

fn default_cache_min_free_gb() -> u64 {
    10
}

fn default_cache_dir() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(base).join("lancache").join("cache")
    } else {
        PathBuf::from("/var/cache/lancache")
    }
}

fn default_cache_max_size_gb() -> u64 {
    1000
}

/// Default config file location for this OS.
pub fn default_config_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(base).join("lancache").join("lancache.toml")
    } else {
        PathBuf::from("/etc/lancache/lancache.toml")
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        Self::from_toml(&text).with_context(|| format!("in config file {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        if self.cache_ip.is_unspecified() || self.cache_ip.is_loopback() {
            bail!(
                "cache_ip must be this machine's LAN address (for example 192.168.1.10), not {}",
                self.cache_ip
            );
        }
        // Steam, Origin and Riot only use a cache on a private address, so lancache-dns
        // refuses anything else; so do we.
        for ip in std::iter::once(&self.cache_ip)
            .chain(&self.dns.answer_ips)
            .chain(self.dns.service_ips.values().flatten())
        {
            if !ip.is_private() {
                bail!(
                    "{ip} is not a private (RFC 1918) address. Steam, Origin and Riot only use a \
                     cache on 10.x.x.x, 172.16-31.x.x or 192.168.x.x addresses"
                );
            }
        }
        if self.upstream_dns.is_empty() {
            bail!("upstream_dns needs at least one DNS server");
        }
        if self.upstream_dns.contains(&IpAddr::V4(self.cache_ip)) {
            bail!("upstream_dns must not contain cache_ip; lookups would loop back to the cache");
        }
        if self.http.slice_size_mib == 0 || self.http.slice_size_mib > 64 {
            bail!("http.slice_size_mib must be between 1 and 64");
        }
        if !self.stats.listen.is_empty() {
            self.stats
                .listen
                .parse::<SocketAddr>()
                .context("stats.listen must look like 127.0.0.1:9581")?;
        }
        Ok(())
    }

    /// IPs handed out for a cached hostname of `service`.
    pub fn answer_ips(&self, service: &str) -> Vec<Ipv4Addr> {
        if let Some(ips) = self.dns.service_ips.get(service).filter(|v| !v.is_empty()) {
            return ips.clone();
        }
        if !self.dns.answer_ips.is_empty() {
            return self.dns.answer_ips.clone();
        }
        vec![self.cache_ip]
    }

    /// Path of the lancache-format access log, if enabled.
    pub fn access_log_path(&self) -> Option<PathBuf> {
        match &self.access_log {
            Some(p) if p.as_os_str().is_empty() => None,
            Some(p) => Some(p.clone()),
            None => Some(self.cache_dir.join("logs").join("access.log")),
        }
    }

    pub fn listen_ip(&self) -> IpAddr {
        self.listen_ip.unwrap_or(IpAddr::V4(self.cache_ip))
    }

    pub fn slice_size(&self) -> u64 {
        self.http.slice_size_mib * 1024 * 1024
    }

    pub fn stats_listen(&self) -> Option<SocketAddr> {
        self.stats.listen.parse().ok()
    }

    /// Whether a cache-domains service should be cached.
    pub fn service_enabled(&self, name: &str) -> bool {
        let cd = &self.cache_domains;
        if cd.disabled_services.iter().any(|s| s == name) {
            return false;
        }
        match &cd.enabled_services {
            Some(list) => list.iter().any(|s| s == name),
            None => true,
        }
    }
}

/// An example config file, printed by `lancache example-config`.
pub const EXAMPLE_CONFIG: &str = r#"# lancache-rs configuration

# This machine's IP address on the LAN. Clients are sent here for cached downloads.
cache_ip = "192.168.1.10"

# Address to listen on. Defaults to cache_ip. Use "0.0.0.0" to listen everywhere.
# listen_ip = "192.168.1.10"

# Real DNS servers, used for everything that is not cached (lancache's UPSTREAM_DNS).
# Never point this at lancache itself.
upstream_dns = ["8.8.8.8", "8.8.4.4"]

# Where downloads are stored, and how much disk space they may use (GB).
# cache_dir = "/var/cache/lancache"          # Linux default
# cache_dir = "C:\\ProgramData\\lancache\\cache"  # Windows default
cache_max_size_gb = 1000
cache_min_free_gb = 10

# lancache-format access log (default: <cache_dir>/logs/access.log, "" turns it off).
# access_log = "/var/log/lancache/access.log"

# Only answer PCs on local networks (private addresses). Keeps the cache from being used as
# an open DNS resolver or proxy if a port is ever opened to the internet.
lan_only = true

[dns]
enabled = true
port = 53
ttl = 600
# IPs given out for cached hostnames (lancache's LANCACHE_IP). Defaults to cache_ip.
# answer_ips = ["192.168.1.10", "192.168.1.11"]
# Clients that should never be sent to the cache (lancache's PASSTHRU_IPS).
# passthru_ips = ["192.168.1.20"]

# Per-service IPs (lancache's STEAMCACHE_IP and friends).
# [dns.service_ips]
# steam = ["192.168.1.12"]

[http]
enabled = true
port = 80
slice_size_mib = 1

[https_passthrough]
enabled = true
port = 443

[cache_domains]
# url = "https://raw.githubusercontent.com/uklans/cache-domains/master"
# path = "/opt/cache-domains"     # use a local copy instead of downloading
# enabled_services = ["steam", "epicgames", "blizzard", "wsus"]
disabled_services = []

[stats]
# Admin web page. Use "0.0.0.0:9581" to open it from other PCs on the LAN.
listen = "127.0.0.1:9581"
log_interval_secs = 300
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let cfg = Config::from_toml(EXAMPLE_CONFIG).unwrap();
        assert_eq!(cfg.cache_ip, Ipv4Addr::new(192, 168, 1, 10));
        assert_eq!(cfg.dns.port, 53);
        assert_eq!(cfg.slice_size(), 1024 * 1024);
        assert_eq!(cfg.listen_ip(), IpAddr::V4(cfg.cache_ip));
    }

    #[test]
    fn minimal_config_uses_defaults() {
        let cfg = Config::from_toml("cache_ip = \"10.0.0.2\"").unwrap();
        assert!(cfg.dns.enabled && cfg.http.enabled && cfg.https_passthrough.enabled);
        assert_eq!(cfg.upstream_dns.len(), 2);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::from_toml("cache_ip = \"127.0.0.1\"").is_err());
        assert!(
            Config::from_toml("cache_ip = \"8.8.4.4\"").is_err(),
            "public IPs are refused"
        );
        assert!(
            Config::from_toml("cache_ip = \"10.0.0.2\"\nupstream_dns = [\"10.0.0.2\"]").is_err()
        );
        assert!(Config::from_toml("cache_ip = \"10.0.0.2\"\nbogus = 1").is_err());
    }

    #[test]
    fn service_filters() {
        let cfg = Config::from_toml(
            "cache_ip = \"10.0.0.2\"\n[cache_domains]\nenabled_services=[\"steam\",\"riot\"]\ndisabled_services=[\"riot\"]",
        )
        .unwrap();
        assert!(cfg.service_enabled("steam"));
        assert!(!cfg.service_enabled("riot"));
        assert!(!cfg.service_enabled("blizzard"));
    }
}
