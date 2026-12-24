//! The admin page: the dashboard, its JSON under `/api/`, the admin login and the settings.
//!
//! Anyone who can open the page sees traffic figures. Which PC downloaded what (client
//! addresses, hostnames and URLs) and the settings are only sent to a logged-in admin.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::cache::Cache;
use crate::config::Config;
use crate::domains::DomainMap;
use crate::proxy::PROCESSED_BY;
use crate::session::Sessions;
use crate::stats::{HISTORY_MINUTES, HISTORY_SECS, ServiceStats, Stats};
use crate::store::{PasswordHash, Settings, Store};

const DASHBOARD: &str = include_str!("dashboard.html");
const COOKIE: &str = "lancache_admin";
/// A login ends after this long without a request. An open dashboard keeps it alive.
const LOGIN_IDLE: Duration = Duration::from_secs(12 * 3600);
const MAX_LOGINS: usize = 50;
/// Wrong passwords allowed per address before it has to wait.
const FREE_TRIES: u32 = 5;
const MAX_BODY: usize = 64 * 1024;

/// The settings in use.
#[derive(Clone)]
pub struct Live {
    pub cfg: Config,
    pub cache: Arc<Cache>,
}

/// Asks the running cache to switch to other settings.
pub struct Apply {
    pub cfg: Config,
    pub done: oneshot::Sender<std::result::Result<(), String>>,
}

struct Login {
    last_used: Instant,
    /// The password it was made with. Changing the password ends it.
    password: PasswordHash,
}

struct Tries {
    failed: u32,
    /// No more tries until then.
    wait: Instant,
}

/// What the admin page shows and changes.
pub struct Admin {
    stats: Arc<Stats>,
    sessions: Arc<Sessions>,
    domains: Arc<DomainMap>,
    services: Vec<String>,
    hostname: String,
    store: Store,
    live: RwLock<Live>,
    apply: mpsc::Sender<Apply>,
    /// By the SHA-256 of the login's cookie.
    logins: Mutex<HashMap<[u8; 32], Login>>,
    tries: Mutex<HashMap<IpAddr, Tries>>,
    /// Passwords are checked one at a time, so guessing can't slow down the cache.
    hashing: tokio::sync::Mutex<()>,
    /// One change of settings at a time.
    saving: tokio::sync::Mutex<()>,
}

/// A finished request as shown to everyone.
#[derive(Serialize)]
struct PublicRequest<'a> {
    t: u64,
    service: &'a str,
    method: &'a str,
    status: u16,
    cache: &'a str,
    bytes: u64,
    ms: u64,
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

#[derive(Deserialize)]
struct PasswordForm {
    password: String,
}

#[derive(Deserialize)]
struct SettingsForm {
    cache_dir: String,
    upstream_dns: Vec<String>,
    cache_ip: String,
    /// Empty: the same as `cache_ip`.
    listen_ip: String,
}

fn parse_ip<T: std::str::FromStr>(s: &str) -> std::result::Result<T, String> {
    s.trim()
        .parse()
        .map_err(|_| format!("\"{}\" is not an IP address", s.trim()))
}

impl SettingsForm {
    fn parse(&self) -> std::result::Result<Settings, String> {
        let dir = self.cache_dir.trim();
        if dir.is_empty() || dir.contains(|c: char| c.is_control()) {
            return Err("enter a cache folder".into());
        }
        Ok(Settings {
            cache_dir: dir.into(),
            upstream_dns: self
                .upstream_dns
                .iter()
                .filter(|s| !s.trim().is_empty())
                .map(|s| parse_ip(s))
                .collect::<std::result::Result<_, _>>()?,
            cache_ip: parse_ip(&self.cache_ip)?,
            listen_ip: match self.listen_ip.trim() {
                "" => None,
                ip => Some(parse_ip(ip)?),
            },
        })
    }
}

/// This machine's private IPv4 addresses, for picking the cache's address.
fn local_ips() -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .map(|i| i.ip())
        .filter(|ip| matches!(ip, IpAddr::V4(v4) if v4.is_private()))
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// Check that a folder can hold the cache, creating it if needed.
fn check_cache_dir(dir: &std::path::Path) -> std::result::Result<(), String> {
    if !dir.is_absolute() {
        let example = if cfg!(windows) {
            "D:\\lancache"
        } else {
            "/mnt/games/lancache"
        };
        return Err(format!(
            "the cache folder must be a full path, like {example}"
        ));
    }
    let probe = dir.join(format!(".lancache-test-{}", std::process::id()));
    let res = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&probe, b"test"))
        .and_then(|_| std::fs::remove_file(&probe));
    res.map_err(|e| {
        let hint = if cfg!(unix) {
            format!(
                ". The service may only write to folders it was given. On the cache machine, \
                 run: sudo lancache allow-folder {}",
                dir.display()
            )
        } else {
            String::new()
        };
        format!("can't write to {}: {e}{hint}", dir.display())
    })
}

/// Whether a DNS server answers at all, asked for the root's name servers.
async fn dns_answers(server: IpAddr) -> bool {
    let bind = if server.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let ask = async {
        let sock = tokio::net::UdpSocket::bind(bind).await.ok()?;
        sock.connect((server, 53)).await.ok()?;
        let query = [0x4c, 0x43, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1];
        sock.send(&query).await.ok()?;
        let mut buf = [0u8; 2048];
        let n = sock.recv(&mut buf).await.ok()?;
        (n >= 12 && buf[..2] == query[..2]).then_some(())
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), ask).await,
        Ok(Some(()))
    )
}

/// Reply to a request: status, content type, body, and a cookie to set.
struct Reply {
    status: StatusCode,
    ctype: &'static str,
    body: Bytes,
    cookie: Option<String>,
}

impl Reply {
    fn json(value: &impl Serialize) -> Self {
        Self {
            status: StatusCode::OK,
            ctype: "application/json",
            body: serde_json::to_vec(value).unwrap_or_default().into(),
            cookie: None,
        }
    }

    /// For the endpoints people open by hand.
    fn pretty(value: &impl Serialize) -> Self {
        Self {
            body: serde_json::to_vec_pretty(value).unwrap_or_default().into(),
            ..Self::json(&())
        }
    }

    fn text(status: StatusCode, text: &'static str) -> Self {
        Self {
            status,
            ctype: "text/plain",
            body: Bytes::from_static(text.as_bytes()),
            cookie: None,
        }
    }

    fn error(status: StatusCode, message: impl std::fmt::Display) -> Self {
        Self {
            status,
            ..Self::json(&json!({ "error": message.to_string() }))
        }
    }

    fn not_found() -> Self {
        Self::text(StatusCode::NOT_FOUND, "not found\n")
    }

    fn need_login() -> Self {
        Self::error(StatusCode::UNAUTHORIZED, "log in as admin first")
    }

    /// The admin file can't be read or written.
    fn broken(e: anyhow::Error) -> Self {
        warn!("admin page: {e:#}");
        Self::error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

fn token(headers: &HeaderMap) -> Option<[u8; 32]> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| Sha256::digest(v.as_bytes()).into())
}

fn param(query: &str, name: &str) -> Option<usize> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .and_then(|(_, v)| v.parse().ok())
}

impl Admin {
    pub fn new(
        stats: Arc<Stats>,
        sessions: Arc<Sessions>,
        domains: Arc<DomainMap>,
        store: Store,
        live: Live,
        apply: mpsc::Sender<Apply>,
    ) -> Self {
        Self {
            services: domains.services(),
            stats,
            sessions,
            domains,
            hostname: crate::proxy::processed_by().to_string(),
            store,
            live: RwLock::new(live),
            apply,
            logins: Mutex::default(),
            tries: Mutex::default(),
            hashing: tokio::sync::Mutex::default(),
            saving: tokio::sync::Mutex::default(),
        }
    }

    pub fn live(&self) -> Live {
        self.live.read().unwrap().clone()
    }

    pub fn set_live(&self, live: Live) {
        *self.live.write().unwrap() = live;
    }

    /// For a download from a hostname that isn't on the lists, the "service" is the hostname,
    /// so it is only shown to an admin.
    fn public_service<'a>(&'a self, name: &str) -> &'a str {
        match self.services.iter().find(|s| *s == name) {
            Some(s) => s,
            None if name == "steam" => "steam",
            None => "other",
        }
    }

    fn system(&self) -> SystemInfo<'_> {
        let c = self.live().cfg;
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
            hostnames: self.domains.len(),
            dns: c.dns.enabled,
            http: c.http.enabled,
            https_passthrough: c.https_passthrough.enabled,
        }
    }

    fn logged_in(&self, headers: &HeaderMap) -> bool {
        let Some(token) = token(headers) else {
            return false;
        };
        let mut logins = self.logins.lock().unwrap();
        logins.retain(|_, l| l.last_used.elapsed() < LOGIN_IDLE);
        let Some(login) = logins.get_mut(&token) else {
            return false;
        };
        // Read every time, so `lancache set-password` works at once.
        if self.store.password().ok().flatten().as_ref() != Some(&login.password) {
            logins.remove(&token);
            return false;
        }
        login.last_used = Instant::now();
        true
    }

    /// Start a login and return its cookie.
    fn start_login(&self, password: PasswordHash) -> String {
        let mut raw = [0u8; 32];
        rand::fill(&mut raw);
        let value = hex::encode(raw);
        let mut logins = self.logins.lock().unwrap();
        if logins.len() >= MAX_LOGINS
            && let Some(oldest) = logins
                .iter()
                .min_by_key(|(_, l)| l.last_used)
                .map(|(k, _)| *k)
        {
            logins.remove(&oldest);
        }
        logins.insert(
            Sha256::digest(value.as_bytes()).into(),
            Login {
                last_used: Instant::now(),
                password,
            },
        );
        format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict")
    }

    /// Seconds this address still has to wait before it may try a password.
    fn must_wait(&self, ip: IpAddr) -> Option<u64> {
        let tries = self.tries.lock().unwrap();
        let left = tries
            .get(&ip)?
            .wait
            .checked_duration_since(Instant::now())?;
        Some(left.as_secs() + 1)
    }

    fn count_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut tries = self.tries.lock().unwrap();
        // Forget addresses that have been quiet for an hour.
        tries.retain(|_, t| now.saturating_duration_since(t.wait) < Duration::from_secs(3600));
        let t = tries.entry(ip).or_insert(Tries {
            failed: 0,
            wait: now,
        });
        t.failed += 1;
        let secs = match t.failed.checked_sub(FREE_TRIES) {
            None => 0,
            // 30 seconds, then twice as long each time, up to 16 minutes.
            Some(n) => 30 << n.min(5),
        };
        t.wait = now + Duration::from_secs(secs);
        warn!(%ip, failed = t.failed, "admin page: wrong password");
    }

    async fn login(&self, peer: IpAddr, password: String) -> Reply {
        // The wait is checked again for tries that were queued behind others.
        let wait = |secs| {
            Reply::error(
                StatusCode::TOO_MANY_REQUESTS,
                format!("too many wrong passwords, try again in {secs} seconds"),
            )
        };
        if let Some(secs) = self.must_wait(peer) {
            return wait(secs);
        }
        let _one = self.hashing.lock().await;
        if let Some(secs) = self.must_wait(peer) {
            return wait(secs);
        }
        let saved = match self.store.password() {
            Ok(Some(p)) => p,
            Ok(None) => return Reply::error(StatusCode::CONFLICT, "no admin password is set yet"),
            Err(e) => return Reply::broken(e),
        };
        let check = saved.clone();
        let ok = tokio::task::spawn_blocking(move || check.matches(&password)).await;
        if !ok.unwrap_or(false) {
            self.count_failure(peer);
            tokio::time::sleep(Duration::from_millis(200)).await;
            return Reply::error(StatusCode::FORBIDDEN, "wrong password");
        }
        self.tries.lock().unwrap().remove(&peer);
        info!(%peer, "admin logged in");
        Reply {
            cookie: Some(self.start_login(saved)),
            ..Reply::json(&json!({}))
        }
    }

    /// Set the first password. Only from the cache machine itself, so that nobody else on the
    /// network can be faster than its owner.
    async fn create_password(&self, peer: IpAddr, password: String) -> Reply {
        if !peer.is_loopback() {
            return Reply::error(
                StatusCode::FORBIDDEN,
                "set the first admin password on the cache machine itself",
            );
        }
        let _one = self.hashing.lock().await;
        match self.store.password() {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Reply::error(StatusCode::CONFLICT, "an admin password is already set");
            }
            Err(e) => return Reply::broken(e),
        }
        let hash = match tokio::task::spawn_blocking(move || PasswordHash::new(&password)).await {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => return Reply::error(StatusCode::BAD_REQUEST, e),
            Err(e) => return Reply::broken(e.into()),
        };
        if let Err(e) = self.store.set_password(hash.clone()) {
            return Reply::broken(e);
        }
        info!("admin password set");
        Reply {
            cookie: Some(self.start_login(hash)),
            ..Reply::json(&json!({}))
        }
    }

    fn status(&self, peer: IpAddr, admin: bool) -> Reply {
        match self.store.password() {
            Ok(p) => Reply::json(&json!({
                "logged_in": admin,
                "password_set": p.is_some(),
                "can_set_password": p.is_none() && peer.is_loopback(),
            })),
            Err(e) => Reply::broken(e),
        }
    }

    fn settings(&self) -> Reply {
        Reply::json(&json!({
            "current": Settings::of(&self.live().cfg),
            "file": self.store.file_settings(),
            "local_ips": local_ips(),
        }))
    }

    async fn switch_to(&self, cfg: Config) -> std::result::Result<(), String> {
        let (done, result) = oneshot::channel();
        let stopped = || "the cache is shutting down".to_string();
        self.apply
            .send(Apply { cfg, done })
            .await
            .map_err(|_| stopped())?;
        result.await.map_err(|_| stopped())?
    }

    /// Check new settings, switch to them, and keep them if that worked. Returns warnings.
    async fn save_settings(
        &self,
        form: SettingsForm,
    ) -> std::result::Result<Vec<String>, (StatusCode, String)> {
        let _one = self.saving.lock().await;
        let bad = |e: String| (StatusCode::BAD_REQUEST, e);
        let new = form.parse().map_err(bad)?;
        let old = self.live().cfg;
        let cfg = new.on(&old);
        cfg.validate().map_err(|e| bad(format!("{e:#}")))?;
        let listen = cfg.listen_ip();
        if new.upstream_dns.len() > 8 {
            return Err(bad("use at most 8 upstream DNS servers".into()));
        }
        let ips = tokio::task::spawn_blocking(local_ips)
            .await
            .unwrap_or_default();
        for ip in &new.upstream_dns {
            if ip.is_unspecified()
                || ip.is_multicast()
                || *ip == listen
                || (listen.is_unspecified() && (ip.is_loopback() || ips.contains(ip)))
            {
                return Err(bad(format!(
                    "{ip} can't be an upstream DNS server: lookups would come back to the cache"
                )));
            }
        }
        if new.cache_dir != old.cache_dir {
            let dir = new.cache_dir.clone();
            tokio::task::spawn_blocking(move || check_cache_dir(&dir))
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(bad)?;
        }

        let mut warnings = Vec::new();
        let answers = new.upstream_dns.iter().map(|ip| dns_answers(*ip));
        let answers = futures_util::future::join_all(answers).await;
        for (ip, ok) in new.upstream_dns.iter().zip(answers) {
            if !ok {
                warnings.push(format!("The DNS server {ip} did not answer a test lookup."));
            }
        }
        if !ips.is_empty() && !ips.contains(&IpAddr::V4(new.cache_ip)) {
            warnings.push(format!(
                "{} is not an address of this machine, so PCs may not reach the cache.",
                new.cache_ip
            ));
        }

        if Settings::of(&old) != new {
            self.switch_to(cfg).await.map_err(bad)?;
        }
        if let Err(e) = self.store.save_settings(&new) {
            let _ = self.switch_to(old).await;
            warn!("could not save settings: {e:#}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not save the settings, so nothing was changed: {e:#}"),
            ));
        }
        Ok(warnings)
    }

    fn get(&self, path: &str, query: &str, peer: IpAddr, headers: &HeaderMap) -> Reply {
        let admin = || self.logged_in(headers);
        match path {
            "/" | "/index.html" => Reply {
                ctype: "text/html; charset=utf-8",
                ..Reply::text(StatusCode::OK, DASHBOARD)
            },
            "/api/stats" => {
                let mut s = self.stats.snapshot();
                if !admin() {
                    let mut shown: BTreeMap<String, ServiceStats> = BTreeMap::new();
                    for (name, v) in std::mem::take(&mut s.services) {
                        let e = shown
                            .entry(self.public_service(&name).to_string())
                            .or_default();
                        e.hit_bytes += v.hit_bytes;
                        e.miss_bytes += v.miss_bytes;
                        e.requests += v.requests;
                    }
                    s.services = shown;
                }
                Reply::pretty(&s)
            }
            // Per second for up to an hour, or with step=60 per minute for up to a week.
            "/api/series" => {
                let secs = param(query, "seconds").unwrap_or(300);
                if param(query, "step") == Some(60) {
                    let count = secs.div_ceil(60).min(HISTORY_MINUTES);
                    Reply::json(&self.stats.minutes(count))
                } else {
                    Reply::json(&self.stats.series(secs.min(HISTORY_SECS)))
                }
            }
            "/api/requests" => {
                let all = self.stats.recent_requests();
                if admin() {
                    return Reply::json(&all);
                }
                let public: Vec<PublicRequest> = all
                    .iter()
                    .map(|r| PublicRequest {
                        t: r.t,
                        service: self.public_service(&r.service),
                        method: &r.method,
                        status: r.status,
                        cache: &r.cache,
                        bytes: r.bytes,
                        ms: r.ms,
                    })
                    .collect();
                Reply::json(&public)
            }
            "/api/sessions" => Reply::json(&self.sessions.list()),
            p if p.starts_with("/api/sessions/") => match self.sessions.get(&p[14..]) {
                Some(s) => Reply::json(&s),
                None => Reply::not_found(),
            },
            "/api/system" => Reply::pretty(&self.system()),
            "/api/admin" => self.status(peer, admin()),
            "/api/settings" if admin() => self.settings(),
            "/api/settings" => Reply::need_login(),
            _ => Reply::not_found(),
        }
    }

    async fn post(self: Arc<Self>, req: Request<Incoming>, peer: IpAddr) -> Reply {
        let (parts, body) = req.into_parts();
        let path = parts.uri.path();
        if !matches!(
            path,
            "/api/login" | "/api/logout" | "/api/password" | "/api/settings"
        ) {
            return Reply::text(StatusCode::METHOD_NOT_ALLOWED, "read only\n");
        }
        // Another website open in the admin's browser can't send these: it would need a
        // different Origin, and JSON makes the browser ask first.
        if !same_origin(&parts.headers) {
            return Reply::error(StatusCode::FORBIDDEN, "request from another website");
        }
        let is_json = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"));
        if !is_json {
            return Reply::error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "send JSON");
        }
        if path == "/api/settings" && !self.logged_in(&parts.headers) {
            return Reply::need_login();
        }
        let body = Limited::new(body, MAX_BODY).collect();
        let Ok(Ok(body)) = tokio::time::timeout(Duration::from_secs(10), body).await else {
            return Reply::error(StatusCode::BAD_REQUEST, "could not read the request");
        };
        let body = body.to_bytes();
        let invalid = || Reply::error(StatusCode::BAD_REQUEST, "invalid request");
        match path {
            "/api/logout" => {
                if let Some(t) = token(&parts.headers) {
                    self.logins.lock().unwrap().remove(&t);
                }
                Reply {
                    cookie: Some(format!(
                        "{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
                    )),
                    ..Reply::json(&json!({}))
                }
            }
            "/api/settings" => {
                let Ok(form) = serde_json::from_slice::<SettingsForm>(&body) else {
                    return invalid();
                };
                // In a task of its own: closing the page must not stop it halfway.
                let this = self.clone();
                match tokio::spawn(async move { this.save_settings(form).await }).await {
                    Ok(Ok(warnings)) => Reply::json(&json!({ "warnings": warnings })),
                    Ok(Err((status, e))) => Reply::error(status, e),
                    Err(e) => Reply::broken(e.into()),
                }
            }
            _ => {
                let Ok(form) = serde_json::from_slice::<PasswordForm>(&body) else {
                    return invalid();
                };
                if path == "/api/login" {
                    self.login(peer, form.password).await
                } else {
                    self.create_password(peer, form.password).await
                }
            }
        }
    }

    async fn handle(self: Arc<Self>, req: Request<Incoming>, peer: IpAddr) -> Reply {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !admin_host_ok(host, &self.hostname) {
            // A web page can't use DNS rebinding to read the admin page.
            return Reply::text(
                StatusCode::MISDIRECTED_REQUEST,
                "open the admin page by IP address or localhost\n",
            );
        }
        // A web server can redirect the cache's own downloads to this page. Such a request
        // comes from this machine, but isn't its owner's.
        if req.headers().contains_key(PROCESSED_BY) {
            return Reply::text(StatusCode::FORBIDDEN, "not available through the cache\n");
        }
        match *req.method() {
            Method::GET | Method::HEAD => {
                let uri = req.uri();
                self.get(uri.path(), uri.query().unwrap_or(""), peer, req.headers())
            }
            Method::POST => self.post(req, peer).await,
            _ => Reply::text(StatusCode::METHOD_NOT_ALLOWED, "read only\n"),
        }
    }

    /// Serve the dashboard at `/` and its JSON under `/api/`.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> Result<()> {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let this = self.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let this = this.clone();
                    async move { Ok::<_, Infallible>(respond(this.handle(req, client(peer)).await)) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(30))
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    }
}

fn client(peer: SocketAddr) -> IpAddr {
    peer.ip().to_canonical()
}

fn respond(r: Reply) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(r.status)
        .header("content-type", r.ctype)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("x-frame-options", "DENY")
        .header("referrer-policy", "no-referrer")
        .header(
            "content-security-policy",
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src data:; form-action 'self'; frame-ancestors 'none'",
        );
    if let Some(c) = r.cookie {
        b = b.header(header::SET_COOKIE, c);
    }
    b.body(Full::new(r.body)).unwrap()
}

/// Whether a POST comes from this page (or from a program, which sends no Origin).
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    origin
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .is_some_and(|(_, o)| Some(o) == host)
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
