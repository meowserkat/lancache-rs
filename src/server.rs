//! Starts every enabled part of the cache and runs until shutdown.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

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
use crate::stats::Stats;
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
            let server = Arc::new(DnsServer {
                domains: self.domains.clone(),
                cache_ip: cfg.cache_ip,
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

/// True if `ip` is an address clients reach the cache itself on.
pub fn is_cache_address(cfg: &Config, ip: IpAddr) -> bool {
    ip == IpAddr::V4(cfg.cache_ip) || ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
}
