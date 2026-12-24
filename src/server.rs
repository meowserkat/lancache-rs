//! Starts every enabled part of the cache and runs until shutdown.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::net::{TcpListener, UdpSocket};
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::admin::{Admin, Apply, Live};
use crate::cache::{Cache, now_secs};
use crate::config::Config;
use crate::dns::DnsServer;
use crate::domains::{self, DomainMap};
use crate::history;
use crate::net::{bind_tcp, bind_udp};
use crate::proxy::Proxy;
use crate::session::Sessions;
use crate::sni::SniProxy;
use crate::stats::{HISTORY_MINUTES, Stats, human_bytes};
use crate::store::{Settings, Store};
use crate::upstream::Upstream;

/// Everything the running cache shares.
pub struct App {
    pub cfg: Config,
    pub domains: Arc<DomainMap>,
    pub stats: Arc<Stats>,
    pub cache: Arc<Cache>,
    pub upstream: Upstream,
    store: Store,
    /// `lancache.toml` as written, when settings changed on the admin page are in use. Tried
    /// if the cache can't start with those.
    fallback: Option<Config>,
}

fn new_upstream(cfg: &Config) -> Result<Upstream> {
    Upstream::new(
        &cfg.upstream_dns,
        vec![IpAddr::V4(cfg.cache_ip), cfg.listen_ip()],
    )
}

/// The open ports for DNS, HTTP and HTTPS. They stay open when settings change, unless the
/// listening address itself does.
#[derive(Clone)]
struct Listeners {
    ip: IpAddr,
    dns: Option<(Arc<UdpSocket>, Arc<TcpListener>)>,
    http: Option<Arc<TcpListener>>,
    https: Option<Arc<TcpListener>>,
}

impl Listeners {
    async fn bind(cfg: &Config) -> Result<Self> {
        let ip = cfg.listen_ip();
        let mut out = Self {
            ip,
            dns: None,
            http: None,
            https: None,
        };
        if cfg.dns.enabled {
            let addr = SocketAddr::new(ip, cfg.dns.port);
            let udp = bind_udp(addr, "DNS (udp)").await?;
            let tcp = bind_tcp(addr, "DNS (tcp)").await?;
            out.dns = Some((udp.into(), tcp.into()));
            info!(%addr, "DNS server listening");
        }
        if cfg.http.enabled {
            let addr = SocketAddr::new(ip, cfg.http.port);
            out.http = Some(bind_tcp(addr, "HTTP").await?.into());
            info!(%addr, cache_dir = %cfg.cache_dir.display(), "HTTP cache listening");
        }
        if cfg.https_passthrough.enabled {
            let addr = SocketAddr::new(ip, cfg.https_passthrough.port);
            out.https = Some(bind_tcp(addr, "HTTPS pass-through").await?.into());
            info!(%addr, "HTTPS pass-through listening");
        }
        Ok(out)
    }

    /// Bind again after closing the same ports. DNS lookups still being answered hold the
    /// old socket for a few seconds.
    async fn bind_again(cfg: &Config) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        loop {
            match Self::bind(cfg).await {
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                res => return res,
            }
        }
    }
}

/// The parts that serve clients, for one set of settings.
struct Services {
    cfg: Config,
    cache: Arc<Cache>,
    listeners: Listeners,
    proxy: Option<Arc<Proxy>>,
    tasks: JoinSet<Result<()>>,
}

impl Services {
    fn start(
        cfg: &Config,
        domains: &Arc<DomainMap>,
        stats: &Arc<Stats>,
        cache: Arc<Cache>,
        upstream: Upstream,
        listeners: Listeners,
    ) -> Result<Self> {
        let mut tasks: JoinSet<Result<()>> = JoinSet::new();
        let mut running_proxy = None;
        // The only part that can fail, so it goes first.
        if let Some(listener) = &listeners.http {
            let proxy = Arc::new(Proxy::new(
                cfg.clone(),
                domains.clone(),
                cache.clone(),
                upstream.clone(),
                stats.clone(),
            )?);
            running_proxy = Some(proxy.clone());
            tasks.spawn(proxy.serve(listener.clone()));
        }
        if let Some((udp, tcp)) = &listeners.dns {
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
                domains: domains.clone(),
                answer_ips: cfg.answer_ips(""),
                service_ips: cfg.dns.service_ips.clone(),
                passthru,
                upstream: cfg
                    .upstream_dns
                    .iter()
                    .map(|ip| SocketAddr::new(*ip, 53))
                    .collect(),
                ttl: cfg.dns.ttl,
                stats: stats.clone(),
                cache: Default::default(),
                lan_only: cfg.lan_only,
            });
            tasks.spawn(server.clone().serve_udp(udp.clone()));
            tasks.spawn(server.serve_tcp(tcp.clone()));
        }
        if let Some(listener) = &listeners.https {
            let sni = Arc::new(SniProxy {
                domains: domains.clone(),
                upstream,
                upstream_port: cfg.https_passthrough.upstream_port,
                stats: stats.clone(),
                lan_only: cfg.lan_only,
            });
            tasks.spawn(sni.serve(listener.clone()));
        }
        Ok(Self {
            cfg: cfg.clone(),
            cache,
            listeners,
            proxy: running_proxy,
            tasks,
        })
    }

    /// Stop taking new connections. Downloads in progress run to their end.
    async fn stop(&mut self) {
        if let Some(p) = &self.proxy {
            p.retire();
        }
        self.tasks.shutdown().await;
    }

    /// Switch to `cfg`. On an error the old settings are back in use, except when that fails
    /// too: then the result is `Err` and the cache can't go on.
    async fn change(
        &mut self,
        cfg: &Config,
        domains: &Arc<DomainMap>,
        stats: &Arc<Stats>,
    ) -> Result<std::result::Result<(), String>> {
        let cache = if cfg.cache_dir == self.cfg.cache_dir {
            self.cache.clone()
        } else {
            Arc::new(Cache::new(&cfg.cache_dir, cfg.slice_size()))
        };
        let upstream = match new_upstream(cfg) {
            Ok(u) => u,
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        let start = |listeners| Self::start(cfg, domains, stats, cache, upstream, listeners);

        let old_ip = self.listeners.ip;
        let ready = if cfg.listen_ip() == old_ip {
            Ok(self.listeners.clone())
        } else {
            Listeners::bind(cfg).await
        };
        match ready {
            Ok(listeners) => match start(listeners) {
                Ok(new) => {
                    let mut old = std::mem::replace(self, new);
                    old.stop().await;
                    Ok(Ok(()))
                }
                Err(e) => Ok(Err(format!("{e:#}"))),
            },
            // "Every address" and one address can't have the same port open together, so the
            // old ports have to close first.
            Err(_) if old_ip.is_unspecified() || cfg.listen_ip().is_unspecified() => {
                self.stop().await;
                self.listeners = Listeners {
                    ip: old_ip,
                    dns: None,
                    http: None,
                    https: None,
                };
                match Listeners::bind_again(cfg).await.and_then(start) {
                    Ok(new) => {
                        *self = new;
                        Ok(Ok(()))
                    }
                    Err(e) => {
                        let listeners = Listeners::bind_again(&self.cfg).await?;
                        *self = Self::start(
                            &self.cfg,
                            domains,
                            stats,
                            self.cache.clone(),
                            new_upstream(&self.cfg)?,
                            listeners,
                        )?;
                        Ok(Err(format!("{e:#}")))
                    }
                }
            }
            Err(e) => Ok(Err(format!("{e:#}"))),
        }
    }
}

/// Why a part of the cache stopped by itself.
fn ended(res: std::result::Result<Result<()>, tokio::task::JoinError>) -> Result<()> {
    res?
}

/// Cache size limit and free disk space (lancache's CACHE_DISK_SIZE and MIN_FREE_DISK).
/// The size is tracked as downloads are stored, so the disk is only walked at startup,
/// every 6 hours, or when a limit is reached.
async fn keep_in_size(cache: Arc<Cache>, cfg: Config) {
    let max = cfg.cache_max_size_gb.saturating_mul(1_000_000_000);
    let min_free = cfg.cache_min_free_gb.saturating_mul(1_000_000_000);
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
}

/// Copy the small files that belong with a cache folder: past sessions, the dashboard's
/// history, and the hostname lists used when offline. Downloads stay where they are.
fn bring_along(old: &Path, new: &Path, sessions: &Sessions, stats: &Stats) {
    let copied = sessions
        .move_to(new.join("sessions"))
        .and_then(|_| history::save(new, &stats.minutes(HISTORY_MINUTES)))
        .and_then(|_| {
            let (from, to) = (old.join("cache-domains"), new.join("cache-domains"));
            if to.exists() || !from.exists() {
                return Ok(());
            }
            std::fs::create_dir_all(&to)?;
            for e in std::fs::read_dir(from)?.flatten() {
                std::fs::copy(e.path(), to.join(e.file_name()))?;
            }
            Ok(())
        });
    if let Err(e) = copied {
        warn!("could not copy sessions and hostname lists to the new cache folder: {e}");
    }
}

impl App {
    /// Uses `cfg` as it is. The admin password and settings are kept in memory only.
    pub async fn new(cfg: Config) -> Result<Self> {
        let domains = Arc::new(domains::load(&cfg).await?);
        Self::with_domains(cfg, domains)
    }

    /// Uses a config file and the settings changed on the admin page.
    pub async fn open(config: &Path) -> Result<Self> {
        let (store, file, cfg) = Store::open(config)?;
        let changed = Settings::of(&file) != Settings::of(&cfg);
        let mut app = Self::new(cfg).await?;
        app.store = store;
        app.fallback = changed.then_some(file);
        Ok(app)
    }

    pub fn with_domains(cfg: Config, domains: Arc<DomainMap>) -> Result<Self> {
        let upstream = new_upstream(&cfg)?;
        let cache = Arc::new(Cache::new(&cfg.cache_dir, cfg.slice_size()));
        Ok(Self {
            store: Store::in_memory(&cfg),
            fallback: None,
            cfg,
            domains,
            stats: Arc::new(Stats::default()),
            cache,
            upstream,
        })
    }

    async fn start_services(&self) -> Result<Services> {
        let first = async {
            Services::start(
                &self.cfg,
                &self.domains,
                &self.stats,
                self.cache.clone(),
                self.upstream.clone(),
                Listeners::bind(&self.cfg).await?,
            )
        }
        .await;
        match (first, &self.fallback) {
            (Err(e), Some(file)) => {
                warn!(
                    "can't start with the settings from the admin page, using lancache.toml: {e:#}"
                );
                Services::start(
                    file,
                    &self.domains,
                    &self.stats,
                    Arc::new(Cache::new(&file.cache_dir, file.slice_size())),
                    new_upstream(file)?,
                    Listeners::bind(file).await?,
                )
            }
            (res, _) => res,
        }
    }

    /// Bind every listener, then serve until `shutdown` completes or a listener fails.
    pub async fn run(self, shutdown: impl std::future::Future<Output = ()>) -> Result<()> {
        let mut services = self.start_services().await?;
        let cfg = services.cfg.clone();
        let mut tasks: JoinSet<Result<()>> = JoinSet::new();
        let mut limiter = tokio::spawn(keep_in_size(services.cache.clone(), cfg.clone()));

        // This run of the cache is one session; past sessions are kept in the cache folder.
        let sessions = Arc::new(Sessions::start(
            Some(cfg.cache_dir.join("sessions")),
            now_secs(),
        ));
        let minutes = history::load(&cfg.cache_dir, now_secs());
        if let Err(e) = history::save(&cfg.cache_dir, &minutes) {
            warn!("could not save the dashboard's history: {e}");
        }
        self.stats.restore_minutes(minutes);

        let (apply, mut changes) = tokio::sync::mpsc::channel(1);
        let admin = Arc::new(Admin::new(
            self.stats.clone(),
            sessions.clone(),
            self.domains.clone(),
            self.store,
            Live {
                cfg: cfg.clone(),
                cache: services.cache.clone(),
            },
            apply,
        ));

        // One sample a second for the dashboard's charts and the session record.
        {
            let stats = self.stats.clone();
            let sessions = sessions.clone();
            let admin = admin.clone();
            tasks.spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tick.tick().await;
                    let live = admin.live();
                    stats.set_cache_size(live.cache.stored_bytes());
                    let sample = stats.sample(now_secs());
                    if sessions.record(&sample) {
                        let sessions = sessions.clone();
                        // The newest minute has just begun; the one before it is complete.
                        let done = stats.minutes(2);
                        tokio::task::spawn_blocking(move || {
                            sessions.save();
                            if let [done, _] = done[..]
                                && let Err(e) = history::append(&live.cfg.cache_dir, &done)
                            {
                                warn!("could not save the dashboard's history: {e}");
                            }
                        });
                    }
                }
            });
        }

        if let Some(addr) = cfg.stats_listen() {
            let listener = bind_tcp(addr, "admin page").await?;
            tasks.spawn(admin.clone().serve(listener));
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
        tokio::pin!(shutdown);
        let result = loop {
            tokio::select! {
                _ = &mut shutdown => {
                    info!("shutting down");
                    break Ok(());
                }
                Some(res) = services.tasks.join_next() => break ended(res),
                Some(res) = tasks.join_next() => break ended(res),
                Some(Apply { cfg: new, done }) = changes.recv() => {
                    let old_dir = services.cfg.cache_dir.clone();
                    let res = match services.change(&new, &self.domains, &self.stats).await {
                        Ok(res) => res,
                        Err(e) => break Err(e.context("going back to the old settings")),
                    };
                    if res.is_ok() {
                        info!("now using the settings from the admin page");
                        if new.cache_dir != old_dir {
                            limiter.abort();
                            limiter = tokio::spawn(keep_in_size(services.cache.clone(), new.clone()));
                            let (sessions, stats) = (sessions.clone(), self.stats.clone());
                            let new_dir = new.cache_dir.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                bring_along(&old_dir, &new_dir, &sessions, &stats)
                            })
                            .await;
                        }
                        admin.set_live(Live { cfg: new, cache: services.cache.clone() });
                    }
                    let _ = done.send(res);
                }
            }
        };
        limiter.abort();
        sessions.finish(now_secs());
        if let Some(open) = self.stats.minutes(1).last() {
            let _ = history::append(&admin.live().cfg.cache_dir, open);
        }
        result
    }
}
