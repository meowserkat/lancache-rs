//! HTTPS pass-through.
//!
//! HTTPS downloads can't be cached, but our DNS still sends cached hostnames here, so their
//! HTTPS traffic (logins, manifests) must reach the real server. We read the hostname from
//! the TLS ClientHello (SNI) and splice the connection to the real server unchanged.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::domains::DomainMap;
use crate::stats::Stats;
use crate::upstream::Upstream;

const MAX_HELLO: usize = 16 * 1024 + 5;

/// Result of looking at the start of a TLS connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Hello {
    /// Need more bytes.
    Incomplete,
    /// ClientHello parsed; the SNI hostname if present.
    Done(Option<String>),
}

/// Parse the SNI hostname out of a TLS ClientHello.
pub fn parse_client_hello(buf: &[u8]) -> Result<Hello> {
    if buf.len() < 5 {
        return Ok(Hello::Incomplete);
    }
    if buf[0] != 0x16 {
        bail!("not a TLS handshake");
    }
    let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
    if buf.len() < 5 + rec_len {
        return Ok(Hello::Incomplete);
    }
    let hs = &buf[5..5 + rec_len];
    let mut r = Reader { b: hs, p: 0 };
    if r.u8()? != 0x01 {
        bail!("not a ClientHello");
    }
    let hs_len = r.u24()? as usize;
    if hs_len > hs.len() - 4 {
        // ClientHello split across TLS records: rare; we only read the first record.
        bail!("ClientHello spans several records");
    }
    r.skip(2 + 32)?; // version, random
    let sid = r.u8()? as usize;
    r.skip(sid)?;
    let cs = r.u16()? as usize;
    r.skip(cs)?;
    let comp = r.u8()? as usize;
    r.skip(comp)?;
    if r.p == 4 + hs_len {
        return Ok(Hello::Done(None)); // no extensions
    }
    let ext_total = r.u16()? as usize;
    let end = r.p + ext_total;
    while r.p + 4 <= end {
        let ty = r.u16()?;
        let len = r.u16()? as usize;
        if ty != 0 {
            r.skip(len)?;
            continue;
        }
        let mut s = Reader {
            b: r.take(len)?,
            p: 0,
        };
        let list_len = s.u16()? as usize;
        let list_end = s.p + list_len;
        while s.p + 3 <= list_end {
            let name_type = s.u8()?;
            let name_len = s.u16()? as usize;
            let name = s.take(name_len)?;
            if name_type == 0 {
                let name = std::str::from_utf8(name).context("SNI is not text")?;
                return Ok(Hello::Done(Some(name.to_ascii_lowercase())));
            }
        }
        return Ok(Hello::Done(None));
    }
    Ok(Hello::Done(None))
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self
            .b
            .get(self.p..self.p + n)
            .ok_or_else(|| anyhow!("truncated ClientHello"))?;
        self.p += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn u24(&mut self) -> Result<u32> {
        let s = self.take(3)?;
        Ok(u32::from_be_bytes([0, s[0], s[1], s[2]]))
    }
}

pub struct SniProxy {
    pub domains: Arc<DomainMap>,
    pub upstream: Upstream,
    pub upstream_port: u16,
    pub stats: Arc<Stats>,
    /// Refuse clients outside local networks (no open relay).
    pub lan_only: bool,
}

impl SniProxy {
    pub async fn serve(self: Arc<Self>, listener: impl Into<Arc<TcpListener>>) -> Result<()> {
        let listener = listener.into();
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("https accept error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            if self.lan_only && !crate::net::is_lan_client(peer.ip()) {
                debug!(%peer, "https: refused a client outside the LAN");
                continue;
            }
            let this = self.clone();
            tokio::spawn(async move {
                if let Err(e) = this.handle(stream).await {
                    warn!(%peer, "https pass-through failed: {e:#}");
                }
            });
        }
    }

    async fn handle(&self, mut client: TcpStream) -> Result<()> {
        let mut buf = Vec::with_capacity(2048);
        let host = timeout(Duration::from_secs(10), async {
            loop {
                let mut chunk = [0u8; 4096];
                let n = client.read(&mut chunk).await?;
                if n == 0 {
                    bail!("client closed before sending a ClientHello");
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Hello::Done(host) = parse_client_hello(&buf)? {
                    return Ok(host);
                }
                if buf.len() > MAX_HELLO {
                    bail!("ClientHello too large");
                }
            }
        })
        .await
        .context("timed out waiting for ClientHello")??;
        let host = host.ok_or_else(|| anyhow!("no SNI hostname"))?;
        // Like lancache's sniproxy, pass through whatever host the client named: our DNS only
        // sends cached hostnames here, and clients using Encrypted Client Hello show a
        // provider's public name rather than the real one. Lookups that point back at the
        // cache itself are refused by `Upstream::lookup`.
        let service = self.domains.lookup(&host).unwrap_or("other");
        debug!(%host, service, "https pass-through");
        self.stats.https_connection();
        let ips = self.upstream.lookup(&host).await?;
        let mut server = None;
        for ip in ips {
            match timeout(
                Duration::from_secs(10),
                TcpStream::connect((ip, self.upstream_port)),
            )
            .await
            {
                Ok(Ok(s)) => {
                    server = Some(s);
                    break;
                }
                _ => debug!(%host, %ip, "https upstream connect failed"),
            }
        }
        let mut server = server.ok_or_else(|| anyhow!("could not connect to {host}"))?;
        let _ = server.set_nodelay(true);
        let _ = client.set_nodelay(true);
        server.write_all(&buf).await?;
        let (mut client_rd, mut client_wr) = client.into_split();
        let (mut server_rd, mut server_wr) = server.into_split();
        let upload = async {
            let _ = tokio::io::copy(&mut client_rd, &mut server_wr).await;
            let _ = server_wr.shutdown().await;
        };
        // Downloads are counted as they flow, so the dashboard shows HTTPS traffic live.
        let stats = &self.stats;
        let download = async {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match server_rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        stats.https_bytes(n as u64);
                        if client_wr.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = client_wr.shutdown().await;
        };
        // Resets at the end of a connection are normal; nothing to report.
        tokio::join!(upload, download);
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A minimal TLS 1.2-style ClientHello with an SNI extension.
    pub fn client_hello(sni: Option<&str>) -> Vec<u8> {
        let mut body = vec![0x03, 0x03];
        body.extend_from_slice(&[0u8; 32]); // random
        body.push(0); // session id
        body.extend_from_slice(&[0, 2, 0x13, 0x01]); // one cipher suite
        body.extend_from_slice(&[1, 0]); // compression: null
        let mut exts = Vec::new();
        // An unrelated extension first (supported_versions).
        exts.extend_from_slice(&[0x00, 0x2b, 0, 3, 2, 0x03, 0x04]);
        if let Some(name) = sni {
            let n = name.as_bytes();
            let mut list = vec![0u8];
            list.extend_from_slice(&(n.len() as u16).to_be_bytes());
            list.extend_from_slice(n);
            exts.extend_from_slice(&[0, 0]);
            exts.extend_from_slice(&((list.len() + 2) as u16).to_be_bytes());
            exts.extend_from_slice(&(list.len() as u16).to_be_bytes());
            exts.extend_from_slice(&list);
        }
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);
        let mut hs = vec![1];
        hs.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        hs.extend_from_slice(&body);
        let mut rec = vec![0x16, 0x03, 0x01];
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    #[test]
    fn finds_sni() {
        let h = client_hello(Some("Cdn.Blizzard.com"));
        assert_eq!(
            parse_client_hello(&h).unwrap(),
            Hello::Done(Some("cdn.blizzard.com".into()))
        );
        assert_eq!(
            parse_client_hello(&client_hello(None)).unwrap(),
            Hello::Done(None)
        );
    }

    #[test]
    fn incomplete_and_garbage() {
        let h = client_hello(Some("a.b"));
        for n in [0, 3, 5, h.len() - 1] {
            assert_eq!(
                parse_client_hello(&h[..n]).unwrap(),
                Hello::Incomplete,
                "n={n}"
            );
        }
        assert!(parse_client_hello(b"GET / HTTP/1.1\r\n").is_err());
    }
}
