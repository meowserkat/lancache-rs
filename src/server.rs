//! Starts every enabled part of the cache and runs until shutdown.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use anyhow::Result;
use serde::Serialize;
use tokio::task::JoinSet;
use tracing::info;

use crate::cache::Cache;
use crate::cache::now_secs;
use crate::config::Config;
use crate::dns::DnsServer;
use crate::domains::{self, DomainMap};
use crate::net::{bind_tcp, bind_udp};
use crate::proxy::Proxy;
use crate::session::Sessions;
use crate::sni::SniProxy;
use crate::stats::{HISTORY_SECS, Stats, human_bytes};
use crate::upstream::Upstream;

/// Everything the running cache shares.
pub struct App {
    pub cfg: Config,
    pub domains: Arc<DomainMap>,
    pub stats: Arc<Stats>,
    pub cache: Arc<Cache>,
    pub upstream: Upstream,
}

impl App {
    pub async fn new(cfg: Config) -> Result<Self> {
        let domains = Arc::new(domains::load(&cfg).await?);
        Self::with_domains(cfg, domains)
    }

    pub fn with_domains(cfg: Config, domains: Arc<DomainMap>) -> Result<Self> {
        let own_ips = vec![IpAddr::V4(cfg.cache_ip), cfg.listen_ip()];
        let upstream = Upstream::new(&cfg.upstream_dns, own_ips)?;
        let cache = Arc::new(Cache::new(&cfg.cache_dir, cfg.slice_size()));
        Ok(Self {
            cfg,
            domains,
            stats: Arc::new(Stats::default()),
            cache,
            upstream,
        })
    }

    /// Bind every listener, then serve until `shutdown` completes or a listener fails.
    pub async fn run(self, shutdown: impl std::future::Future<Output = ()>) -> Result<()> {
        let cfg = &self.cfg;
        let ip = cfg.listen_ip();
        let mut tasks: JoinSet<Result<()>> = JoinSet::new();

        if cfg.dns.enabled {
            let addr = SocketAddr::new(ip, cfg.dns.port);
            let udp = bind_udp(addr, "DNS (udp)").await?;
            let tcp = bind_tcp(addr, "DNS (tcp)").await?;
            let mut passthru: Vec<IpAddr> = vec![IpAddr::V4(cfg.cache_ip)];
            passthru.extend(cfg.answer_ips("").into_iter().map(IpAddr::V4));
            passthru.extend(
                cfg.dns
                    .service_ips
                    .values()
                    .flatten()
                    .map(|ip| IpAddr::V4(*ip)),
            );
            passthru.extend(cfg.dns.passthru_ips.iter().copied());
            let server = Arc::new(DnsServer {
                domains: self.domains.clone(),
                answer_ips: cfg.answer_ips(""),
                service_ips: cfg.dns.service_ips.clone(),
                passthru,
                upstream: cfg
                    .upstream_dns
                    .iter()
                    .map(|ip| SocketAddr::new(*ip, 53))
                    .collect(),
                ttl: cfg.dns.ttl,
                stats: self.stats.clone(),
                cache: Default::default(),
                lan_only: cfg.lan_only,
            });
            tasks.spawn(server.clone().serve_udp(udp));
            tasks.spawn(server.serve_tcp(tcp));
            info!(%addr, "DNS server listening");
        }

        if cfg.http.enabled {
            let addr = SocketAddr::new(ip, cfg.http.port);
            let listener = bind_tcp(addr, "HTTP").await?;
            let proxy = Arc::new(Proxy::new(
                cfg.clone(),
                self.domains.clone(),
                self.cache.clone(),
                self.upstream.clone(),
                self.stats.clone(),
            )?);
            tasks.spawn(proxy.serve(listener));
            info!(%addr, cache_dir = %cfg.cache_dir.display(), "HTTP cache listening");
        }

        if cfg.https_passthrough.enabled {
            let addr = SocketAddr::new(ip, cfg.https_passthrough.port);
            let listener = bind_tcp(addr, "HTTPS pass-through").await?;
            let sni = Arc::new(SniProxy {
                domains: self.domains.clone(),
                upstream: self.upstream.clone(),
                upstream_port: cfg.https_passthrough.upstream_port,
                stats: self.stats.clone(),
                lan_only: cfg.lan_only,
            });
            tasks.spawn(sni.serve(listener));
            info!(%addr, "HTTPS pass-through listening");
        }

        // Cache size limit and free disk space (lancache's CACHE_DISK_SIZE and MIN_FREE_DISK).
        // The size is tracked as downloads are stored, so the disk is only walked at startup,
        // every 6 hours, or when a limit is reached.
        {
            let cache = self.cache.clone();
            let max = cfg.cache_max_size_gb.saturating_mul(1_000_000_000);
            let min_free = cfg.cache_min_free_gb.saturating_mul(1_000_000_000);
            tasks.spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(60));
                let mut minutes = 0u64;
                loop {
                    tick.tick().await;
                    let full_scan = minutes.is_multiple_of(360);
                    minutes += 1;
                    let (size, removed) = cache.evict(max, min_free, full_scan).await;
                    if removed > 0 {
                        info!(removed, size = %human_bytes(size), "cache over its size limit or disk nearly full; removed least recently used downloads");
                    }
                }
            });
        }

        // This run of the cache is one session; past sessions are kept in the cache folder.
        let sessions = Arc::new(Sessions::start(
            Some(cfg.cache_dir.join("sessions")),
            now_secs(),
        ));

        // One sample a second for the dashboard's charts and the session record.
        {
            let stats = self.stats.clone();
            let cache = self.cache.clone();
            let sessions = sessions.clone();
            tasks.spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tick.tick().await;
                    stats.set_cache_size(cache.stored_bytes());
                    let sample = stats.sample(now_secs());
                    if sessions.record(&sample) {
                        let sessions = sessions.clone();
                        tokio::task::spawn_blocking(move || sessions.save());
                    }
                }
            });
        }

        if let Some(addr) = cfg.stats_listen() {
            let listener = bind_tcp(addr, "admin page").await?;
            let info = Arc::new(AdminInfo {
                stats: self.stats.clone(),
                cfg: cfg.clone(),
                services: self.domains.services(),
                hostnames: self.domains.len(),
                hostname: crate::proxy::processed_by().to_string(),
                sessions: sessions.clone(),
            });
            tasks.spawn(serve_stats(listener, info));
            info!("admin page at http://{addr}/");
        }

        if cfg.stats.log_interval_secs > 0 {
            let stats = self.stats.clone();
            let every = Duration::from_secs(cfg.stats.log_interval_secs);
            tasks.spawn(async move {
                let mut tick = tokio::time::interval(every);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let s = stats.snapshot();
                    info!(
                        "stats: served {} from cache, {} from internet ({:.0}% hit), cache size {}, {} DNS answers to cache",
                        human_bytes(s.hit_bytes),
                        human_bytes(s.miss_bytes),
                        s.hit_ratio * 100.0,
                        human_bytes(s.cache_size_bytes),
                        s.dns_cached_answers
                    );
                }
            });
        }

        info!(
            "lancache {} ready: cache IP {}",
            env!("CARGO_PKG_VERSION"),
            cfg.cache_ip
        );
        tokio::select! {
            _ = shutdown => {
                info!("shutting down");
                sessions.finish(now_secs());
                Ok(())
            }
            Some(res) = tasks.join_next() => {
                sessions.finish(now_secs());
                res??;
                Ok(())
            }
        }
    }
}

const DASHBOARD: &str = include_str!("dashboard.html");

/// What the admin page shows besides the counters.
struct AdminInfo {
    stats: Arc<Stats>,
    cfg: Config,
    services: Vec<String>,
    hostnames: usize,
    hostname: String,
    sessions: Arc<Sessions>,
}

#[derive(Serialize)]
struct SystemInfo<'a> {
    version: &'static str,
    hostname: &'a str,
    os: &'static str,
    cache_ip: String,
    listen_ip: String,
    upstream_dns: Vec<String>,
    cache_dir: String,
    cache_size_bytes: u64,
    cache_max_bytes: u64,
    cache_min_free_bytes: u64,
    disk_free_bytes: Option<u64>,
    slice_size_bytes: u64,
    services: &'a [String],
    hostnames: usize,
    dns: bool,
    http: bool,
    https_passthrough: bool,
}

impl AdminInfo {
    fn system(&self) -> SystemInfo<'_> {
        let c = &self.cfg;
        SystemInfo {
            version: env!("CARGO_PKG_VERSION"),
            hostname: &self.hostname,
            os: std::env::consts::OS,
            cache_ip: c.cache_ip.to_string(),
            listen_ip: c.listen_ip().to_string(),
            upstream_dns: c.upstream_dns.iter().map(|i| i.to_string()).collect(),
            cache_dir: c.cache_dir.display().to_string(),
            cache_size_bytes: self.stats.cache_size(),
            cache_max_bytes: c.cache_max_size_gb.saturating_mul(1_000_000_000),
            cache_min_free_bytes: c.cache_min_free_gb.saturating_mul(1_000_000_000),
            disk_free_bytes: fs4::available_space(&c.cache_dir).ok(),
            slice_size_bytes: c.slice_size(),
            services: &self.services,
            hostnames: self.hostnames,
            dns: c.dns.enabled,
            http: c.http.enabled,
            https_passthrough: c.https_passthrough.enabled,
        }
    }

    fn route(&self, path: &str, query: &str) -> (u16, &'static str, Bytes) {
        let json = |v: Vec<u8>| (200, "application/json", Bytes::from(v));
        match path {
            "/" | "/index.html" => (
                200,
                "text/html; charset=utf-8",
                Bytes::from_static(DASHBOARD.as_bytes()),
            ),
            "/api/stats" => {
                json(serde_json::to_vec_pretty(&self.stats.snapshot()).unwrap_or_default())
            }
            "/api/series" => {
                let secs = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("seconds="))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(300usize)
                    .min(HISTORY_SECS);
                json(serde_json::to_vec(&self.stats.series(secs)).unwrap_or_default())
            }
            "/api/requests" => {
                json(serde_json::to_vec(&self.stats.recent_requests()).unwrap_or_default())
            }
            "/api/sessions" => json(serde_json::to_vec(&self.sessions.list()).unwrap_or_default()),
            p if p.starts_with("/api/sessions/") => match self.sessions.get(&p[14..]) {
                Some(s) => json(serde_json::to_vec(&s).unwrap_or_default()),
                None => (404, "text/plain", Bytes::from_static(b"no such session\n")),
            },
            "/api/system" => json(serde_json::to_vec_pretty(&self.system()).unwrap_or_default()),
            _ => (404, "text/plain", Bytes::from_static(b"not found\n")),
        }
    }
}

/// The admin page answers only when opened by IP address, `localhost` or this machine's
/// name. A web page using DNS rebinding would arrive with its own hostname instead.
fn admin_host_ok(host: &str, hostname: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    let name = name.trim_end_matches('.');
    name.parse::<IpAddr>().is_ok()
        || name.eq_ignore_ascii_case("localhost")
        || name.eq_ignore_ascii_case(hostname)
        || name
            .split('.')
            .next()
            .is_some_and(|first| first.eq_ignore_ascii_case(hostname) && name.ends_with(".local"))
}

/// Admin web page: the dashboard at `/` and its JSON under `/api/`.
async fn serve_stats(listener: TcpListener, info: Arc<AdminInfo>) -> Result<()> {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let info = info.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let host = req
                    .headers()
                    .get(http::header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let (status, ctype, body) = if !admin_host_ok(host, &info.hostname) {
                    // A web page can't use DNS rebinding to read the admin page.
                    (
                        421,
                        "text/plain",
                        Bytes::from_static(b"open the admin page by IP address or localhost\n"),
                    )
                } else if req.method() != http::Method::GET && req.method() != http::Method::HEAD {
                    (405, "text/plain", Bytes::from_static(b"read only\n"))
                } else {
                    info.route(req.uri().path(), req.uri().query().unwrap_or(""))
                };
                async move {
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .header("content-type", ctype)
                            .header("cache-control", "no-store")
                            .header("x-content-type-options", "nosniff")
                            .header("x-frame-options", "DENY")
                            .header("referrer-policy", "no-referrer")
                            .header(
                                "content-security-policy",
                                "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src data:; frame-ancestors 'none'",
                            )
                            .body(Full::new(body))
                            .unwrap(),
                    )
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::admin_host_ok;

    #[test]
    fn admin_hosts() {
        for h in [
            "127.0.0.1:9581",
            "localhost:9581",
            "192.168.1.5:9581",
            "[::1]:9581",
            "CACHE-PC:9581",
            "cache-pc.local",
        ] {
            assert!(admin_host_ok(h, "cache-pc"), "{h}");
        }
        for h in ["evil.example:9581", "", "cache-pc.evil.example"] {
            assert!(!admin_host_ok(h, "cache-pc"), "{h}");
        }
    }
}
