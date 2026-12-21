//! Binding listeners, with plain-language help when a port is already taken.

use std::io::ErrorKind;
use std::net::SocketAddr;

use anyhow::{Result, anyhow};
use tokio::net::{TcpListener, UdpSocket};

/// What to tell the user when `port` cannot be bound.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_for_common_problems() {
        assert!(bind_hint(53, ErrorKind::AddrInUse).contains("53"));
        assert!(bind_hint(80, ErrorKind::AddrInUse).contains("80"));
        assert!(!bind_hint(8080, ErrorKind::PermissionDenied).is_empty());
        assert!(bind_hint(8080, ErrorKind::ConnectionReset).is_empty());
    }
}
