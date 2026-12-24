//! The admin page of a running cache: login, what is hidden without it, and settings.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lancache_rs::server::App;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn free_port() -> u16 {
    loop {
        let u = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let p = u.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

/// A web server that sends the same reply to every request, after `delay`.
async fn web(reply: String, delay: Duration) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reply = Arc::new(reply);
    tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            let reply = reply.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(delay).await;
                let _ = s.write_all(reply.as_bytes()).await;
            });
        }
    });
    addr
}

struct Running {
    http: u16,
    admin: String,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Running {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

/// Write a config whose "CDN" port is `cdn`.
fn write_config(dir: &Path, cdn: u16) {
    let domains = dir.join("cd");
    std::fs::create_dir_all(&domains).unwrap();
    std::fs::write(
        domains.join("cache_domains.json"),
        r#"{"cache_domains":[{"name":"steam","description":"","domain_files":["steam.txt"]}]}"#,
    )
    .unwrap();
    std::fs::write(domains.join("steam.txt"), "lancache.steamcontent.com\n").unwrap();
    let text = format!(
        r#"
cache_ip = "10.1.2.3"
listen_ip = "127.0.0.1"
upstream_dns = ["127.0.0.9"]
cache_dir = {cache:?}
[dns]
port = {dns}
[http]
port = {http}
upstream_port = {cdn}
[https_passthrough]
port = {https}
[cache_domains]
path = {domains:?}
[stats]
listen = "127.0.0.1:{admin}"
"#,
        cache = dir.join("cache"),
        dns = free_port(),
        http = free_port(),
        https = free_port(),
        admin = free_port(),
    );
    std::fs::write(dir.join("lancache.toml"), text).unwrap();
}

async fn start(dir: &Path) -> Running {
    let app = App::open(&dir.join("lancache.toml")).await.unwrap();
    let (http, admin) = (app.cfg.http.port, app.cfg.stats.listen.clone());
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(app.run(async {
        let _ = rx.await;
    }));
    let run = Running {
        http,
        admin: format!("http://{admin}"),
        stop,
        task,
    };
    for _ in 0..100 {
        if client().get(&run.admin).send().await.is_ok() {
            return run;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the admin page did not start");
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

async fn get(url: String, cookie: &str) -> (StatusCode, Value) {
    let r = client()
        .get(url)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    (r.status(), r.json().await.unwrap_or_default())
}

async fn post(url: String, cookie: &str, body: Value) -> (StatusCode, Value, String) {
    let r = client()
        .post(url)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let set = r
        .headers()
        .get("set-cookie")
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .unwrap_or_default();
    (r.status(), r.json().await.unwrap_or_default(), set)
}

/// Download through the cache with `host` as the CDN.
async fn download(http: u16, host: &str, path: &str) -> reqwest::Response {
    client()
        .get(format!("http://127.0.0.1:{http}{path}"))
        .header("host", host)
        .send()
        .await
        .unwrap()
}

const FILE: &str = "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-3/4\r\ncontent-length: 4\r\nconnection: close\r\n\r\ndata";

#[tokio::test]
async fn clients_are_hidden_without_a_login() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), web(FILE.into(), Duration::ZERO).await.port());
    let run = start(dir.path()).await;
    // 127.0.0.2 stands for a CDN that is not on the hostname lists.
    let r = download(run.http, "127.0.0.2", "/secret/game.bin").await;
    if cfg!(target_os = "linux") {
        assert_eq!(r.status(), 404, "loopback hosts are the cache itself");
    }
    let api = |p: &str| format!("{}/api/{p}", run.admin);

    let (_, list) = get(api("requests"), "").await;
    let row = &list[0];
    assert_eq!(row["method"], "GET");
    for hidden in ["client", "host", "path"] {
        assert!(row.get(hidden).is_none(), "{hidden}: {row}");
    }
    assert_eq!(row["service"], "other", "a hostname is not shown");
    for p in ["requests", "stats", "system", "sessions", "series", "admin"] {
        let text = client().get(api(p)).send().await.unwrap().text().await;
        assert!(!text.unwrap().contains("127.0.0.2"), "{p}");
    }
    assert_eq!(get(api("settings"), "").await.0, 401);
    assert_eq!(post(api("settings"), "", json!({})).await.0, 401);

    // First password, from this machine.
    let (_, s) = get(api("admin"), "").await;
    assert_eq!(s["can_set_password"], true);
    let short = post(api("password"), "", json!({"password": "short"})).await;
    assert_eq!(short.0, 400);
    let (st, _, cookie) = post(api("password"), "", json!({"password": "lan party!"})).await;
    assert_eq!(st, 200);
    let again = post(api("password"), "", json!({"password": "something else"})).await;
    assert_eq!(again.0, 409, "only the first password is set this way");

    let (_, list) = get(api("requests"), &cookie).await;
    assert_eq!(list[0]["client"], "127.0.0.1");
    assert_eq!(list[0]["host"], "127.0.0.2");
    assert_eq!(list[0]["path"], "/secret/game.bin");

    // Logging out ends the login itself, not only the browser's cookie.
    assert_eq!(post(api("logout"), &cookie, json!({})).await.0, 200);
    assert_eq!(get(api("settings"), &cookie).await.0, 401);
    let (st, _, cookie) = post(api("login"), "", json!({"password": "lan party!"})).await;
    assert_eq!(st, 200);
    assert_eq!(get(api("settings"), &cookie).await.0, 200);

    // Another website can't use the login.
    for (name, value) in [
        ("origin", "http://evil.example"),
        ("content-type", "text/plain"),
    ] {
        let r = client()
            .post(api("logout"))
            .header("cookie", &cookie)
            .header(name, value)
            .send()
            .await
            .unwrap();
        assert!(r.status().is_client_error(), "{name}");
    }
    assert_eq!(get(api("settings"), &cookie).await.0, 200);

    // Guessing is slowed down, also for the right password.
    for _ in 0..5 {
        let r = post(api("login"), "", json!({"password": "wrong wrong"})).await;
        assert_eq!(r.0, 403);
    }
    let r = post(api("login"), "", json!({"password": "lan party!"})).await;
    assert_eq!(r.0, 429);
    run.stop().await;
}

/// A LAN client asks the cache for a file on its own server, which redirects to the admin
/// page. The request then comes from the cache machine, but must not count as its owner.
#[tokio::test]
async fn redirects_cannot_reach_the_admin_page() {
    use lancache_rs::{proxy::Proxy, upstream::Upstream};
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), 80);
    let run = start(dir.path()).await;
    let target = format!("{}/api/password", run.admin);
    let evil = web(
        format!(
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: {target}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        ),
        Duration::ZERO,
    )
    .await;

    let app = App::open(&dir.path().join("lancache.toml")).await.unwrap();
    let mut cfg = app.cfg.clone();
    cfg.http.upstream_port = evil.port();
    let hosts = [("evil.example".to_string(), evil.ip())].into();
    let upstream = Upstream::new(&cfg.upstream_dns, vec![])
        .unwrap()
        .with_overrides(hosts);
    let proxy = Proxy::new(cfg, app.domains, app.cache, upstream, app.stats).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(Arc::new(proxy).serve(listener));

    let r = client()
        .post(format!("http://127.0.0.1:{port}/x"))
        .header("host", "evil.example")
        .header("content-type", "application/json")
        .body(r#"{"password":"taken over"}"#)
        .send()
        .await
        .unwrap();
    let (status, text) = (r.status(), r.text().await.unwrap());
    assert_eq!(status, 403, "{text}");
    assert!(text.contains("not available through the cache"), "{text}");
    let (_, s) = get(format!("{}/api/admin", run.admin), "").await;
    assert_eq!(s["password_set"], false);
    run.stop().await;
}

#[tokio::test]
async fn settings_change_while_running() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), 80);
    let run = start(dir.path()).await;
    let api = |p: &str| format!("{}/api/{p}", run.admin);
    let (_, _, cookie) = post(api("password"), "", json!({"password": "lan party!"})).await;
    let new_dir = dir.path().join("other disk").join("cache");
    let form = |dns: &str, cache_dir: &Path, listen: &str| {
        json!({
            "cache_dir": cache_dir, "upstream_dns": [dns, ""],
            "cache_ip": "10.1.2.3", "listen_ip": listen,
        })
    };
    let heartbeat = async |ip: &str| {
        client()
            .get(format!("http://{ip}:{}/lancache-heartbeat", run.http))
            .send()
            .await
            .is_ok_and(|r| r.status() == 204)
    };

    // Refused, and nothing changes.
    let old_dir = dir.path().join("cache");
    let file = dir.path().join("lancache.toml").join("x");
    for bad in [
        form("not an ip", &old_dir, "127.0.0.1"),
        form("10.1.2.3", &old_dir, "127.0.0.1"),
        form("127.0.0.1", &old_dir, "127.0.0.1"),
        form("", &old_dir, "127.0.0.1"),
        form("127.0.0.9", Path::new("relative"), "127.0.0.1"),
        form("127.0.0.9", &file, "127.0.0.1"),
        // An address this machine doesn't have.
        form("127.0.0.9", &old_dir, "192.0.2.1"),
    ] {
        let (st, e, _) = post(api("settings"), &cookie, bad).await;
        assert_eq!(st, 400, "{e}");
        assert!(!e["error"].as_str().unwrap().is_empty());
    }
    assert!(heartbeat("127.0.0.1").await);

    // A kept-alive connection closes after a change, so that it moves to the new settings.
    let mut kept = tokio::net::TcpStream::connect(("127.0.0.1", run.http))
        .await
        .unwrap();
    kept.write_all(b"GET /lancache-heartbeat HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 4096];
    assert!(kept.read(&mut buf).await.unwrap() > 0);

    // Every address instead of one: the same ports must close and open again.
    let (st, r, _) = post(
        api("settings"),
        &cookie,
        form("127.0.0.8", &new_dir, "0.0.0.0"),
    )
    .await;
    assert_eq!(st, 400, "a loopback DNS server would loop: {r}");
    let (st, r, _) = post(
        api("settings"),
        &cookie,
        form("192.0.2.53", &new_dir, "0.0.0.0"),
    )
    .await;
    assert_eq!(st, 200, "{r}");
    assert!(r["warnings"][0].as_str().unwrap().contains("192.0.2.53"));
    let closed = tokio::time::timeout(Duration::from_secs(5), kept.read(&mut buf)).await;
    assert_eq!(closed.unwrap().unwrap_or(0), 0);
    assert!(heartbeat("127.0.0.1").await);
    if cfg!(target_os = "linux") {
        assert!(heartbeat("127.0.0.5").await);
    }
    assert!(new_dir.join("sessions").join("history.jsonl").exists());
    let (_, s) = get(api("system"), "").await;
    assert_eq!(s["cache_dir"], json!(new_dir));
    assert_eq!(s["listen_ip"], "0.0.0.0");
    assert_eq!(s["upstream_dns"], json!(["192.0.2.53"]));
    run.stop().await;

    // They are still there after a restart, and so are the password and past sessions.
    let run = start(dir.path()).await;
    let api = |p: &str| format!("{}/api/{p}", run.admin);
    let (_, s) = get(api("system"), "").await;
    assert_eq!(s["cache_dir"], json!(new_dir));
    assert_eq!(get(api("admin"), "").await.1["password_set"], true);
    let (_, minutes) = get(api("series?seconds=604800&step=60"), "").await;
    assert!(minutes[0]["secs"].as_u64().unwrap() >= 1, "{minutes}");
    run.stop().await;
}

/// A download that is running when the settings change is not cut off.
#[tokio::test]
async fn downloads_survive_a_change_of_settings() {
    let dir = tempfile::tempdir().unwrap();
    let cdn = web(FILE.into(), Duration::from_secs(3)).await;
    write_config(dir.path(), cdn.port());
    // Point the CDN's name at the fake server, for the first set of settings.
    let mut app = App::open(&dir.path().join("lancache.toml")).await.unwrap();
    app.upstream = app
        .upstream
        .clone()
        .with_overrides([("lancache.steamcontent.com".to_string(), cdn.ip())].into());
    let (http, admin) = (app.cfg.http.port, app.cfg.stats.listen.clone());
    let old_dir = app.cfg.cache_dir.clone();
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(app.run(async {
        let _ = rx.await;
    }));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let api = |p: &str| format!("http://{admin}/api/{p}");
    let (_, _, cookie) = post(api("password"), "", json!({"password": "lan party!"})).await;

    let file = tokio::spawn(async move {
        let r = download(http, "lancache.steamcontent.com", "/depot/1").await;
        r.text().await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let new = json!({
        "cache_dir": old_dir, "upstream_dns": ["127.0.0.7"],
        "cache_ip": "10.1.2.3", "listen_ip": "127.0.0.1",
    });
    let (st, r, _) = post(api("settings"), &cookie, new).await;
    assert_eq!(st, 200, "{r}");
    assert!(!file.is_finished(), "the download is still running");
    assert_eq!(file.await.unwrap(), "data");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
