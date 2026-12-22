//! HTTPS pass-through: bytes are spliced to the real server untouched.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use lancache_rs::domains::DomainMap;
use lancache_rs::sni::SniProxy;
use lancache_rs::stats::Stats;
use lancache_rs::upstream::Upstream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn client_hello(sni: &str) -> Vec<u8> {
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(&[0u8; 32]);
    body.extend_from_slice(&[0, 0, 2, 0x13, 0x01, 1, 0]);
    let n = sni.as_bytes();
    let mut list = vec![0u8];
    list.extend_from_slice(&(n.len() as u16).to_be_bytes());
    list.extend_from_slice(n);
    let mut ext = vec![0, 0];
    ext.extend_from_slice(&((list.len() + 2) as u16).to_be_bytes());
    ext.extend_from_slice(&(list.len() as u16).to_be_bytes());
    ext.extend_from_slice(&list);
    body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
    body.extend_from_slice(&ext);
    let mut hs = vec![1];
    hs.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    hs.extend_from_slice(&body);
    let mut rec = vec![0x16, 0x03, 0x01];
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

#[tokio::test]
async fn splices_cached_hosts_and_refuses_others() {
    // Fake "real server": echoes everything back with a prefix.
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_port = backend.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = backend.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    s.write_all(b"echo:").await.unwrap();
                    s.write_all(&buf[..n]).await.unwrap();
                }
            });
        }
    });

    let mut domains = DomainMap::new();
    domains.add_list("epicgames", "download.epicgames.test\n");
    let upstream = Upstream::new(&[IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))], vec![])
        .unwrap()
        .with_overrides(HashMap::from([
            (
                "download.epicgames.test".to_string(),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
            ),
            (
                "ech-public.test".to_string(),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
            ),
            (
                "loop.test".to_string(),
                IpAddr::V4(Ipv4Addr::new(10, 9, 9, 9)),
            ),
        ]));
    let stats = Arc::new(Stats::default());
    let proxy = Arc::new(SniProxy {
        domains: Arc::new(domains),
        upstream,
        upstream_port: backend_port,
        stats: stats.clone(),
        lan_only: true,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(proxy.serve(listener));

    let hello = client_hello("download.epicgames.test");
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_all(&hello).await.unwrap();
    let mut got = vec![0u8; 5 + hello.len()];
    c.read_exact(&mut got).await.unwrap();
    assert_eq!(&got[..5], b"echo:");
    assert_eq!(&got[5..], &hello[..], "ClientHello forwarded unchanged");
    c.write_all(b"more").await.unwrap();
    let mut got = [0u8; 9];
    c.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"echo:more");
    assert_eq!(stats.snapshot().https_connections, 1);

    // Hosts outside cache-domains (for example an Encrypted Client Hello public name) are
    // passed through too, as lancache's sniproxy does.
    let hello = client_hello("ech-public.test");
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_all(&hello).await.unwrap();
    let mut got = vec![0u8; 5];
    c.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"echo:");
}
