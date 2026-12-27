//! Caching HTTP proxy.
//!
//! Game launchers download over plain HTTP from the hostnames our DNS points at the cache.
//! Each GET is served slice by slice: slices already on disk are read from disk, missing
//! slices are fetched from the real CDN with a Range request, stored, and served.

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use bytes::{Bytes, BytesMut};
use futures_util::{StreamExt, TryStreamExt, stream};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tracing::{debug, info, warn};

use crate::cache::{Cache, META_LOCK, Meta, now_secs};
use crate::config::Config;
use crate::domains::DomainMap;
use crate::stats::{RequestEntry, Stats};
use crate::upstream::Upstream;

pub type Body = UnsyncBoxBody<Bytes, io::Error>;

pub(crate) const PROCESSED_BY: &str = "x-lancache-processed-by";
const CACHE_STATUS: &str = "x-lancache-status";
const SERVER_NAME: &str = concat!("lancache-rs/", env!("CARGO_PKG_VERSION"));
/// How many slices of one response are fetched from the CDN at the same time.
const SLICE_PREFETCH: usize = 4;
const MAX_REQUEST_BODY: usize = 16 * 1024 * 1024;

const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

pub struct Proxy {
    access_log: Option<AccessLog>,
    /// Same as `client` but never reuses connections, so retries reach another CDN server.
    retry_client: reqwest::Client,
    cfg: Config,
    domains: Arc<DomainMap>,
    cache: Arc<Cache>,
    client: reqwest::Client,
    stats: Arc<Stats>,
    /// Set once another proxy has taken over this one's listener.
    retired: tokio::sync::watch::Sender<bool>,
}

/// A client's Range header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReqRange {
    Full,
    From(u64),
    FromTo(u64, u64),
    Suffix(u64),
}

/// Parse a Range header. `None` means a form we do not cache (multiple ranges, other units).
pub fn parse_range(value: Option<&str>) -> Option<ReqRange> {
    let Some(v) = value else {
        return Some(ReqRange::Full);
    };
    let spec = v.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    match (a.is_empty(), b.is_empty()) {
        (true, false) => Some(ReqRange::Suffix(b.parse().ok()?)),
        (false, true) => Some(ReqRange::From(a.parse().ok()?)),
        (false, false) => {
            let (a, b) = (a.parse().ok()?, b.parse().ok()?);
            (a <= b).then_some(ReqRange::FromTo(a, b))
        }
        (true, true) => None,
    }
}

/// Resolve a range against the object size: inclusive `(start, end)`, or `None` if it
/// cannot be satisfied.
pub fn resolve_range(r: ReqRange, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let last = total - 1;
    match r {
        ReqRange::Full => Some((0, last)),
        ReqRange::From(a) => (a <= last).then_some((a, last)),
        ReqRange::FromTo(a, b) => (a <= last).then_some((a, b.min(last))),
        ReqRange::Suffix(0) => None,
        ReqRange::Suffix(n) => Some((total.saturating_sub(n), last)),
    }
}

/// Parse `Content-Range: bytes a-b/total`.
pub fn parse_content_range(v: &str) -> Option<(u64, u64, u64)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?, total.parse().ok()?))
}

/// Hostname from the Host header (or the URI), without port.
pub fn request_host<B>(req: &Request<B>) -> Option<String> {
    let raw = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().host().map(str::to_string))?;
    let host = if let Some(rest) = raw.strip_prefix('[') {
        rest.split(']').next()?.to_string()
    } else {
        raw.split(':').next()?.to_string()
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // Only plain hostnames and IPv4 addresses. Anything else (such as "a.com@b.com") could
    // change which server the upstream URL points at.
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_');
    valid.then_some(host)
}

/// Requests lancache never caches: Steam's /server-status, the League of Legends updater's
/// release listings and version files, the Guild Wars 2 manifest, Windows' certificate trust
/// lists, and anything with `?nocache=1`.
pub fn bypass_cache(path: &str, query: Option<&str>) -> bool {
    let lower = path.to_ascii_lowercase();
    let lol = path.len() > 1
        && (path[1..].contains("releaselisting_")
            || (path.len() >= 9 && path.ends_with("version")));
    let wsus = [
        "authrootstl.cab",
        "pinrulesstl.cab",
        "disallowedcertstl.cab",
    ]
    .iter()
    .any(|f| lower.ends_with(f));
    let nocache = query.is_some_and(|q| {
        q.split('&').any(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            k == "nocache" && !v.is_empty() && v != "0"
        })
    });
    path == "/server-status" || path.starts_with("/latest64") || lol || wsus || nocache
}

/// nginx's `$time_local` format (in UTC): `21/Dec/2026:11:43:30 +0000`.
pub fn nginx_time(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{d:02}/{}/{y}:{:02}:{:02}:{:02} +0000",
        MONTHS[(m - 1) as usize],
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Appends lines to lancache's access.log.
/// Lines are buffered and written once a second, so a burst of small Steam chunk requests
/// doesn't turn into a burst of tiny disk writes.
pub struct AccessLog {
    file: std::sync::Mutex<std::io::BufWriter<std::fs::File>>,
}

impl AccessLog {
    pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: std::sync::Mutex::new(std::io::BufWriter::with_capacity(256 * 1024, file)),
        })
    }

    fn write(&self, line: &str) {
        use std::io::Write;
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn flush(&self) {
        use std::io::Write;
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
    }
}

/// An error and all its causes, so the log says *why* a request failed
/// (for example "dns error: no address found" instead of "error sending request").
pub fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        let s = c.to_string();
        if !out.contains(&s) {
            out.push_str(": ");
            out.push_str(&s);
        }
        cur = c.source();
    }
    out
}

fn is_steam_client(headers: &HeaderMap) -> bool {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ua| ua.starts_with("Valve/Steam HTTP Client"))
}

fn header_str(h: &HeaderMap, name: HeaderName) -> Option<String> {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

fn full(status: StatusCode, msg: impl Into<Bytes>) -> Response<Body> {
    let mut r = Response::new(Full::new(msg.into()).map_err(|e| match e {}).boxed_unsync());
    *r.status_mut() = status;
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    r
}

/// This machine's hostname, used like nginx's `$hostname` in lancache's loop detection.
pub fn processed_by() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let name = std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok())
            .or_else(|| std::env::var("HOSTNAME").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "lancache-rs".to_string());
        name.chars().filter(|c| c.is_ascii_graphic()).collect()
    })
}

const CLACKS: &str = "GNU Terry Pratchett, GNU Zoey -Crabbey- Lough";

fn add_our_headers(h: &mut HeaderMap, status: &'static str) {
    if let Ok(v) = HeaderValue::from_str(processed_by()) {
        h.insert(PROCESSED_BY, v);
    }
    h.insert(CACHE_STATUS, HeaderValue::from_static(status));
    h.insert(header::SERVER, HeaderValue::from_static(SERVER_NAME));
    // lancache's debug header, read by lancache tools.
    h.insert("x-upstream-cache-status", HeaderValue::from_static(status));
    h.insert("x-clacks-overhead", HeaderValue::from_static(CLACKS));
    // lancache hides ETag from clients ("Battle.net fix").
    h.remove(header::ETAG);
}

/// Headers sent to the CDN: the client's, minus hop-by-hop and the ones we control.
fn upstream_headers(client: &HeaderMap, cached: bool, peer: std::net::IpAddr) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in client {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || name == header::HOST {
            continue;
        }
        if cached
            && (name == header::RANGE
                || name == header::IF_RANGE
                || name == header::ACCEPT_ENCODING
                || n.starts_with("if-"))
        {
            continue;
        }
        if name == "x-forwarded-for" || name == "x-real-ip" {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    // As lancache: mark the request for loop detection and say who the client is.
    if let Ok(v) = HeaderValue::from_str(processed_by()) {
        out.insert(PROCESSED_BY, v);
    }
    let xff = match client.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        Some(prev) => format!("{prev}, {peer}"),
        None => peer.to_string(),
    };
    if let Ok(v) = HeaderValue::from_str(&xff) {
        out.insert("x-forwarded-for", v);
    }
    if let Ok(v) = HeaderValue::from_str(&peer.to_string()) {
        out.insert("x-real-ip", v);
    }
    out.insert("x-clacks-overhead", HeaderValue::from_static(CLACKS));
    out
}

fn reqwest_to_hyper(
    resp: reqwest::Response,
    cache_status: &'static str,
    stats: &Arc<Stats>,
) -> Response<Body> {
    let mut out = Response::builder().status(resp.status());
    if let Some(h) = out.headers_mut() {
        for (name, value) in resp.headers() {
            if !HOP_BY_HOP.contains(&name.as_str()) {
                h.append(name.clone(), value.clone());
            }
        }
        add_our_headers(h, cache_status);
    }
    let body = StreamBody::new(
        resp.bytes_stream()
            .map_ok({
                // Count uncached bytes as they flow, so the dashboard shows them live.
                let stats = stats.clone();
                move |b| {
                    stats.bypass_bytes(b.len() as u64);
                    Frame::data(b)
                }
            })
            .map_err(io::Error::other),
    );
    out.body(BodyExt::boxed_unsync(body))
        .unwrap_or_else(|_| full(StatusCode::BAD_GATEWAY, "bad upstream response"))
}

/// One request, recorded when it ends: once its response has been sent, or the client went
/// away. Until then it counts as active.
struct Finish {
    proxy: Arc<Proxy>,
    started: std::time::Instant,
    /// Everything but the time, size and duration, which are only known at the end.
    entry: RequestEntry,
    path: String,
    version: http::Version,
    range: String,
    referer: String,
    user_agent: String,
    forwarded_for: String,
}

impl Finish {
    fn record(&mut self, bytes: u64) {
        let mut e = self.entry.clone();
        e.t = now_secs();
        e.bytes = bytes;
        e.ms = self.started.elapsed().as_millis() as u64;
        let (service, client, method, host) = (&e.service, &e.client, &e.method, &e.host);
        let (status, cache, path, range) = (e.status, &e.cache, &self.path, &self.range);
        // Per-request console lines are at debug level: a busy LAN party makes thousands a
        // second, and the Windows console is slow. access.log keeps every request.
        debug!(
            target: "lancache::access",
            "[{service}] {client} {method} http://{host}{path} {status} {cache} {bytes}B range={range:?} {}ms",
            e.ms
        );
        if let Some(log) = &self.proxy.access_log {
            // lancache's "cachelog" format, so log tools made for lancache can read it.
            let dash = |s: &str| {
                if s.is_empty() {
                    "-".to_string()
                } else {
                    s.to_string()
                }
            };
            log.write(&format!(
                "[{service}] {client} / {} - - [{}] \"{method} {path} {:?}\" {status} {bytes} \"{}\" \"{}\" \"{cache}\" \"{host}\" \"{range}\"\n",
                dash(&self.forwarded_for),
                nginx_time(std::time::SystemTime::now()),
                self.version,
                dash(&self.referer),
                dash(&self.user_agent),
            ));
        }
        if cache != "-" || status != 204 {
            self.proxy.stats.record_request(e);
        }
        self.proxy.stats.request_finished();
    }
}

/// A response body that counts what is sent and records the request when it is dropped, which
/// the server does after the last byte or when the client goes away.
struct TrackedBody {
    inner: Body,
    sent: u64,
    finish: Finish,
}

impl hyper::body::Body for TrackedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            self.sent += data.len() as u64;
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for TrackedBody {
    fn drop(&mut self) {
        self.finish.record(self.sent);
    }
}

/// Everything about one cacheable request.
#[derive(Clone)]
struct Job {
    service: String,
    key: String,
    url: String,
    headers: HeaderMap,
}

enum FirstFetch {
    /// Object metadata is known; `Some` holds slice 0 if it was just downloaded.
    Meta(Meta, Option<Bytes>),
    /// The CDN ignored our Range request and is sending the whole file.
    Whole(
        Meta,
        reqwest::Response,
        Option<tokio::sync::OwnedMutexGuard<()>>,
    ),
    /// Not cacheable (error status, unknown length): pass this response through.
    Pass(reqwest::Response),
}

impl Proxy {
    pub fn new(
        cfg: Config,
        domains: Arc<DomainMap>,
        cache: Arc<Cache>,
        upstream: Upstream,
        stats: Arc<Stats>,
    ) -> Result<Self> {
        let builder = || {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::limited(10))
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(60))
                .dns_resolver(Arc::new(upstream.clone()))
        };
        let retry_client = builder()
            .pool_max_idle_per_host(0)
            .build()
            .context("building HTTP client")?;
        let client = reqwest::Client::builder()
            .no_proxy()
            // lancache follows CDN redirects itself and caches the final content under the
            // original URL (its internal "upstream_redirect" proxy).
            .redirect(reqwest::redirect::Policy::limited(10))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(32)
            .dns_resolver(Arc::new(upstream))
            .build()
            .context("building HTTP client")?;
        let access_log = match cfg.access_log_path() {
            Some(p) => match AccessLog::open(&p) {
                Ok(l) => {
                    info!(path = %p.display(), "writing lancache-format access log");
                    Some(l)
                }
                Err(e) => {
                    warn!(path = %p.display(), "cannot open access log: {e}");
                    None
                }
            },
            None => None,
        };
        Ok(Self {
            access_log,
            retry_client,
            cfg,
            domains,
            cache,
            client,
            stats,
            retired: tokio::sync::watch::Sender::new(false),
        })
    }

    /// Called when a proxy with new settings takes over: downloads in progress finish, then
    /// their connections close, so clients reconnect to the new one.
    pub fn retire(&self) {
        self.retired.send_replace(true);
    }

    pub async fn serve(self: Arc<Self>, listener: impl Into<Arc<TcpListener>>) -> Result<()> {
        let listener = listener.into();
        if self.access_log.is_some() {
            let this = Arc::downgrade(&self);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tick.tick().await;
                    let Some(p) = this.upgrade() else { break };
                    if let Some(log) = &p.access_log {
                        log.flush();
                    }
                }
            });
        }
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("http accept error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            if self.cfg.lan_only && !crate::net::is_lan_client(peer.ip()) {
                debug!(%peer, "http: refused a client outside the LAN");
                continue;
            }
            let local = stream.local_addr().unwrap_or(peer);
            let stream = crate::net::ClientStream::new(stream);
            let this = self.clone();
            let mut retired = self.retired.subscribe();
            tokio::spawn(async move {
                let svc = service_fn(move |req| this.clone().handle(req, peer, local));
                let conn = hyper::server::conn::http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    // Drop connections that never finish sending their headers.
                    .header_read_timeout(Duration::from_secs(30))
                    .keep_alive(true)
                    // Don't turn on pipeline_flush: hyper then reads whole files into memory
                    // for clients that are slower than the disk.
                    .serve_connection(TokioIo::new(stream), svc);
                tokio::pin!(conn);
                let res = tokio::select! {
                    biased;
                    res = conn.as_mut() => Some(res),
                    _ = async { retired.wait_for(|r| *r).await.is_ok() } => None,
                };
                let res = match res {
                    Some(res) => res,
                    None => {
                        conn.as_mut().graceful_shutdown();
                        conn.await
                    }
                };
                if let Err(e) = res {
                    debug!(%peer, "http connection ended: {e}");
                }
            });
        }
    }

    async fn handle(
        self: Arc<Self>,
        req: Request<Incoming>,
        peer: SocketAddr,
        local: SocketAddr,
    ) -> Result<Response<Body>, Infallible> {
        self.stats.http_request();
        self.stats.request_started();
        let started = std::time::Instant::now();
        let method = req.method().clone();
        let uri = req.uri().clone();
        let version = req.version();
        let host = request_host(&req).unwrap_or_default();
        let range = header_str(req.headers(), header::RANGE).unwrap_or_default();
        let referer = header_str(req.headers(), header::REFERER).unwrap_or_default();
        let ua = header_str(req.headers(), header::USER_AGENT).unwrap_or_default();
        let xff = header_str(req.headers(), "x-forwarded-for".parse().unwrap()).unwrap_or_default();
        let identifier = self.identifier(req.headers(), &host);
        let resp = match self.route(req, peer, local).await {
            Ok(r) => r,
            Err(e) => {
                warn!(%peer, %method, %host, %uri, "request failed: {e:#}");
                full(StatusCode::BAD_GATEWAY, format!("lancache: {e:#}\n"))
            }
        };
        let cache = resp
            .headers()
            .get(CACHE_STATUS)
            .and_then(|v| v.to_str().ok())
            .filter(|s| *s != "HEARTBEAT")
            .unwrap_or("-")
            .to_string();
        let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let finish = Finish {
            started,
            entry: RequestEntry {
                t: 0,
                client: peer.ip().to_string(),
                service: identifier,
                method: method.to_string(),
                host,
                path: path.chars().take(300).collect(),
                status: resp.status().as_u16(),
                cache,
                bytes: 0,
                ms: 0,
            },
            path: path.to_string(),
            version,
            range,
            referer,
            user_agent: ua,
            forwarded_for: xff,
            proxy: self,
        };
        Ok(resp.map(|inner| {
            BodyExt::boxed_unsync(TrackedBody {
                inner,
                sent: 0,
                finish,
            })
        }))
    }

    /// lancache's `$cacheidentifier`: "steam" for Steam clients, the cache-domains service for
    /// known CDN hostnames, otherwise the hostname itself.
    fn identifier(&self, headers: &HeaderMap, host: &str) -> String {
        if is_steam_client(headers) {
            "steam".to_string()
        } else if let Some(s) = self.domains.lookup(host) {
            s.to_string()
        } else {
            host.to_string()
        }
    }

    fn is_self(&self, host: &str) -> bool {
        let Ok(ip) = host.parse::<std::net::IpAddr>() else {
            return host == "localhost";
        };
        ip == std::net::IpAddr::V4(self.cfg.cache_ip)
            || ip == self.cfg.listen_ip()
            || ip.is_loopback()
    }

    async fn route(
        &self,
        req: Request<Incoming>,
        peer: SocketAddr,
        local: SocketAddr,
    ) -> Result<Response<Body>> {
        let Some(host) = request_host(&req) else {
            return Ok(full(
                StatusCode::BAD_REQUEST,
                "missing or invalid Host header\n",
            ));
        };
        let path = req.uri().path().to_string();
        // Steam checks the cache with this, using its own hostname (lancache.steamcontent.com),
        // so answer it for every host, as lancache does.
        if path == "/lancache-heartbeat" {
            let mut r = full(StatusCode::NO_CONTENT, "");
            add_our_headers(r.headers_mut(), "HEARTBEAT");
            r.headers_mut().remove(CACHE_STATUS);
            r.headers_mut().remove("x-upstream-cache-status");
            r.headers_mut().insert(
                "access-control-expose-headers",
                HeaderValue::from_static("*"),
            );
            r.headers_mut()
                .insert("access-control-allow-origin", HeaderValue::from_static("*"));
            return Ok(r);
        }
        if path == "/lancache-whoami" {
            let mut text =
                format!("remote_addr: {peer}\nserver: {local} ({host})\nscheme: http\n\n");
            text.push_str(&format!(
                "{} {} {:?}\r\n",
                req.method(),
                req.uri(),
                req.version()
            ));
            for (k, v) in req.headers() {
                text.push_str(&format!("{k}: {}\r\n", v.to_str().unwrap_or("")));
            }
            let mut r = full(StatusCode::OK, text);
            if let Ok(v) = HeaderValue::from_str(processed_by()) {
                r.headers_mut().insert(PROCESSED_BY, v);
            }
            return Ok(r);
        }
        if self.is_self(&host) {
            return Ok(full(
                StatusCode::NOT_FOUND,
                "this is a lancache-rs server\n",
            ));
        }
        // lancache's loop detection: a request this machine already sent upstream came back.
        if req
            .headers()
            .get(PROCESSED_BY)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == processed_by())
        {
            return Ok(full(
                StatusCode::LOOP_DETECTED,
                "request looped back to lancache; check upstream_dns\n",
            ));
        }
        let service = self.identifier(req.headers(), &host);

        let path_q = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());
        let port = match self.cfg.http.upstream_port {
            80 => String::new(),
            p => format!(":{p}"),
        };
        let url = format!("http://{host}{port}{path_q}");

        let range = header_str(req.headers(), header::RANGE);
        let range = match *req.method() {
            Method::GET | Method::HEAD => parse_range(range.as_deref()),
            _ => None,
        };
        // lancache's special cases that are never cached.
        let range = if bypass_cache(&path, req.uri().query()) {
            None
        } else {
            range
        };
        let Some(range) = range else {
            return self.passthrough(req, &url, peer).await;
        };
        let job = Job {
            key: Cache::key(&service, &path),
            service,
            url,
            headers: upstream_headers(req.headers(), true, peer.ip()),
        };
        if *req.method() == Method::HEAD {
            return match self.cache.read_meta(&job.key).await {
                Some(meta) => Ok(self.respond(job, meta, None, range, true).await),
                None => self.passthrough(req, &job.url, peer).await,
            };
        }
        match self.first_fetch(&job).await? {
            FirstFetch::Meta(meta, first) => Ok(self.respond(job, meta, first, range, false).await),
            FirstFetch::Whole(meta, resp, guard) => {
                Ok(self.respond_whole(job, meta, resp, guard, range))
            }
            FirstFetch::Pass(resp) => Ok(reqwest_to_hyper(resp, "BYPASS", &self.stats)),
        }
    }

    async fn passthrough(
        &self,
        req: Request<Incoming>,
        url: &str,
        peer: SocketAddr,
    ) -> Result<Response<Body>> {
        self.stats.passthrough();
        let (parts, body) = req.into_parts();
        let body = Limited::new(body, MAX_REQUEST_BODY)
            .collect()
            .await
            .map_err(|e| anyhow!("reading request body: {e}"))?
            .to_bytes();
        let resp = self
            .client
            .request(parts.method, url)
            .headers(upstream_headers(&parts.headers, false, peer.ip()))
            .body(body)
            .send()
            .await
            .map_err(|e| anyhow!("fetching {url}: {}", error_chain(&e)))?;
        Ok(reqwest_to_hyper(resp, "BYPASS", &self.stats))
    }

    async fn get_range(&self, job: &Job, start: u64, end: u64) -> Result<reqwest::Response> {
        fetch_range(&self.client, &self.retry_client, job, start, end).await
    }

    fn meta_from(&self, job: &Job, total: u64, h: &HeaderMap) -> Meta {
        Meta {
            service: job.service.clone(),
            url: job.url.clone(),
            total_len: total,
            slice_size: self.cache.slice_size(),
            content_type: header_str(h, header::CONTENT_TYPE),
            etag: header_str(h, header::ETAG),
            last_modified: header_str(h, header::LAST_MODIFIED),
            stored_at: now_secs(),
        }
    }

    /// Learn the object's size, fetching slice 0 at the same time.
    async fn first_fetch(&self, job: &Job) -> Result<FirstFetch> {
        if let Some(meta) = self.cache.read_meta(&job.key).await {
            return Ok(FirstFetch::Meta(meta, None));
        }
        let guard = lock_with_age(&self.cache, &job.key, META_LOCK).await;
        if let Some(meta) = self.cache.read_meta(&job.key).await {
            return Ok(FirstFetch::Meta(meta, None));
        }
        let s = self.cache.slice_size();
        let resp = self.get_range(job, 0, s - 1).await?;
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => {
                let Some((0, _, total)) = resp
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                else {
                    bail!(
                        "{} sent a range reply without a usable Content-Range",
                        job.url
                    );
                };
                let meta = self.meta_from(job, total, resp.headers());
                let body = resp.bytes().await.context("reading first slice")?;
                let (a, b) = meta.slice_bounds(0);
                if body.len() as u64 != b - a {
                    bail!(
                        "{} sent {} bytes for the first slice, expected {}",
                        job.url,
                        body.len(),
                        b - a
                    );
                }
                let stored = async {
                    self.cache.write_slice(&job.key, 0, &body).await?;
                    self.cache.write_meta(&job.key, &meta).await
                };
                if let Err(e) = stored.await {
                    not_stored(&job.url, &e);
                }
                info!(service = %job.service, url = %job.url, size = total, "caching new download");
                Ok(FirstFetch::Meta(meta, Some(body)))
            }
            StatusCode::OK => match resp.content_length() {
                Some(total) => {
                    let meta = self.meta_from(job, total, resp.headers());
                    info!(service = %job.service, url = %job.url, size = total, "caching new download (no range support)");
                    Ok(FirstFetch::Whole(meta, resp, guard))
                }
                None => Ok(FirstFetch::Pass(resp)),
            },
            _ => Ok(FirstFetch::Pass(resp)),
        }
    }

    /// Build the response headers for serving `[start, end]` of a cached object.
    fn response_head(
        meta: &Meta,
        range: ReqRange,
        cache_status: &'static str,
    ) -> std::result::Result<(http::response::Builder, u64, u64), Response<Body>> {
        let total = meta.total_len;
        let mut b = Response::builder();
        let h = b.headers_mut().unwrap();
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Some(v) = meta
            .content_type
            .as_deref()
            .and_then(|v| HeaderValue::from_str(v).ok())
        {
            h.insert(header::CONTENT_TYPE, v);
        }
        if let Some(v) = meta
            .etag
            .as_deref()
            .and_then(|v| HeaderValue::from_str(v).ok())
        {
            h.insert(header::ETAG, v);
        }
        if let Some(v) = meta
            .last_modified
            .as_deref()
            .and_then(|v| HeaderValue::from_str(v).ok())
        {
            h.insert(header::LAST_MODIFIED, v);
        }
        add_our_headers(h, cache_status);
        if total == 0 && range == ReqRange::Full {
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(0));
            return Ok((b.status(StatusCode::OK), 1, 0));
        }
        let Some((start, end)) = resolve_range(range, total) else {
            let mut r = full(StatusCode::RANGE_NOT_SATISFIABLE, "");
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            add_our_headers(r.headers_mut(), cache_status);
            return Err(r);
        };
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start + 1));
        let status = if range == ReqRange::Full {
            StatusCode::OK
        } else {
            h.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).unwrap(),
            );
            StatusCode::PARTIAL_CONTENT
        };
        Ok((b.status(status), start, end))
    }

    async fn respond(
        &self,
        job: Job,
        meta: Meta,
        first: Option<Bytes>,
        range: ReqRange,
        head_only: bool,
    ) -> Response<Body> {
        // HIT or MISS is about the first slice asked for, as in lancache.
        let asked = resolve_range(range, meta.total_len).map(|(start, _)| start / meta.slice_size);
        let status = match asked {
            _ if first.is_some() => "MISS",
            Some(idx) if !head_only && !self.cache.has_slice(&job.key, idx).await => "MISS",
            _ => "HIT",
        };
        let (builder, start, end) = match Self::response_head(&meta, range, status) {
            Ok(v) => v,
            Err(r) => return r,
        };
        self.cache.touch(&job.key).await;
        if head_only || start > end {
            return builder
                .body(
                    Full::new(Bytes::new())
                        .map_err(|e| match e {})
                        .boxed_unsync(),
                )
                .unwrap();
        }
        let s = meta.slice_size;
        let fetcher = SliceFetcher {
            cache: self.cache.clone(),
            client: self.client.clone(),
            retry_client: self.retry_client.clone(),
            stats: self.stats.clone(),
            job: Arc::new(job),
            meta: Arc::new(meta),
            first: first.map(Arc::new),
        };
        let body = stream::iter(start / s..=end / s)
            .map(move |idx| {
                let f = fetcher.clone();
                // Like lancache's proxy_ignore_client_abort: the slice download runs on its
                // own, so it still completes and is stored if the client goes away.
                let task = tokio::spawn(async move { f.get(idx).await });
                async move {
                    let data = task
                        .await
                        .map_err(io::Error::other)?
                        .map_err(io::Error::other)?;
                    let slice_start = idx * s;
                    let from = start.max(slice_start) - slice_start;
                    let to = (end + 1).min(slice_start + data.len() as u64) - slice_start;
                    Ok::<_, io::Error>(Frame::data(data.slice(from as usize..to as usize)))
                }
            })
            .buffered(SLICE_PREFETCH);
        builder
            .body(BodyExt::boxed_unsync(StreamBody::new(body)))
            .unwrap()
    }

    /// The CDN sent the whole file: pass it to the client while storing it as slices. The
    /// download runs in its own task, so it finishes and is stored even if the client leaves
    /// (lancache's proxy_ignore_client_abort).
    fn respond_whole(
        &self,
        job: Job,
        meta: Meta,
        resp: reqwest::Response,
        guard: Option<tokio::sync::OwnedMutexGuard<()>>,
        range: ReqRange,
    ) -> Response<Body> {
        let (builder, start, end) = match Self::response_head(&meta, range, "MISS") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(32);
        let cache = self.cache.clone();
        let stats = self.stats.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let s = meta.slice_size;
            let mut upstream = resp.bytes_stream();
            let mut buf = BytesMut::new();
            let (mut idx, mut pos) = (0u64, 0u64);
            let mut client_gone = false;
            // Cleared when the disk fails: the client still gets the rest of the file.
            let mut store = true;
            let result: io::Result<()> = async {
                while let Some(chunk) = upstream.next().await {
                    let chunk = chunk.map_err(io::Error::other)?;
                    let chunk_start = pos;
                    pos += chunk.len() as u64;
                    if pos > meta.total_len {
                        return Err(io::Error::other("download longer than announced"));
                    }
                    stats.miss(&job.service, chunk.len() as u64);
                    buf.extend_from_slice(&chunk);
                    while buf.len() as u64 >= s {
                        let slice = buf.split_to(s as usize);
                        if store && let Err(e) = cache.write_slice(&job.key, idx, &slice).await {
                            not_stored(&job.url, &e);
                            store = false;
                        }
                        idx += 1;
                    }
                    let from = start.max(chunk_start);
                    let to = (end + 1).min(pos);
                    if from < to && !client_gone {
                        let part =
                            chunk.slice((from - chunk_start) as usize..(to - chunk_start) as usize);
                        client_gone = tx.send(Ok(part)).await.is_err();
                    }
                }
                if pos != meta.total_len {
                    return Err(io::Error::other("download ended early"));
                }
                let stored = async {
                    if !buf.is_empty() {
                        cache.write_slice(&job.key, idx, &buf).await?;
                    }
                    cache.write_meta(&job.key, &meta).await
                };
                if store && let Err(e) = stored.await {
                    not_stored(&job.url, &e);
                }
                Ok(())
            }
            .await;
            if let Err(e) = result {
                warn!(url = %job.url, "download failed: {e}");
                let _ = tx.send(Err(e)).await;
            }
        });
        let body = stream::poll_fn(move |cx| rx.poll_recv(cx)).map_ok(Frame::data);
        builder
            .body(BodyExt::boxed_unsync(StreamBody::new(body)))
            .unwrap()
    }
}

/// A download that can't be saved is still served, as nginx does.
// shortcut: one line per failed write; rate-limit it if a dead disk floods the log.
fn not_stored(url: &str, e: &io::Error) {
    warn!(%url, "could not store in the cache: {e}");
}

/// lancache's `proxy_cache_lock_age 2m`: if another request has been fetching for this long,
/// stop waiting and fetch too.
const LOCK_AGE: Duration = Duration::from_secs(120);

async fn lock_with_age(
    cache: &Cache,
    key: &str,
    idx: u64,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    match tokio::time::timeout(LOCK_AGE, cache.lock(key, idx)).await {
        Ok(g) => Some(g),
        Err(_) => {
            warn!(
                key,
                idx, "waited 2 minutes for another download of this slice; fetching it too"
            );
            None
        }
    }
}

/// Fetch a byte range from the CDN. Like lancache's `proxy_next_upstream error timeout
/// http_404`, a connection error or a 404 is retried on a fresh connection (the resolver
/// hands out the CDN's addresses in rotation, so the retry goes to another server).
async fn fetch_range(
    client: &reqwest::Client,
    retry_client: &reqwest::Client,
    job: &Job,
    start: u64,
    end: u64,
) -> Result<reqwest::Response> {
    let mut last = String::new();
    for attempt in 0..3 {
        let c = if attempt == 0 { client } else { retry_client };
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        match c
            .get(&job.url)
            .headers(job.headers.clone())
            .header(header::RANGE, format!("bytes={start}-{end}"))
            .send()
            .await
        {
            Ok(r) if r.status() == StatusCode::NOT_FOUND && attempt < 2 => {
                last = "404 Not Found".into();
                debug!(url = %job.url, "CDN answered 404; trying another server");
            }
            Ok(r) => return Ok(r),
            Err(e) => {
                last = error_chain(&e);
                warn!(url = %job.url, attempt, "CDN request failed: {last}");
            }
        }
    }
    Err(anyhow!("fetching {}: {last}", job.url))
}

/// Gets one slice of an object: from disk, or from the CDN (once, even with many clients).
#[derive(Clone)]
struct SliceFetcher {
    cache: Arc<Cache>,
    client: reqwest::Client,
    retry_client: reqwest::Client,
    stats: Arc<Stats>,
    job: Arc<Job>,
    meta: Arc<Meta>,
    first: Option<Arc<Bytes>>,
}

impl SliceFetcher {
    async fn get(&self, idx: u64) -> Result<Bytes> {
        let (a, b) = self.meta.slice_bounds(idx);
        let len = b - a;
        let svc = &self.job.service;
        if idx == 0
            && let Some(first) = &self.first
        {
            self.stats.miss(svc, len);
            return Ok((**first).clone());
        }
        if let Some(d) = self.cache.read_slice(&self.job.key, idx, len).await {
            self.stats.hit(svc, len);
            return Ok(d);
        }
        let _g = lock_with_age(&self.cache, &self.job.key, idx).await;
        if let Some(d) = self.cache.read_slice(&self.job.key, idx, len).await {
            // Another client fetched it while we waited.
            self.stats.hit(svc, len);
            return Ok(d);
        }
        let resp = fetch_range(&self.client, &self.retry_client, &self.job, a, b - 1).await?;
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            bail!(
                "{} answered {} to a range request",
                self.job.url,
                resp.status()
            );
        }
        let cr = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        if cr != Some((a, b - 1, self.meta.total_len)) {
            // The file on the CDN changed; forget our copy so the next request starts fresh.
            self.cache.remove(&self.job.key).await;
            bail!("{} changed on the CDN; cached copy removed", self.job.url);
        }
        let data = resp.bytes().await.context("reading slice")?;
        if data.len() as u64 != len {
            bail!(
                "{} sent {} bytes for a {len} byte slice",
                self.job.url,
                data.len()
            );
        }
        if let Err(e) = self.cache.write_slice(&self.job.key, idx, &data).await {
            not_stored(&self.job.url, &e);
        }
        self.stats.miss(svc, len);
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None), Some(ReqRange::Full));
        assert_eq!(
            parse_range(Some("bytes=0-99")),
            Some(ReqRange::FromTo(0, 99))
        );
        assert_eq!(parse_range(Some("bytes=100-")), Some(ReqRange::From(100)));
        assert_eq!(parse_range(Some("bytes=-50")), Some(ReqRange::Suffix(50)));
        assert_eq!(parse_range(Some("bytes=0-1,5-6")), None);
        assert_eq!(parse_range(Some("items=0-1")), None);
        assert_eq!(parse_range(Some("bytes=9-1")), None);

        assert_eq!(resolve_range(ReqRange::Full, 10), Some((0, 9)));
        assert_eq!(resolve_range(ReqRange::FromTo(5, 100), 10), Some((5, 9)));
        assert_eq!(resolve_range(ReqRange::From(10), 10), None);
        assert_eq!(resolve_range(ReqRange::Suffix(3), 10), Some((7, 9)));
        assert_eq!(resolve_range(ReqRange::Suffix(30), 10), Some((0, 9)));
        assert_eq!(resolve_range(ReqRange::Full, 0), None);
    }

    #[test]
    fn lancache_bypass_rules() {
        assert!(bypass_cache("/server-status", None));
        assert!(bypass_cache("/latest64/manifest", None));
        assert!(bypass_cache("/releases/live/releaselisting_EUW", None));
        assert!(bypass_cache("/channels/public/x.version", None));
        assert!(bypass_cache(
            "/msdownload/update/v3/static/trustedr/en/authrootstl.cab",
            None
        ));
        assert!(bypass_cache("/x/PinRulesSTL.cab", None));
        assert!(bypass_cache("/depot/1/chunk/a", Some("nocache=1")));
        assert!(!bypass_cache("/depot/1/chunk/a", Some("nocache=0")));
        assert!(!bypass_cache("/depot/1/chunk/a", None));
        assert!(!bypass_cache("/version", None));
    }

    #[test]
    fn nginx_time_format() {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_798_285_410);
        assert_eq!(nginx_time(t), "26/Dec/2026:11:43:30 +0000");
        assert_eq!(
            nginx_time(std::time::UNIX_EPOCH),
            "01/Jan/1970:00:00:00 +0000"
        );
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-99/1000"), Some((0, 99, 1000)));
        assert_eq!(parse_content_range("bytes */1000"), None);
    }

    #[test]
    fn host_parsing() {
        let r = Request::builder()
            .uri("/x")
            .header("host", "Cdn.Example.com:8080")
            .body(())
            .unwrap();
        assert_eq!(request_host(&r).as_deref(), Some("cdn.example.com"));
        let r = Request::builder()
            .uri("/x")
            .header("host", "[::1]:80")
            .body(())
            .unwrap();
        assert_eq!(request_host(&r), None, "IPv6 is not used, as in lancache");
        for bad in ["a.com@b.com", "a.com/x", "a b", "a.com%2f"] {
            let r = Request::builder()
                .uri("/x")
                .header("host", bad)
                .body(())
                .unwrap();
            assert_eq!(request_host(&r), None, "{bad}");
        }
    }

    #[test]
    fn upstream_header_filtering() {
        let mut h = HeaderMap::new();
        h.insert("range", "bytes=0-1".parse().unwrap());
        h.insert("connection", "close".parse().unwrap());
        h.insert("user-agent", "x".parse().unwrap());
        h.insert("if-none-match", "\"e\"".parse().unwrap());
        let peer: std::net::IpAddr = "10.0.0.9".parse().unwrap();
        let cached = upstream_headers(&h, true, peer);
        assert!(cached.get("range").is_none() && cached.get("if-none-match").is_none());
        assert!(cached.get("connection").is_none());
        assert_eq!(cached.get("user-agent").unwrap(), "x");
        assert_eq!(cached.get("x-forwarded-for").unwrap(), "10.0.0.9");
        assert_eq!(cached.get("x-real-ip").unwrap(), "10.0.0.9");
        assert!(cached.get(PROCESSED_BY).is_some());
        let pass = upstream_headers(&h, false, peer);
        assert!(pass.get("range").is_some());
    }
}
