//! DNS server: answers cached hostnames with the cache's IP and forwards everything else.
//!
//! The wire format handling is deliberately small: we only need to read the question of a
//! standard query and build A-record answers. Everything else is forwarded byte for byte.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::dnscache::{self, DnsCache};
use crate::domains::DomainMap;
use crate::net::is_lan_client;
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
    let (name, qtype, end) = read_question(pkt)?;
    Some(Question {
        id,
        name,
        qtype,
        end,
    })
}

/// Read a single question starting at offset 12: (lowercased name, qtype, end offset).
/// Ignores the header flags, so it also parses the question echoed back in a response.
fn read_question(msg: &[u8]) -> Option<(String, u16, usize)> {
    let mut pos = 12;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *msg.get(pos)? as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        if len & 0xc0 != 0 {
            return None; // compression pointers are not used in questions
        }
        let label = msg.get(pos..pos + len)?;
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        pos += len;
        if pos > 12 + 255 {
            return None;
        }
    }
    let qtype = u16::from_be_bytes([*msg.get(pos)?, *msg.get(pos + 1)?]);
    let _qclass = u16::from_be_bytes([*msg.get(pos + 2)?, *msg.get(pos + 3)?]);
    Some((labels.join("."), qtype, pos + 4))
}

/// The single question (lowercased name, type) of a message, or `None` unless it carries
/// exactly one question. Works on queries and on the question echoed in a response.
fn single_question(msg: &[u8]) -> Option<(String, u16)> {
    if msg.len() < 12 || u16::from_be_bytes([msg[4], msg[5]]) != 1 {
        return None;
    }
    read_question(msg).map(|(name, qtype, _)| (name, qtype))
}

/// Whether a forwarded reply actually answers the question we asked (same name and type), not
/// merely a packet whose transaction id matches. This rejects spoofed replies that guess the
/// id but not the question. A query we could not read a single question from (rare and
/// non-standard) keeps the looser id-and-source check, so forwarding still works for it.
fn reply_answers(expected: &Option<(String, u16)>, resp: &[u8]) -> bool {
    expected.is_none() || single_question(resp).as_ref() == expected.as_ref()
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

/// Domain used for the CNAME targets, as in lancache-dns (`LANCACHE_DNSDOMAIN`).
pub const LANCACHE_DNSDOMAIN: &str = "cache.lancache.net";
/// TTL of the CNAME records; lancache-dns's RPZ zone uses 60.
const CNAME_TTL: u32 = 60;

fn encode_name(name: &str, out: &mut Vec<u8>) {
    for label in name.split('.').filter(|l| !l.is_empty()) {
        let l = &label.as_bytes()[..label.len().min(63)];
        out.push(l.len() as u8);
        out.extend_from_slice(l);
    }
    out.push(0);
}

/// Answer the way lancache-dns does: the queried name is a CNAME to
/// `<service>.cache.lancache.net`, which has A records for the cache. Other record types
/// (AAAA and so on) get only the CNAME, so clients fall back to IPv4 and reach the cache.
pub fn build_lancache_answer(
    pkt: &[u8],
    q: &Question,
    service: &str,
    ips: &[Ipv4Addr],
    ttl: u32,
) -> Vec<u8> {
    let with_a = q.qtype == TYPE_A || q.qtype == TYPE_ANY;
    let a_count = if with_a { ips.len() } else { 0 };
    let mut out = Vec::with_capacity(q.end + 64 + a_count * 16);
    out.extend_from_slice(&pkt[0..2]);
    let rd = pkt[2] & 0x01;
    out.push(0x80 | rd); // QR, RD copied (not authoritative, like a forwarding resolver)
    out.push(0x80); // RA, rcode 0
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&((1 + a_count) as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&pkt[12..q.end]);
    // CNAME record
    out.extend_from_slice(&[0xc0, 0x0c]);
    out.extend_from_slice(&5u16.to_be_bytes()); // CNAME
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&CNAME_TTL.to_be_bytes());
    let mut target = Vec::new();
    encode_name(&format!("{service}.{LANCACHE_DNSDOMAIN}"), &mut target);
    out.extend_from_slice(&(target.len() as u16).to_be_bytes());
    let target_offset = out.len() as u16;
    out.extend_from_slice(&target);
    for ip in ips.iter().take(a_count) {
        out.extend_from_slice(&(0xc000 | target_offset).to_be_bytes());
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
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
    /// IPs handed out for cached names (lancache's LANCACHE_IP).
    pub answer_ips: Vec<Ipv4Addr>,
    /// Per-service IPs (lancache's <SERVICE>CACHE_IP).
    pub service_ips: BTreeMap<String, Vec<Ipv4Addr>>,
    /// Clients that always get real answers: the cache itself plus PASSTHRU_IPS.
    pub passthru: Vec<IpAddr>,
    pub upstream: Vec<SocketAddr>,
    pub ttl: u32,
    pub stats: Arc<Stats>,
    /// Answers from upstream, reused until their TTL runs out (bind does the same).
    pub cache: DnsCache,
    /// Ignore clients outside local networks (no open resolver).
    pub lan_only: bool,
}

enum Decision {
    Reply(Vec<u8>),
    Forward,
    Drop,
}

impl DnsServer {
    fn decide(&self, pkt: &[u8], client: IpAddr) -> Decision {
        match parse_query(pkt) {
            Some(q) => match self.domains.lookup(&q.name) {
                Some(_) if self.passthru.contains(&client) => Decision::Forward,
                Some(service) => {
                    let ips = self
                        .service_ips
                        .get(service)
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&self.answer_ips);
                    debug!(name = %q.name, service, %client, "dns: pointing at cache");
                    self.stats.dns_cached();
                    // Rotate multiple IPs between answers (bind's rrset-order cyclic).
                    let mut ips = ips.clone();
                    if ips.len() > 1 {
                        let n = (q.id as usize) % ips.len();
                        ips.rotate_left(n);
                    }
                    Decision::Reply(build_lancache_answer(pkt, &q, service, &ips, self.ttl))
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
        let expected = single_question(pkt);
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
            let expected = &expected;
            let mut tasks = futures_util::stream::FuturesUnordered::new();
            for (sock, servers) in &socks {
                tasks.push(async move {
                    let mut buf = vec![0u8; 65535];
                    loop {
                        match sock.recv_from(&mut buf).await {
                            Ok((n, from))
                                if n >= 12
                                    && buf[0..2] == pkt[0..2]
                                    && servers.contains(&from)
                                    && reply_answers(expected, &buf[..n]) =>
                            {
                                return Some(buf[..n].to_vec());
                            }
                            Ok(_) => continue, // stray, spoofed, or mismatched reply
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
        let expected = single_question(pkt);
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
            match res {
                Ok(Ok(buf)) if reply_answers(&expected, &buf) => return Some(buf),
                Ok(Ok(_)) => {
                    debug!(%server, "dns: tcp reply did not match the question; ignoring")
                }
                _ => debug!(%server, "dns: upstream did not answer over tcp"),
            }
        }
        let name = parse_query(pkt).map(|q| q.name).unwrap_or_default();
        warn!(%name, upstream = ?self.upstream, "dns: no answer from upstream DNS over tcp");
        None
    }

    async fn handle(&self, pkt: &[u8], tcp: bool, client: IpAddr) -> Option<Vec<u8>> {
        match self.decide(pkt, client) {
            Decision::Reply(r) => Some(r),
            Decision::Drop => None,
            Decision::Forward => {
                let q = parse_query(pkt);
                let key = q.as_ref().and_then(|q| dnscache::key(pkt, q, tcp));
                if let (Some(k), Some(q)) = (&key, &q)
                    && let Some(r) = self.cache.get(k, pkt, q)
                {
                    self.stats.dns_cache_hit();
                    return Some(r);
                }
                let resp = if tcp {
                    self.forward_tcp(pkt).await
                } else {
                    self.forward_udp(pkt).await
                };
                if let (Some(k), Some(r)) = (key, &resp) {
                    self.cache.put(k, r);
                }
                resp.or_else(|| Self::servfail(pkt))
            }
        }
    }

    pub async fn serve_udp(self: Arc<Self>, sock: impl Into<Arc<UdpSocket>>) -> Result<()> {
        let sock = sock.into();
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
            if self.lan_only && !is_lan_client(peer.ip()) {
                continue;
            }
            let pkt = buf[..n].to_vec();
            let this = self.clone();
            let sock = sock.clone();
            tokio::spawn(async move {
                if let Some(resp) = this.handle(&pkt, false, peer.ip()).await
                    && let Err(e) = sock.send_to(&resp, peer).await
                {
                    debug!(%peer, "dns udp send error: {e}");
                }
            });
        }
    }

    pub async fn serve_tcp(self: Arc<Self>, listener: impl Into<Arc<TcpListener>>) -> Result<()> {
        let listener = listener.into();
        loop {
            let (mut stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("dns tcp accept error: {e}");
                    continue;
                }
            };
            if self.lan_only && !is_lan_client(peer.ip()) {
                continue;
            }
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
                    let Some(resp) = this.handle(&pkt, true, peer.ip()).await else {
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
    fn lancache_style_cname_answer() {
        let p = query(7, "lancache.steamcontent.com", 1);
        let q = parse_query(&p).unwrap();
        let ips = [Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3)];
        let r = build_lancache_answer(&p, &q, "steam", &ips, 600);
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 3, "CNAME + 2 A records");
        let target = b"\x05steam\x05cache\x08lancache\x03net\x00";
        assert!(r.windows(target.len()).any(|w| w == target));
        assert_eq!(&r[r.len() - 4..], &[10, 0, 0, 3]);
        // AAAA: only the CNAME.
        let p = query(8, "lancache.steamcontent.com", 28);
        let q = parse_query(&p).unwrap();
        let r = build_lancache_answer(&p, &q, "steam", &ips, 600);
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 1);
    }

    #[test]
    fn servfail_echoes_question() {
        let p = query(9, "example.com", 1);
        let r = DnsServer::servfail(&p).unwrap();
        assert_eq!(r[3] & 0x0f, RCODE_SERVFAIL);
        assert_eq!(&r[12..], &p[12..]);
    }

    #[test]
    fn forwarded_reply_must_match_the_question() {
        let q = query(0x4242, "cdn.steam.test", TYPE_A);
        let expected = single_question(&q);
        assert!(expected.is_some());

        // A real upstream reply echoes the same question (QR bit set).
        let mut good = q.clone();
        good[2] |= 0x80;
        assert!(reply_answers(&expected, &good));

        // A spoofed reply with the same transaction id but a different name is rejected,
        // even though its id matches ours.
        let mut wrong_name = query(0x4242, "evil.test", TYPE_A);
        wrong_name[2] |= 0x80;
        assert!(!reply_answers(&expected, &wrong_name));

        // Same name, different type: also rejected.
        let mut wrong_type = query(0x4242, "cdn.steam.test", 28);
        wrong_type[2] |= 0x80;
        assert!(!reply_answers(&expected, &wrong_type));

        // Case differences in the echoed name do not cause a false reject.
        let mut mixed_case = query(0x4242, "CDN.Steam.Test", TYPE_A);
        mixed_case[2] |= 0x80;
        assert!(reply_answers(&expected, &mixed_case));
    }

    #[test]
    fn non_standard_query_keeps_the_looser_check() {
        // A packet without exactly one question has no expected question, so forwarding
        // falls back to the id-and-source check and reply_answers never rejects.
        let mut p = query(1, "a.b", TYPE_A);
        p[4] = 0;
        p[5] = 0; // qdcount 0
        assert!(single_question(&p).is_none());
        assert!(reply_answers(&single_question(&p), &[0u8; 12]));
    }
}
