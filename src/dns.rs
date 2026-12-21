//! DNS server: answers cached hostnames with the cache's IP and forwards everything else.
//!
//! The wire format handling is deliberately small: we only need to read the question of a
//! standard query and build A-record answers. Everything else is forwarded byte for byte.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::domains::DomainMap;
use crate::stats::Stats;

const TYPE_A: u16 = 1;
const TYPE_ANY: u16 = 255;
const RCODE_FORMERR: u8 = 1;
const RCODE_SERVFAIL: u8 = 2;
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(3);

/// The question of a DNS query.
#[derive(Debug, PartialEq, Eq)]
pub struct Question {
    pub id: u16,
    pub name: String,
    pub qtype: u16,
    /// End offset of the question section in the packet.
    pub end: usize,
}

/// Parse the single question of a standard query. Returns `None` for anything else.
pub fn parse_query(pkt: &[u8]) -> Option<Question> {
    if pkt.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = pkt[2];
    let is_response = flags & 0x80 != 0;
    let opcode = (flags >> 3) & 0x0f;
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    if is_response || opcode != 0 || qdcount != 1 {
        return None;
    }
    let mut pos = 12;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *pkt.get(pos)? as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        if len & 0xc0 != 0 {
            return None; // compression pointers are not used in questions
        }
        let label = pkt.get(pos..pos + len)?;
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        pos += len;
        if pos > 12 + 255 {
            return None;
        }
    }
    let qtype = u16::from_be_bytes([*pkt.get(pos)?, *pkt.get(pos + 1)?]);
    let _qclass = u16::from_be_bytes([*pkt.get(pos + 2)?, *pkt.get(pos + 3)?]);
    Some(Question {
        id,
        name: labels.join("."),
        qtype,
        end: pos + 4,
    })
}

/// Build an answer pointing `q` at `ips`. Non-A queries get an empty (NODATA) answer so that
/// clients fall back to IPv4 and come to the cache.
pub fn build_answer(pkt: &[u8], q: &Question, ips: &[Ipv4Addr], ttl: u32) -> Vec<u8> {
    let answers: &[Ipv4Addr] = if q.qtype == TYPE_A || q.qtype == TYPE_ANY {
        ips
    } else {
        &[]
    };
    let mut out = Vec::with_capacity(q.end + answers.len() * 16);
    out.extend_from_slice(&pkt[0..2]); // id
    let rd = pkt[2] & 0x01;
    out.push(0x80 | 0x04 | rd); // QR, AA, RD copied
    out.push(0x80); // RA, rcode 0
    out.extend_from_slice(&1u16.to_be_bytes()); // qdcount
    out.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&pkt[12..q.end]);
    for ip in answers {
        out.extend_from_slice(&[0xc0, 0x0c]); // pointer to the question name
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // class IN
        out.extend_from_slice(&ttl.to_be_bytes());
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&ip.octets());
    }
    out
}

/// Build an error response echoing the question if there is one.
pub fn build_error(pkt: &[u8], q: Option<&Question>, rcode: u8) -> Option<Vec<u8>> {
    if pkt.len() < 12 {
        return None;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&pkt[0..2]);
    out.push(0x80 | (pkt[2] & 0x79)); // QR, keep opcode and RD
    out.push(0x80 | rcode);
    let qd = if q.is_some() { 1u16 } else { 0 };
    out.extend_from_slice(&qd.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    if let Some(q) = q {
        out.extend_from_slice(&pkt[12..q.end]);
    }
    Some(out)
}

pub struct DnsServer {
    pub domains: Arc<DomainMap>,
    pub cache_ip: Ipv4Addr,
    pub upstream: Vec<SocketAddr>,
    pub ttl: u32,
    pub stats: Arc<Stats>,
}

enum Decision {
    Reply(Vec<u8>),
    Forward,
    Drop,
}

impl DnsServer {
    fn decide(&self, pkt: &[u8]) -> Decision {
        match parse_query(pkt) {
            Some(q) => match self.domains.lookup(&q.name) {
                Some(service) => {
                    debug!(name = %q.name, service, "dns: pointing at cache");
                    self.stats.dns_cached();
                    Decision::Reply(build_answer(pkt, &q, &[self.cache_ip], self.ttl))
                }
                None => Decision::Forward,
            },
            None if pkt.len() >= 12 && pkt[2] & 0x80 == 0 => Decision::Forward,
            None => match build_error(pkt, None, RCODE_FORMERR) {
                Some(r) => Decision::Reply(r),
                None => Decision::Drop,
            },
        }
    }

    fn servfail(pkt: &[u8]) -> Option<Vec<u8>> {
        let q = parse_query(pkt);
        build_error(pkt, q.as_ref(), RCODE_SERVFAIL)
    }

    /// Ask every upstream server at once and return the first answer.
    async fn forward_udp(&self, pkt: &[u8]) -> Option<Vec<u8>> {
        self.stats.dns_forwarded();
        let mut socks = Vec::new();
        for v6 in [false, true] {
            let servers: Vec<SocketAddr> = self
                .upstream
                .iter()
                .copied()
                .filter(|s| s.is_ipv6() == v6)
                .collect();
            if servers.is_empty() {
                continue;
            }
            let bind: SocketAddr = if v6 { "[::]:0" } else { "0.0.0.0:0" }.parse().unwrap();
            let Ok(sock) = UdpSocket::bind(bind).await else {
                continue;
            };
            for server in &servers {
                if let Err(e) = sock.send_to(pkt, server).await {
                    debug!(%server, "dns: send to upstream failed: {e}");
                }
            }
            socks.push((sock, servers));
        }
        let wait = async {
            let mut tasks = futures_util::stream::FuturesUnordered::new();
            for (sock, servers) in &socks {
                tasks.push(async move {
                    let mut buf = vec![0u8; 65535];
                    loop {
                        match sock.recv_from(&mut buf).await {
                            Ok((n, from))
                                if n >= 12 && buf[0..2] == pkt[0..2] && servers.contains(&from) =>
                            {
                                return Some(buf[..n].to_vec());
                            }
                            Ok(_) => continue, // stray or spoofed packet
                            // Windows reports ICMP "port unreachable" from one server as an
                            // error; keep waiting for the others.
                            Err(_) => continue,
                        }
                    }
                });
            }
            use futures_util::StreamExt;
            while let Some(r) = tasks.next().await {
                if r.is_some() {
                    return r;
                }
            }
            None
        };
        match timeout(UPSTREAM_TIMEOUT, wait).await {
            Ok(Some(r)) => Some(r),
            _ => {
                let name = parse_query(pkt).map(|q| q.name).unwrap_or_default();
                warn!(%name, upstream = ?self.upstream, "dns: no answer from upstream DNS");
                None
            }
        }
    }

    async fn forward_tcp(&self, pkt: &[u8]) -> Option<Vec<u8>> {
        self.stats.dns_forwarded();
        for server in &self.upstream {
            let res = timeout(UPSTREAM_TIMEOUT, async {
                let mut s = TcpStream::connect(*server).await?;
                s.write_all(&(pkt.len() as u16).to_be_bytes()).await?;
                s.write_all(pkt).await?;
                let len = s.read_u16().await? as usize;
                let mut buf = vec![0u8; len];
                s.read_exact(&mut buf).await?;
                std::io::Result::Ok(buf)
            })
            .await;
            if let Ok(Ok(buf)) = res {
                return Some(buf);
            }
            debug!(%server, "dns: upstream did not answer over tcp");
        }
        let name = parse_query(pkt).map(|q| q.name).unwrap_or_default();
        warn!(%name, upstream = ?self.upstream, "dns: no answer from upstream DNS over tcp");
        None
    }

    async fn handle(&self, pkt: &[u8], tcp: bool) -> Option<Vec<u8>> {
        match self.decide(pkt) {
            Decision::Reply(r) => Some(r),
            Decision::Drop => None,
            Decision::Forward => {
                let resp = if tcp {
                    self.forward_tcp(pkt).await
                } else {
                    self.forward_udp(pkt).await
                };
                resp.or_else(|| Self::servfail(pkt))
            }
        }
    }

    pub async fn serve_udp(self: Arc<Self>, sock: UdpSocket) -> Result<()> {
        let sock = Arc::new(sock);
        let mut buf = vec![0u8; 4096];
        loop {
            let (n, peer) = match sock.recv_from(&mut buf).await {
                Ok(v) => v,
                Err(e) => {
                    // Windows reports ICMP port unreachable as a recv error; keep going.
                    debug!("dns udp recv error: {e}");
                    continue;
                }
            };
            let pkt = buf[..n].to_vec();
            let this = self.clone();
            let sock = sock.clone();
            tokio::spawn(async move {
                if let Some(resp) = this.handle(&pkt, false).await
                    && let Err(e) = sock.send_to(&resp, peer).await
                {
                    debug!(%peer, "dns udp send error: {e}");
                }
            });
        }
    }

    pub async fn serve_tcp(self: Arc<Self>, listener: TcpListener) -> Result<()> {
        loop {
            let (mut stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("dns tcp accept error: {e}");
                    continue;
                }
            };
            let this = self.clone();
            tokio::spawn(async move {
                loop {
                    let req = timeout(Duration::from_secs(10), async {
                        let len = stream.read_u16().await? as usize;
                        let mut buf = vec![0u8; len];
                        stream.read_exact(&mut buf).await?;
                        std::io::Result::Ok(buf)
                    })
                    .await;
                    let Ok(Ok(pkt)) = req else { break };
                    let Some(resp) = this.handle(&pkt, true).await else {
                        break;
                    };
                    let mut out = (resp.len() as u16).to_be_bytes().to_vec();
                    out.extend_from_slice(&resp);
                    if stream.write_all(&out).await.is_err() {
                        break;
                    }
                }
                debug!(%peer, "dns tcp connection closed");
            });
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Build a standard query packet for tests.
    pub fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut p = id.to_be_bytes().to_vec();
        p.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in name.split('.') {
            p.push(label.len() as u8);
            p.extend_from_slice(label.as_bytes());
        }
        p.push(0);
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes());
        p
    }

    #[test]
    fn parses_question() {
        let p = query(0x1234, "Lancache.SteamContent.com", 1);
        let q = parse_query(&p).unwrap();
        assert_eq!(q.id, 0x1234);
        assert_eq!(q.name, "lancache.steamcontent.com");
        assert_eq!(q.qtype, 1);
        assert_eq!(q.end, p.len());
    }

    #[test]
    fn rejects_junk() {
        assert!(parse_query(&[0; 5]).is_none());
        let mut p = query(1, "a.b", 1);
        p[2] |= 0x80; // a response, not a query
        assert!(parse_query(&p).is_none());
        let mut p = query(1, "a.b", 1);
        p.truncate(p.len() - 2);
        assert!(parse_query(&p).is_none());
    }

    #[test]
    fn builds_a_answer() {
        let p = query(7, "cdn.blizzard.com", 1);
        let q = parse_query(&p).unwrap();
        let r = build_answer(&p, &q, &[Ipv4Addr::new(10, 0, 0, 2)], 60);
        assert_eq!(&r[0..2], &[0, 7]);
        assert_eq!(r[2] & 0x80, 0x80, "QR set");
        assert_eq!(r[3] & 0x0f, 0, "NOERROR");
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 1, "one answer");
        assert_eq!(&r[r.len() - 4..], &[10, 0, 0, 2]);
        assert_eq!(&r[r.len() - 10..r.len() - 6], &60u32.to_be_bytes());
    }

    #[test]
    fn aaaa_gets_nodata() {
        let p = query(7, "cdn.blizzard.com", 28);
        let q = parse_query(&p).unwrap();
        let r = build_answer(&p, &q, &[Ipv4Addr::new(10, 0, 0, 2)], 60);
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 0);
        assert_eq!(r[3] & 0x0f, 0);
    }

    #[test]
    fn servfail_echoes_question() {
        let p = query(9, "example.com", 1);
        let r = DnsServer::servfail(&p).unwrap();
        assert_eq!(r[3] & 0x0f, RCODE_SERVFAIL);
        assert_eq!(&r[12..], &p[12..]);
    }
}
