//! End-to-end DNS tests against a fake upstream server.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use lancache_rs::dns::{DnsServer, parse_query};
use lancache_rs::domains::DomainMap;
use lancache_rs::stats::Stats;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
    let mut p = id.to_be_bytes().to_vec();
    p.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.extend_from_slice(&[0, 0, qtype as u8, 0, 1]);
    p
}

/// A UDP socket and a TCP listener on the same free port.
async fn bind_pair() -> (UdpSocket, TcpListener, SocketAddr) {
    loop {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        if let Ok(tcp) = TcpListener::bind(addr).await {
            return (udp, tcp, addr);
        }
    }
}

/// Fake upstream: answers every query with 93.184.216.34 (UDP and TCP).
async fn fake_upstream() -> SocketAddr {
    let (udp, tcp, addr) = bind_pair().await;
    let answer = |pkt: &[u8]| {
        let q = parse_query(pkt).unwrap();
        lancache_rs::dns::build_answer(pkt, &q, &[Ipv4Addr::new(93, 184, 216, 34)], 300)
    };
    tokio::spawn(async move {
        let mut buf = [0u8; 512];
        loop {
            let (n, peer) = udp.recv_from(&mut buf).await.unwrap();
            udp.send_to(&answer(&buf[..n]), peer).await.unwrap();
        }
    });
    tokio::spawn(async move {
        loop {
            let (mut s, _) = tcp.accept().await.unwrap();
            let len = s.read_u16().await.unwrap() as usize;
            let mut pkt = vec![0; len];
            s.read_exact(&mut pkt).await.unwrap();
            let r = answer(&pkt);
            s.write_all(&(r.len() as u16).to_be_bytes()).await.unwrap();
            s.write_all(&r).await.unwrap();
        }
    });
    addr
}

async fn start(upstream: Vec<SocketAddr>) -> (SocketAddr, Arc<Stats>) {
    let mut domains = DomainMap::new();
    domains.add_list("steam", "lancache.steamcontent.com\n");
    domains.add_list("blizzard", "*.cdn.blizzard.com\n");
    let stats = Arc::new(Stats::default());
    let server = Arc::new(DnsServer {
        domains: Arc::new(domains),
        answer_ips: vec![Ipv4Addr::new(10, 0, 0, 2)],
        service_ips: Default::default(),
        passthru: vec!["127.0.0.2".parse().unwrap()],
        upstream,
        ttl: 60,
        stats: stats.clone(),
        cache: Default::default(),
        lan_only: true,
    });
    let (udp, tcp, addr) = bind_pair().await;
    tokio::spawn(server.clone().serve_udp(udp));
    tokio::spawn(server.serve_tcp(tcp));
    (addr, stats)
}

async fn ask_udp(server: SocketAddr, pkt: &[u8]) -> Vec<u8> {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.send_to(pkt, server).await.unwrap();
    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(8), sock.recv(&mut buf))
        .await
        .expect("dns reply")
        .unwrap();
    buf[..n].to_vec()
}

fn last_ip(r: &[u8]) -> [u8; 4] {
    r[r.len() - 4..].try_into().unwrap()
}

#[tokio::test]
async fn cached_names_point_at_cache() {
    let up = fake_upstream().await;
    let (addr, stats) = start(vec![up]).await;
    let r = ask_udp(addr, &query(1, "lancache.steamcontent.com", 1)).await;
    assert_eq!(last_ip(&r), [10, 0, 0, 2]);
    let r = ask_udp(addr, &query(2, "eu.cdn.blizzard.com", 1)).await;
    assert_eq!(last_ip(&r), [10, 0, 0, 2]);
    assert_eq!(stats.snapshot().dns_cached_answers, 2);
}

#[tokio::test]
async fn other_names_are_forwarded() {
    let up = fake_upstream().await;
    let (addr, stats) = start(vec![up]).await;
    let r = ask_udp(addr, &query(3, "example.com", 1)).await;
    assert_eq!(&r[0..2], &[0, 3]);
    assert_eq!(last_ip(&r), [93, 184, 216, 34]);
    assert_eq!(stats.snapshot().dns_forwarded, 1);
}

#[tokio::test]
async fn repeated_lookups_come_from_the_dns_cache() {
    let up = fake_upstream().await;
    let (addr, stats) = start(vec![up]).await;
    ask_udp(addr, &query(10, "example.net", 1)).await;
    let r = ask_udp(addr, &query(11, "EXAMPLE.net", 1)).await;
    assert_eq!(&r[0..2], &[0, 11], "the client's own query ID");
    assert_eq!(last_ip(&r), [93, 184, 216, 34]);
    let s = stats.snapshot();
    assert_eq!(s.dns_forwarded, 1, "only the first lookup went upstream");
    assert_eq!(s.dns_cache_hits, 1);
}

#[tokio::test]
async fn tcp_queries_work() {
    let up = fake_upstream().await;
    let (addr, _) = start(vec![up]).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    for (id, name, want) in [
        (4u16, "lancache.steamcontent.com", [10, 0, 0, 2]),
        (5, "example.org", [93, 184, 216, 34]),
    ] {
        let q = query(id, name, 1);
        s.write_all(&(q.len() as u16).to_be_bytes()).await.unwrap();
        s.write_all(&q).await.unwrap();
        let len = s.read_u16().await.unwrap() as usize;
        let mut r = vec![0; len];
        s.read_exact(&mut r).await.unwrap();
        assert_eq!(last_ip(&r), want, "{name}");
    }
}

#[tokio::test]
async fn dead_upstream_gives_servfail() {
    // Nothing listens here, so forwarding fails.
    let dead = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let (addr, _) = start(vec![dead_addr]).await;
    let r = ask_udp(addr, &query(6, "example.com", 1)).await;
    assert_eq!(r[3] & 0x0f, 2, "SERVFAIL");
}

#[tokio::test]
async fn answers_quickly_when_one_upstream_is_dead() {
    let dead = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let up = fake_upstream().await;
    let (addr, _) = start(vec![dead_addr, up]).await;
    let started = std::time::Instant::now();
    let r = ask_udp(addr, &query(7, "example.com", 1)).await;
    assert_eq!(last_ip(&r), [93, 184, 216, 34]);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "upstreams are asked in parallel"
    );
}

#[tokio::test]
async fn passthru_clients_get_real_answers() {
    // lancache-dns never rewrites lookups from the cache itself (rpz-passthru).
    let up = fake_upstream().await;
    let (addr, _) = start(vec![up]).await;
    let sock = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    sock.send_to(&query(11, "lancache.steamcontent.com", 1), addr)
        .await
        .unwrap();
    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(5), sock.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last_ip(&buf[..n]), [93, 184, 216, 34]);
}
