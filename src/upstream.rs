//! Finding the real CDN servers, using the configured upstream DNS (never the cache's own).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{LookupIpStrategy, NameServerConfig, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;

#[derive(Clone)]
pub struct Upstream {
    resolver: Arc<TokioResolver>,
    /// Fixed answers, used by tests to point hostnames at local fake servers.
    overrides: Arc<HashMap<String, IpAddr>>,
    /// Addresses that are the cache itself; resolving to one of these would loop.
    own_ips: Arc<Vec<IpAddr>>,
    /// Rotates the order of returned addresses so retries reach other servers.
    turn: Arc<std::sync::atomic::AtomicUsize>,
}

impl Upstream {
    pub fn new(servers: &[IpAddr], own_ips: Vec<IpAddr>) -> Result<Self> {
        let ns = servers
            .iter()
            .map(|ip| NameServerConfig::udp_and_tcp(*ip))
            .collect();
        let mut builder = TokioResolver::builder_with_config(
            ResolverConfig::from_name_servers(ns),
            TokioRuntimeProvider::default(),
        );
        // lancache: `resolver UPSTREAM_DNS ipv6=off`.
        builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4Only;
        Ok(Self {
            resolver: Arc::new(builder.build()?),
            overrides: Arc::new(HashMap::new()),
            own_ips: Arc::new(own_ips),
            turn: Arc::default(),
        })
    }

    /// Add fixed answers (for tests).
    pub fn with_overrides(mut self, overrides: HashMap<String, IpAddr>) -> Self {
        self.overrides = Arc::new(overrides);
        self
    }

    pub async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some(ip) = self.overrides.get(&host) {
            return Ok(vec![*ip]);
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        let lookup = self
            .resolver
            .lookup_ip(format!("{host}."))
            .await
            .map_err(|e| anyhow!("looking up {host}: {e}"))?;
        let ips: Vec<IpAddr> = lookup.iter().collect();
        if ips.is_empty() {
            bail!("no addresses for {host}");
        }
        if ips.iter().any(|ip| self.own_ips.contains(ip)) {
            bail!(
                "{host} resolves to this cache; upstream_dns must be a real DNS server, \
                 not the cache or a router that forwards to it"
            );
        }
        Ok(ips)
    }
}

impl reqwest::dns::Resolve for Upstream {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let this = self.clone();
        Box::pin(async move {
            let mut ips = this.lookup(name.as_str()).await?;
            if ips.len() > 1 {
                let n = this.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % ips.len();
                ips.rotate_left(n);
            }
            let addrs: reqwest::dns::Addrs =
                Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}
