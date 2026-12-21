//! Starts every enabled part of the cache and runs until shutdown.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use anyhow::Result;
use tokio::task::JoinSet;
use tracing::info;

use crate::config::Config;
use crate::dns::DnsServer;
use crate::domains::{self, DomainMap};
use crate::net::{bind_tcp, bind_udp};
use crate::stats::Stats;

/// Everything the running cache shares.
pub struct App {
    pub cfg: Config,
    pub domains: Arc<DomainMap>,
    pub stats: Arc<Stats>,
}

impl App {
    pub async fn new(cfg: Config) -> Result<Self> {
        let domains = Arc::new(domains::load(&cfg).await?);
        Ok(Self::with_domains(cfg, domains))
    }

    pub fn with_domains(cfg: Config, domains: Arc<DomainMap>) -> Self {
        Self {
            cfg,
            domains,
            stats: Arc::new(Stats::default()),
        }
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
