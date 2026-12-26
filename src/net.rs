//! Binding listeners, with plain-language help when a port is already taken.

use std::io::ErrorKind;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use anyhow::{Result, anyhow};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

/// What to tell the user when `port` cannot be bound.
/// Whether a client address is on a local network: private, loopback, link-local or
/// carrier-grade NAT ranges. Used to refuse the internet when the cache is reachable from it,
/// so it can't be used as an open DNS resolver or open proxy.
pub fn is_lan_client(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_client(IpAddr::V4(v4));
            }
            let seg = v6.segments()[0];
            v6.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80
        }
    }
}

pub fn bind_hint(port: u16, kind: ErrorKind) -> String {
    let mut hints: Vec<&str> = Vec::new();
    match kind {
        ErrorKind::PermissionDenied => {
            if cfg!(windows) {
                hints
                    .push("Run lancache from an Administrator prompt, or install it as a service.");
            } else {
                hints.push(
                    "Ports below 1024 need root. Run with sudo, use the systemd unit in dist/, \
                     or run: sudo setcap cap_net_bind_service=+ep $(which lancache)",
                );
            }
        }
        ErrorKind::AddrNotAvailable => {
            hints.push(
                "The listen address is not on this machine. Check cache_ip / listen_ip \
                 matches this machine's LAN IP.",
            );
        }
        _ => {}
    }
    if kind == ErrorKind::AddrInUse || kind == ErrorKind::PermissionDenied {
        match (port, cfg!(windows)) {
            (53, false) => hints.push(
                "On Ubuntu, systemd-resolved listens on port 53. Keep listen_ip set to the LAN IP \
                 (not 0.0.0.0), or set DNSStubListener=no in /etc/systemd/resolved.conf. \
                 Check with: sudo ss -lunp 'sport = :53'",
            ),
            (53, true) => hints.push(
                "On Windows, port 53 is often used by Internet Connection Sharing (SharedAccess) \
                 or Hyper-V's Default Switch. Check with: netstat -abno | findstr :53",
            ),
            (80, false) | (443, false) => hints.push(
                "Another web server (nginx, apache, a lancache container) is using this port. \
                 Check with: sudo ss -ltnp 'sport = :80'",
            ),
            (80, true) | (443, true) => hints.push(
                "On Windows, the HTTP.sys driver (IIS, World Wide Web Publishing, BranchCache, \
                 Skype and others) often holds port 80. Check with: netsh http show servicestate \
                 and netstat -abno | findstr :80, then stop that service (for example: \
                 net stop W3SVC).",
            ),
            _ => hints.push("Another program is using this port."),
        }
    }
    hints.join(" ")
}

fn wrap(e: std::io::Error, what: &str, addr: SocketAddr) -> anyhow::Error {
    let hint = bind_hint(addr.port(), e.kind());
    if hint.is_empty() {
        anyhow!("cannot listen for {what} on {addr}: {e}")
    } else {
        anyhow!("cannot listen for {what} on {addr}: {e}\nHint: {hint}")
    }
}

pub async fn bind_tcp(addr: SocketAddr, what: &str) -> Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .map_err(|e| wrap(e, what, addr))
}

pub async fn bind_udp(addr: SocketAddr, what: &str) -> Result<UdpSocket> {
    UdpSocket::bind(addr).await.map_err(|e| wrap(e, what, addr))
}

/// Largest single write to a client.
///
/// Windows waits for a big write to be delivered before it takes the next one, which leaves
/// the network idle in between. Smaller writes into a larger send buffer keep it busier: six
/// downloads at once reached 34 Gbit/s on one PC, and 22 without the limit on writes. Linux
/// sizes its send buffers by itself.
const MAX_WRITE: usize = if cfg!(windows) {
    128 * 1024
} else {
    usize::MAX
};
#[cfg(windows)]
const SEND_BUFFER: usize = 4 * 1024 * 1024;

/// A client's connection, set up to send downloads quickly.
pub struct ClientStream(TcpStream);

impl ClientStream {
    pub fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        #[cfg(windows)]
        let _ = socket2::SockRef::from(&stream).set_send_buffer_size(SEND_BUFFER);
        Self(stream)
    }
}

impl AsyncRead for ClientStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for ClientStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = buf.len().min(MAX_WRITE);
        Pin::new(&mut self.0).poll_write(cx, &buf[..n])
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        // As many whole pieces as fit in one write, or else the start of the first one.
        // Never nothing: that would look like a closed connection.
        let empty = bufs.iter().take_while(|b| b.is_empty()).count();
        let bufs = &bufs[empty..];
        let mut total = 0usize;
        let fit = bufs
            .iter()
            .take_while(|b| {
                total = total.saturating_add(b.len());
                total <= MAX_WRITE
            })
            .count();
        match bufs.first() {
            Some(first) if fit == 0 => self.poll_write(cx, first),
            _ => Pin::new(&mut self.0).poll_write_vectored(cx, &bufs[..fit]),
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_clients() {
        for ip in [
            "10.1.2.3",
            "192.168.0.5",
            "172.16.9.9",
            "127.0.0.1",
            "100.64.1.1",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(is_lan_client(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "100.128.0.1",
            "2001:4860::8888",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_lan_client(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn hints_for_common_problems() {
        assert!(bind_hint(53, ErrorKind::AddrInUse).contains("53"));
        assert!(bind_hint(80, ErrorKind::AddrInUse).contains("80"));
        assert!(!bind_hint(8080, ErrorKind::PermissionDenied).is_empty());
        assert!(bind_hint(8080, ErrorKind::ConnectionReset).is_empty());
    }
}
