//! End-to-end tests of the caching proxy against a fake CDN.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use lancache_rs::cache::Cache;
use lancache_rs::config::Config;
use lancache_rs::domains::DomainMap;
use lancache_rs::proxy::Proxy;
use lancache_rs::stats::Stats;
use lancache_rs::upstream::Upstream;
use tokio::net::TcpListener;

const SIZE: usize = 3 * 1024 * 1024 + 512 * 1024 + 123;
/// Size of `/big/file`, which is all zeros.
const BIG: usize = 64 * 1024 * 1024;

fn content() -> Vec<u8> {
    (0..SIZE).map(|i| ((i * 7 + i / 251) % 256) as u8).collect()
}

type Counts = Arc<Mutex<HashMap<String, usize>>>;

struct Cdn {
    port: u16,
    counts: Counts,
}

impl Cdn {
    fn hits(&self, path: &str) -> usize {
        *self.counts.lock().unwrap().get(path).unwrap_or(&0)
    }
}

type CdnBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn cdn_handle(
    req: Request<Incoming>,
    data: Arc<Vec<u8>>,
    counts: Counts,
) -> Result<Response<CdnBody>, Infallible> {
    let path = req.uri().path().to_string();
    *counts.lock().unwrap().entry(path.clone()).or_default() += 1;
    let full = |status: u16, body: Bytes| {
        Response::builder()
            .status(status)
            .header("content-type", "application/octet-stream")
            .header("etag", "\"abc\"")
            .body(Full::new(body).boxed())
            .unwrap()
    };
    let range = req
        .headers()
        .get("range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
    Ok(match path.as_str() {
        "/range/file" | "/steam/depot/1/chunk/abc" => match range {
            Some((a, b)) => {
                let b = b.min(SIZE - 1);
                let mut r = full(206, Bytes::copy_from_slice(&data[a..=b]));
                r.headers_mut().insert(
                    "content-range",
                    format!("bytes {a}-{b}/{SIZE}").parse().unwrap(),
                );
                r
            }
            None => full(200, Bytes::copy_from_slice(&data)),
        },
        "/big/file" => {
            let (a, b) = range.unwrap();
            let b = b.min(BIG - 1);
            let mut r = full(206, Bytes::from(vec![0; b - a + 1]));
            r.headers_mut().insert(
                "content-range",
                format!("bytes {a}-{b}/{BIG}").parse().unwrap(),
            );
            r
        }
        "/norange/file" => full(200, Bytes::copy_from_slice(&data)),
        "/redirect/file" => Response::builder()
            .status(302)
            .header("location", "/range/file")
            .body(Full::new(Bytes::new()).boxed())
            .unwrap(),
        "/echo-headers" => {
            let mut text = String::new();
            for (k, v) in req.headers() {
                text.push_str(&format!("{k}: {}\n", v.to_str().unwrap_or("")));
            }
            full(200, Bytes::from(text))
        }
        "/chunked" => {
            let s = futures_util::stream::iter(vec![
                Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"hello "))),
                Ok(Frame::data(Bytes::from_static(b"world"))),
            ]);
            Response::new(StreamBody::new(s).boxed())
        }
        _ => full(404, Bytes::from_static(b"not found")),
    })
}

async fn start_cdn() -> Cdn {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let data = Arc::new(content());
    let counts: Counts = Arc::default();
    let c2 = counts.clone();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let data = data.clone();
            let counts = c2.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req| cdn_handle(req, data.clone(), counts.clone()));
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    Cdn { port, counts }
}

struct Harness {
    cdn: Cdn,
    proxy: SocketAddr,
    stats: Arc<Stats>,
    client: reqwest::Client,
    dir: tempfile::TempDir,
}

async fn start() -> Harness {
    let cdn = start_cdn().await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::from_toml(&format!(
        "cache_ip = \"10.255.255.1\"\ncache_dir = {:?}\n[http]\nupstream_port = {}\n",
        dir.path().display().to_string(),
        cdn.port
    ))
    .unwrap();
    let mut domains = DomainMap::new();
    domains.add_list("testcdn", "cdn.test\n");
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let upstream = Upstream::new(&cfg.upstream_dns, vec![])
        .unwrap()
        .with_overrides(HashMap::from([
            ("cdn.test".to_string(), lo),
            ("steamcdn.test".to_string(), lo),
            ("other.test".to_string(), lo),
        ]));
    let stats = Arc::new(Stats::default());
    let cache = Arc::new(Cache::new(&cfg.cache_dir, cfg.slice_size()));
    let proxy =
        Arc::new(Proxy::new(cfg, Arc::new(domains), cache, upstream, stats.clone()).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(proxy.serve(listener));
    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve("cdn.test", addr)
        .resolve("steamcdn.test", addr)
        .resolve("other.test", addr)
        .build()
        .unwrap();
    Harness {
        cdn,
        proxy: addr,
        stats,
        client,
        dir,
    }
}

impl Harness {
    fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.proxy.port())
    }

    async fn get(&self, path: &str, range: Option<&str>) -> reqwest::Response {
        let mut r = self.client.get(self.url("cdn.test", path));
        if let Some(range) = range {
            r = r.header("range", range);
        }
        r.send().await.unwrap()
    }
}

fn status_of(r: &reqwest::Response) -> String {
    r.headers()
        .get("x-lancache-status")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn second_download_comes_from_cache() {
    let h = start().await;
    let data = content();

    let r = h.get("/range/file?token=1", None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(status_of(&r), "MISS");
    assert_eq!(r.headers()["content-length"], SIZE.to_string().as_str());
    assert!(
        r.headers().get("etag").is_none(),
        "ETag hidden like lancache"
    );
    assert_eq!(r.headers()["x-upstream-cache-status"], "MISS");
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    let first_hits = h.cdn.hits("/range/file");
    assert_eq!(first_hits, 4, "one range request per 1 MiB slice");

    // Different query string (auth token), same content: served from the cache.
    let r = h.get("/range/file?token=2", None).await;
    assert_eq!(status_of(&r), "HIT");
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    assert_eq!(h.cdn.hits("/range/file"), first_hits, "no new CDN requests");

    let snap = h.stats.snapshot();
    assert_eq!(snap.miss_bytes, SIZE as u64);
    assert_eq!(snap.hit_bytes, SIZE as u64);
    all_finished(&h).await;
    let snap = h.stats.snapshot();
    assert_eq!(snap.services["testcdn"].requests, 2);
    // The dashboard's request list, newest first.
    let recent = h.stats.recent_requests();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].cache, "HIT");
    assert_eq!(recent[1].cache, "MISS");
    assert_eq!(recent[0].bytes, SIZE as u64);
    // The one-second samples split cache from internet.
    h.stats.sample(1);
    let s = h.stats.series(1)[0];
    assert_eq!(
        (s.cache_bytes, s.internet_bytes),
        (SIZE as u64, SIZE as u64)
    );
}

#[tokio::test]
async fn a_download_that_cannot_be_stored_is_still_served() {
    let h = start().await;
    // A file where the folder should be, so nothing can be written.
    std::fs::write(h.dir.path().join("objects"), b"").unwrap();
    let data = content();
    for path in ["/range/file", "/norange/file"] {
        for _ in 0..2 {
            let r = h.get(path, None).await;
            assert_eq!(r.status(), 200, "{path}");
            assert_eq!(status_of(&r), "MISS", "{path}");
            assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..], "{path}");
        }
    }
}

#[tokio::test]
async fn hit_or_miss_is_about_the_first_slice_asked_for() {
    let h = start().await;
    let first = Some("bytes=0-99");
    let later = Some("bytes=2097152-2097251");
    for (range, want) in [
        (first, "MISS"),
        (later, "MISS"),
        (later, "HIT"),
        (first, "HIT"),
    ] {
        let r = h.get("/range/file", range).await;
        assert_eq!(status_of(&r), want, "{range:?}");
        r.bytes().await.unwrap();
    }
}

#[tokio::test]
async fn range_requests() {
    let h = start().await;
    let data = content();

    let r = h.get("/range/file", Some("bytes=1048000-2100000")).await;
    assert_eq!(r.status(), 206);
    assert_eq!(
        r.headers()["content-range"],
        format!("bytes 1048000-2100000/{SIZE}").as_str()
    );
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[1048000..=2100000]);

    let r = h.get("/range/file", Some("bytes=-100")).await;
    assert_eq!(r.status(), 206);
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[SIZE - 100..]);

    let r = h.get("/range/file", Some(&format!("bytes={SIZE}-"))).await;
    assert_eq!(r.status(), 416);
    assert_eq!(
        r.headers()["content-range"],
        format!("bytes */{SIZE}").as_str()
    );

    // The whole file now only needs the slices that were not fetched yet.
    let before = h.cdn.hits("/range/file");
    let r = h.get("/range/file", None).await;
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    assert!(h.cdn.hits("/range/file") - before <= 1);
}

#[tokio::test]
async fn cdn_without_range_support() {
    let h = start().await;
    let data = content();
    let r = h.get("/norange/file", None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    assert_eq!(h.cdn.hits("/norange/file"), 1);

    let r = h.get("/norange/file", Some("bytes=10-19")).await;
    assert_eq!(r.status(), 206);
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[10..20]);
    let r = h.get("/norange/file", None).await;
    assert_eq!(status_of(&r), "HIT");
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    assert_eq!(h.cdn.hits("/norange/file"), 1, "served from cache");
}

#[tokio::test]
async fn errors_and_unknown_lengths_pass_through() {
    let h = start().await;
    for _ in 0..2 {
        let r = h.get("/missing", None).await;
        assert_eq!(r.status(), 404);
        assert_eq!(status_of(&r), "BYPASS");
    }
    // Each 404 is tried on up to 3 CDN servers (lancache's proxy_next_upstream http_404),
    // and nothing is cached.
    assert_eq!(h.cdn.hits("/missing"), 6, "errors are not cached");

    let r = h.get("/chunked", None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "hello world");
    assert!(
        h.stats.snapshot().bypass_bytes >= 11,
        "uncached bytes are counted as internet traffic"
    );

    let r = h
        .client
        .post(h.url("cdn.test", "/missing"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(h.cdn.hits("/missing"), 7, "POST is passed through once");
}

#[tokio::test]
async fn other_hosts_are_cached_under_their_name_and_steam_by_user_agent() {
    let h = start().await;
    // Hosts outside cache-domains are still proxied and cached, as lancache does.
    let r = h
        .client
        .get(h.url("other.test", "/range/file"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().len(), SIZE);
    assert!(h.stats.snapshot().services.contains_key("other.test"));

    // Steam clients are recognized by user agent, whatever host they ask for.
    let r = h
        .client
        .get(h.url("steamcdn.test", "/steam/depot/1/chunk/abc"))
        .header("user-agent", "Valve/Steam HTTP Client 1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().len(), SIZE);
    assert!(h.stats.snapshot().services.contains_key("steam"));
}

#[tokio::test]
async fn steam_heartbeat_on_any_host() {
    let h = start().await;
    // Steam checks http://lancache.steamcontent.com/lancache-heartbeat; it must not go upstream.
    let r = h
        .client
        .get(h.url("cdn.test", "/lancache-heartbeat"))
        .header("user-agent", "Valve/Steam HTTP Client 1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert!(r.headers().contains_key("x-lancache-processed-by"));
    assert_eq!(h.cdn.hits("/lancache-heartbeat"), 0);
}

#[tokio::test]
async fn loops_are_stopped_and_upstream_requests_are_marked() {
    let h = start().await;
    let r = h
        .client
        .get(h.url("cdn.test", "/range/file"))
        .header(
            "x-lancache-processed-by",
            lancache_rs::proxy::processed_by(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 508);
    assert_eq!(h.cdn.hits("/range/file"), 0);
}

#[tokio::test]
async fn many_clients_share_one_download() {
    let h = Arc::new(start().await);
    let data = Arc::new(content());
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let h = h.clone();
        let data = data.clone();
        tasks.push(tokio::spawn(async move {
            let r = h.get("/range/file", None).await;
            assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(
        h.cdn.hits("/range/file"),
        4,
        "each slice fetched from the CDN once"
    );
}

#[tokio::test]
async fn head_and_heartbeat() {
    let h = start().await;
    let r = h
        .client
        .head(h.url("cdn.test", "/range/file"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(status_of(&r), "BYPASS", "not cached yet");
    h.get("/range/file", None).await.bytes().await.unwrap();
    let r = h
        .client
        .head(h.url("cdn.test", "/range/file"))
        .send()
        .await
        .unwrap();
    assert_eq!(status_of(&r), "HIT");
    assert_eq!(r.headers()["content-length"], SIZE.to_string().as_str());

    let r = h
        .client
        .get(format!(
            "http://127.0.0.1:{}/lancache-heartbeat",
            h.proxy.port()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert!(r.headers().contains_key("x-lancache-processed-by"));
}

#[tokio::test]
async fn redirects_are_followed_and_cached() {
    let h = start().await;
    let data = content();
    let r = h.get("/redirect/file", None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    let before = h.cdn.hits("/redirect/file");
    let r = h.get("/redirect/file", None).await;
    assert_eq!(status_of(&r), "HIT");
    assert_eq!(r.bytes().await.unwrap().as_ref(), &data[..]);
    assert_eq!(h.cdn.hits("/redirect/file"), before, "served from cache");
}

#[tokio::test]
async fn cdn_sees_client_ip_and_loop_marker() {
    let h = start().await;
    let r = h.get("/echo-headers?nocache=1", None).await;
    let text = r.text().await.unwrap();
    assert!(text.contains("x-forwarded-for: 127.0.0.1"), "{text}");
    assert!(text.contains("x-real-ip: 127.0.0.1"), "{text}");
    assert!(text.contains("x-lancache-processed-by: "), "{text}");
}

#[tokio::test]
async fn download_finishes_when_client_disconnects() {
    let h = start().await;
    let mut r = h.get("/norange/file", None).await;
    let _first = r.chunk().await.unwrap();
    drop(r);
    // The cache keeps downloading and stores the whole file. A HEAD asked before it has
    // finished is passed through to the CDN, so those are counted separately.
    // Each earlier turn of the loop was one such HEAD.
    for early_heads in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let r = h
            .client
            .head(h.url("cdn.test", "/norange/file"))
            .send()
            .await
            .unwrap();
        if status_of(&r) == "HIT" {
            assert_eq!(
                h.cdn.hits("/norange/file"),
                1 + early_heads,
                "the file itself was downloaded once"
            );
            return;
        }
    }
    panic!("download was abandoned when the client left");
}

#[tokio::test]
async fn whoami() {
    let h = start().await;
    let r = h
        .client
        .get(h.url("cdn.test", "/lancache-whoami"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    assert!(text.starts_with("remote_addr: 127.0.0.1:"), "{text}");
    assert!(text.contains("(cdn.test)"));
}

/// Wait until the server has finished every request: it does so just after the client has
/// read the last byte.
async fn all_finished(h: &Harness) {
    for _ in 0..500 {
        if h.stats.snapshot().active_requests == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "{} requests are still active",
        h.stats.snapshot().active_requests
    );
}

/// Ask for a 64 MiB file, far more than the network buffers hold, and read only its start.
async fn start_big_download(h: &Harness) -> reqwest::Response {
    let mut r = h.get("/big/file", None).await;
    assert_eq!(r.status(), 200);
    assert!(r.chunk().await.unwrap().is_some());
    r
}

#[tokio::test]
async fn a_download_is_active_until_it_has_been_sent() {
    let h = start().await;
    let r = start_big_download(&h).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        h.stats.snapshot().active_requests,
        1,
        "recorded: {:?}",
        h.stats.recent_requests()
    );
    assert!(
        h.stats.recent_requests().is_empty(),
        "it is listed once it has finished"
    );
    r.bytes().await.unwrap();
    all_finished(&h).await;
    assert_eq!(h.stats.recent_requests()[0].bytes, BIG as u64);
}

#[tokio::test]
async fn a_cut_off_download_is_logged_with_the_bytes_sent() {
    let h = start().await;
    drop(start_big_download(&h).await);
    all_finished(&h).await;
    let sent = h.stats.recent_requests()[0].bytes;
    assert!(sent > 0 && sent < BIG as u64, "{sent} of {BIG} bytes");

    // The access log agrees. It is written once a second.
    let log = h.dir.path().join("logs").join("access.log");
    for _ in 0..50 {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(line) = text.lines().find(|l| l.contains("/big/file")) {
            assert!(line.contains(&format!("\" 200 {sent} \"")), "{line}");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("not in the access log");
}

/// Steam sends several requests without waiting for the replies.
#[tokio::test]
async fn pipelined_requests_are_answered_in_order() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = start().await;
    let data = content();
    let mut s = tokio::net::TcpStream::connect(h.proxy).await.unwrap();
    let mut ask = String::new();
    for i in 0..20 {
        let last = if i == 19 { "Connection: close\r\n" } else { "" };
        ask.push_str(&format!(
            "GET /range/file HTTP/1.1\r\nHost: cdn.test\r\nRange: bytes={}-{}\r\n{last}\r\n",
            i * 1000,
            i * 1000 + 9
        ));
    }
    s.write_all(ask.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let read = s.read_to_end(&mut got);
    tokio::time::timeout(std::time::Duration::from_secs(20), read)
        .await
        .expect("all replies arrive")
        .unwrap();
    let mut rest = &got[..];
    for i in 0..20 {
        let head = rest.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert!(rest.starts_with(b"HTTP/1.1 206"), "reply {i}");
        assert_eq!(&rest[head..head + 10], &data[i * 1000..i * 1000 + 10]);
        rest = &rest[head + 10..];
    }
    assert!(rest.is_empty());
}
