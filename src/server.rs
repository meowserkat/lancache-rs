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
use tokio::task::JoinSet;
use tracing::info;

use crate::cache::Cache;
use crate::config::Config;
use crate::dns::DnsServer;
use crate::domains::{self, DomainMap};
use crate::net::{bind_tcp, bind_udp};
use crate::proxy::Proxy;
use crate::sni::SniProxy;
use crate::stats::{Stats, human_bytes};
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
            });
            tasks.spawn(sni.serve(listener));
            info!(%addr, "HTTPS pass-through listening");
        }

        // Cache size limit: check at startup and every 10 minutes.
        {
            let cache = self.cache.clone();
            let stats = self.stats.clone();
            let max = cfg.cache_max_size_gb.saturating_mul(1_000_000_000);
            let min_free = cfg.cache_min_free_gb.saturating_mul(1_000_000_000);
            tasks.spawn(async move {
                // Check every minute so a filling disk is caught quickly.
                let mut tick = tokio::time::interval(Duration::from_secs(60));
                loop {
                    tick.tick().await;
                    let (size, removed) = cache.evict(max, min_free).await;
                    stats.set_cache_size(size);
                    if removed > 0 {
                        info!(removed, size = %human_bytes(size), "cache over its size limit or disk nearly full; removed least recently used downloads");
                    }
                }
            });
        }

        if let Some(addr) = cfg.stats_listen() {
            let listener = bind_tcp(addr, "admin page").await?;
            tasks.spawn(serve_stats(listener, self.stats.clone()));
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
                Ok(())
            }
            Some(res) = tasks.join_next() => {
                res??;
                Ok(())
            }
        }
    }
}

const DASHBOARD: &str = include_str!("dashboard.html");

/// Admin web page: the dashboard at `/`, the JSON stats at `/api/stats`.
async fn serve_stats(listener: TcpListener, stats: Arc<Stats>) -> Result<()> {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let stats = stats.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let (status, ctype, body) = match req.uri().path() {
                    "/" | "/index.html" => (
                        200,
                        "text/html; charset=utf-8",
                        Bytes::from_static(DASHBOARD.as_bytes()),
                    ),
                    "/api/stats" => (
                        200,
                        "application/json",
                        Bytes::from(
                            serde_json::to_vec_pretty(&stats.snapshot()).unwrap_or_default(),
                        ),
                    ),
                    _ => (404, "text/plain", Bytes::from_static(b"not found\n")),
                };
                async move {
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .header("content-type", ctype)
                            .header("cache-control", "no-store")
                            .body(Full::new(body))
                            .unwrap(),
                    )
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}
