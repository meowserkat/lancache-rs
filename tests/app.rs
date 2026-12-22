//! Runs the whole app (DNS, HTTP, HTTPS, stats) from a config file, like `lancache run`.

use std::net::UdpSocket as StdUdp;
use std::time::Duration;

use lancache_rs::config::Config;
use lancache_rs::server::App;

fn free_port() -> u16 {
    // Pick a port that is free for both UDP and TCP.
    loop {
        let u = StdUdp::bind("127.0.0.1:0").unwrap();
        let p = u.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

#[tokio::test]
async fn full_app_starts_and_answers() {
    let dir = tempfile::tempdir().unwrap();
    let domains = dir.path().join("cd");
    std::fs::create_dir(&domains).unwrap();
    std::fs::write(
        domains.join("cache_domains.json"),
        r#"{"cache_domains":[{"name":"steam","description":"","domain_files":["steam.txt"]}]}"#,
    )
    .unwrap();
    std::fs::write(domains.join("steam.txt"), "lancache.steamcontent.com\n").unwrap();
    let (dns, http, https, stats) = (free_port(), free_port(), free_port(), free_port());
    let cfg = Config::from_toml(&format!(
        r#"
cache_ip = "10.1.2.3"
listen_ip = "127.0.0.1"
cache_dir = {cache:?}
[dns]
port = {dns}
[http]
port = {http}
[https_passthrough]
port = {https}
[cache_domains]
path = {domains:?}
[stats]
listen = "127.0.0.1:{stats}"
"#,
        cache = dir.path().join("cache").display().to_string(),
        domains = domains.display().to_string(),
    ))
    .unwrap();
    let app = App::new(cfg).await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(app.run(async {
        let _ = rx.await;
    }));
    tokio::time::sleep(Duration::from_millis(300)).await;

    // DNS answers the cached name with cache_ip.
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut q = vec![0, 9, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in ["lancache", "steamcontent", "com"] {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    sock.send_to(&q, ("127.0.0.1", dns)).await.unwrap();
    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(5), sock.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[n - 4..n], &[10, 1, 2, 3]);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let r = client
        .get(format!("http://127.0.0.1:{http}/lancache-heartbeat"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);

    let s: serde_json::Value = client
        .get(format!("http://127.0.0.1:{stats}/api/stats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["dns_cached_answers"], 1);
    assert_eq!(s["version"], env!("CARGO_PKG_VERSION"));

    let page = client
        .get(format!("http://127.0.0.1:{stats}/"))
        .send()
        .await
        .unwrap();
    assert!(
        page.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(page.text().await.unwrap().contains("lancache-rs"));

    // The dashboard's data.
    for (path, want) in [
        ("api/series?seconds=60", "["),
        ("api/requests", "["),
        ("api/system", "\"cache_ip\": \"10.1.2.3\""),
        ("api/sessions", "\"current\":true"),
    ] {
        let body = client
            .get(format!("http://127.0.0.1:{stats}/{path}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains(want), "{path}: {body}");
    }

    tx.send(()).unwrap();
    run.await.unwrap().unwrap();
}
