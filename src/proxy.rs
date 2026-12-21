//! Caching HTTP proxy.
//!
//! Game launchers download over plain HTTP from the hostnames our DNS points at the cache.
//! Each GET is served slice by slice: slices already on disk are read from disk, missing
//! slices are fetched from the real CDN with a Range request, stored, and served.

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use bytes::{Bytes, BytesMut};
use futures_util::{StreamExt, TryStreamExt, stream};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tracing::{debug, info, warn};

use crate::cache::{Cache, META_LOCK, Meta, now_secs};
use crate::config::Config;
use crate::domains::DomainMap;
use crate::stats::Stats;
use crate::upstream::Upstream;

pub type Body = UnsyncBoxBody<Bytes, io::Error>;

const PROCESSED_BY: &str = "x-lancache-processed-by";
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
    cfg: Config,
    domains: Arc<DomainMap>,
    cache: Arc<Cache>,
    client: reqwest::Client,
    stats: Arc<Stats>,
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
    (!host.is_empty()).then_some(host)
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

fn add_our_headers(h: &mut HeaderMap, status: &'static str) {
    h.insert(PROCESSED_BY, HeaderValue::from_static(SERVER_NAME));
    h.insert(CACHE_STATUS, HeaderValue::from_static(status));
}

/// Headers sent to the CDN: the client's, minus hop-by-hop and the ones we control.
fn upstream_headers(client: &HeaderMap, cached: bool) -> HeaderMap {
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
        out.append(name.clone(), value.clone());
    }
    out.insert(PROCESSED_BY, HeaderValue::from_static(SERVER_NAME));
    out
}

fn reqwest_to_hyper(resp: reqwest::Response, cache_status: &'static str) -> Response<Body> {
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
            .map_ok(Frame::data)
            .map_err(io::Error::other),
    );
    out.body(BodyExt::boxed_unsync(body))
        .unwrap_or_else(|_| full(StatusCode::BAD_GATEWAY, "bad upstream response"))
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
    Whole(Meta, reqwest::Response, tokio::sync::OwnedMutexGuard<()>),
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
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(32)
            .dns_resolver(Arc::new(upstream))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            cfg,
            domains,
            cache,
            client,
            stats,
        })
    }

    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> Result<()> {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("http accept error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let this = self.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req| this.clone().handle(req, peer));
                if let Err(e) = hyper::server::conn::http1::Builder::new()
                    .keep_alive(true)
                    .serve_connection(TokioIo::new(stream), svc)
                    .await
                {
                    debug!(%peer, "http connection ended: {e}");
                }
            });
        }
    }

    async fn handle(
        self: Arc<Self>,
        req: Request<Incoming>,
        peer: SocketAddr,
    ) -> Result<Response<Body>, Infallible> {
        self.stats.http_request();
        let method = req.method().clone();
        let uri = req.uri().clone();
        let host = request_host(&req).unwrap_or_default();
        let range = header_str(req.headers(), header::RANGE).unwrap_or_default();
        let resp = match self.route(req).await {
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
            .unwrap_or("-");
        info!(
            target: "lancache::access",
            "{} {method} http://{host}{} {} {cache} range={range:?}",
            peer.ip(),
            uri.path_and_query().map(|p| p.as_str()).unwrap_or("/"),
            resp.status().as_u16(),
        );
        Ok(resp)
    }

    fn is_self(&self, host: &str) -> bool {
        let Ok(ip) = host.parse::<std::net::IpAddr>() else {
            return host == "localhost";
        };
        ip == std::net::IpAddr::V4(self.cfg.cache_ip)
            || ip == self.cfg.listen_ip()
            || ip.is_loopback()
    }

    async fn route(&self, req: Request<Incoming>) -> Result<Response<Body>> {
        let Some(host) = request_host(&req) else {
            return Ok(full(StatusCode::BAD_REQUEST, "missing Host header\n"));
        };
        let path = req.uri().path().to_string();
        // Steam checks the cache with this, using its own hostname (lancache.steamcontent.com),
        // so answer it for every host, as lancache does.
        if path == "/lancache-heartbeat" {
            let mut r = full(StatusCode::NO_CONTENT, "");
            add_our_headers(r.headers_mut(), "HEARTBEAT");
            r.headers_mut().insert(
                "access-control-expose-headers",
                HeaderValue::from_static("*"),
            );
            r.headers_mut()
                .insert("access-control-allow-origin", HeaderValue::from_static("*"));
            return Ok(r);
        }
        if self.is_self(&host) {
            return Ok(full(
                StatusCode::NOT_FOUND,
                "this is a lancache-rs server\n",
            ));
        }
        // A request that already went through this cache would loop forever.
        if req.headers().contains_key(PROCESSED_BY) {
            return Ok(full(
                StatusCode::LOOP_DETECTED,
                "request looped back to lancache; check upstream_dns\n",
            ));
        }
        // Like lancache: Steam is recognized by user agent, known CDNs by hostname, and any
        // other host our DNS sent here is cached under its own name.
        let service = if is_steam_client(req.headers()) {
            "steam".to_string()
        } else if let Some(s) = self.domains.lookup(&host) {
            s.to_string()
        } else {
            host.clone()
        };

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
        let range = if path == "/server-status" {
            None
        } else {
            range
        };
        let Some(range) = range else {
            return self.passthrough(req, &url).await;
        };
        let job = Job {
            key: Cache::key(&service, &path),
            service,
            url,
            headers: upstream_headers(req.headers(), true),
        };
        if *req.method() == Method::HEAD {
            return match self.cache.read_meta(&job.key).await {
                Some(meta) => Ok(self.respond(job, meta, None, range, true).await),
                None => self.passthrough(req, &job.url).await,
            };
        }
        match self.first_fetch(&job).await? {
            FirstFetch::Meta(meta, first) => Ok(self.respond(job, meta, first, range, false).await),
            FirstFetch::Whole(meta, resp, guard) => {
                Ok(self.respond_whole(job, meta, resp, guard, range))
            }
            FirstFetch::Pass(resp) => Ok(reqwest_to_hyper(resp, "BYPASS")),
        }
    }

    async fn passthrough(&self, req: Request<Incoming>, url: &str) -> Result<Response<Body>> {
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
            .headers(upstream_headers(&parts.headers, false))
            .body(body)
            .send()
            .await
            .map_err(|e| anyhow!("fetching {url}: {}", error_chain(&e)))?;
        Ok(reqwest_to_hyper(resp, "BYPASS"))
    }

    async fn get_range(&self, job: &Job, start: u64, end: u64) -> Result<reqwest::Response> {
        let mut last_err = None;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            match self
                .client
                .get(&job.url)
                .headers(job.headers.clone())
                .header(header::RANGE, format!("bytes={start}-{end}"))
                .send()
                .await
            {
                Ok(r) => return Ok(r),
                Err(e) => last_err = Some(e),
            }
        }
        Err(anyhow!(
            "fetching {}: {}",
            job.url,
            last_err
                .as_ref()
                .map(|e| error_chain(e))
                .unwrap_or_default()
        ))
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
        let guard = self.cache.lock(&job.key, META_LOCK).await;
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
                self.cache.write_slice(&job.key, 0, &body).await?;
                self.cache.write_meta(&job.key, &meta).await?;
                self.stats.add_cache_size(body.len() as u64);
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
        let status = if first.is_some() { "MISS" } else { "HIT" };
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
            stats: self.stats.clone(),
            job: Arc::new(job),
            meta: Arc::new(meta),
            first: first.map(Arc::new),
        };
        let body = stream::iter(start / s..=end / s)
            .map(move |idx| {
                let f = fetcher.clone();
                async move {
                    let data = f.get(idx).await.map_err(io::Error::other)?;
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

    /// The CDN sent the whole file: pass it to the client while storing it as slices.
    fn respond_whole(
        &self,
        job: Job,
        meta: Meta,
        resp: reqwest::Response,
        guard: tokio::sync::OwnedMutexGuard<()>,
        range: ReqRange,
    ) -> Response<Body> {
        let (builder, start, end) = match Self::response_head(&meta, range, "MISS") {
            Ok(v) => v,
            Err(r) => return r,
        };
        if meta.total_len == 0 {
            let cache = self.cache.clone();
            tokio::spawn(async move {
                let _ = cache.write_meta(&job.key, &meta).await;
                drop(guard);
            });
            return builder
                .body(
                    Full::new(Bytes::new())
                        .map_err(|e| match e {})
                        .boxed_unsync(),
                )
                .unwrap();
        }
        struct State {
            upstream: futures_util::stream::BoxStream<'static, reqwest::Result<Bytes>>,
            buf: BytesMut,
            idx: u64,
            pos: u64,
            cache: Arc<Cache>,
            stats: Arc<Stats>,
            job: Job,
            meta: Meta,
            _guard: tokio::sync::OwnedMutexGuard<()>,
            done: bool,
        }
        let state = State {
            upstream: resp.bytes_stream().boxed(),
            buf: BytesMut::new(),
            idx: 0,
            pos: 0,
            cache: self.cache.clone(),
            stats: self.stats.clone(),
            job,
            meta,
            _guard: guard,
            done: false,
        };
        let s = state.meta.slice_size;
        let body = stream::unfold(state, move |mut st| async move {
            if st.done {
                return None;
            }
            let chunk = match st.upstream.next().await {
                Some(Ok(c)) => c,
                Some(Err(e)) => {
                    st.done = true;
                    return Some((Err(io::Error::other(e)), st));
                }
                None => {
                    st.done = true;
                    return Some((Err(io::Error::other("download ended early")), st));
                }
            };
            let chunk_start = st.pos;
            st.pos += chunk.len() as u64;
            st.stats.miss(&st.job.service, chunk.len() as u64);
            st.stats.add_cache_size(chunk.len() as u64);
            st.buf.extend_from_slice(&chunk);
            while st.buf.len() as u64 >= s {
                let slice = st.buf.split_to(s as usize);
                if let Err(e) = st.cache.write_slice(&st.job.key, st.idx, &slice).await {
                    st.done = true;
                    return Some((Err(e), st));
                }
                st.idx += 1;
            }
            if st.pos >= st.meta.total_len {
                // Finish now: the client may stop reading once it has every byte.
                st.done = true;
                let res = async {
                    if st.pos != st.meta.total_len {
                        return Err(io::Error::other("download longer than announced"));
                    }
                    if !st.buf.is_empty() {
                        st.cache.write_slice(&st.job.key, st.idx, &st.buf).await?;
                    }
                    st.cache.write_meta(&st.job.key, &st.meta).await
                }
                .await;
                if let Err(e) = res {
                    return Some((Err(e), st));
                }
            }
            // Forward only the part of this chunk the client asked for.
            let from = start.max(chunk_start);
            let to = (end + 1).min(st.pos);
            let out = if from < to {
                chunk.slice((from - chunk_start) as usize..(to - chunk_start) as usize)
            } else {
                Bytes::new()
            };
            Some((Ok(Frame::data(out)), st))
        });
        builder
            .body(BodyExt::boxed_unsync(StreamBody::new(body)))
            .unwrap()
    }
}

/// Gets one slice of an object: from disk, or from the CDN (once, even with many clients).
#[derive(Clone)]
struct SliceFetcher {
    cache: Arc<Cache>,
    client: reqwest::Client,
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
        let _g = self.cache.lock(&self.job.key, idx).await;
        if let Some(d) = self.cache.read_slice(&self.job.key, idx, len).await {
            // Another client fetched it while we waited.
            self.stats.hit(svc, len);
            return Ok(d);
        }
        let mut resp = None;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            match self
                .client
                .get(&self.job.url)
                .headers(self.job.headers.clone())
                .header(header::RANGE, format!("bytes={a}-{}", b - 1))
                .send()
                .await
            {
                Ok(r) => {
                    resp = Some(r);
                    break;
                }
                Err(e) => warn!(url = %self.job.url, "slice fetch failed: {}", error_chain(&e)),
            }
        }
        let resp = resp.ok_or_else(|| anyhow!("could not fetch {}", self.job.url))?;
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
        self.cache.write_slice(&self.job.key, idx, &data).await?;
        self.stats.add_cache_size(len);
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
        assert_eq!(request_host(&r).as_deref(), Some("::1"));
    }

    #[test]
    fn upstream_header_filtering() {
        let mut h = HeaderMap::new();
        h.insert("range", "bytes=0-1".parse().unwrap());
        h.insert("connection", "close".parse().unwrap());
        h.insert("user-agent", "x".parse().unwrap());
        h.insert("if-none-match", "\"e\"".parse().unwrap());
        let cached = upstream_headers(&h, true);
        assert!(cached.get("range").is_none() && cached.get("if-none-match").is_none());
        assert!(cached.get("connection").is_none());
        assert_eq!(cached.get("user-agent").unwrap(), "x");
        let pass = upstream_headers(&h, false);
        assert!(pass.get("range").is_some());
    }
}
