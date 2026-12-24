//! `lancache setup`: one step from download to a running cache.
//!
//! Writes a config with this machine's LAN address (unless one exists), then installs and
//! starts the background service. The Windows installer and the Linux install script run it.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::config::{Config, EXAMPLE_CONFIG};
use crate::service;

/// This machine's address on the LAN: the one it would use to reach the internet.
/// No packet is sent; connecting a UDP socket only picks the route.
pub fn detect_lan_ip() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:53").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if ip.is_private() => Some(ip),
        _ => None,
    }
}

/// The example config with `cache_ip` filled in.
pub fn config_for(ip: Ipv4Addr) -> String {
    EXAMPLE_CONFIG.replacen(
        "cache_ip = \"192.168.1.10\"",
        &format!("cache_ip = \"{ip}\""),
        1,
    )
}

pub fn run(config_path: &Path, ip: Option<Ipv4Addr>, install_service: bool) -> Result<()> {
    let cfg = if config_path.exists() {
        let (_, _, cfg) = crate::store::Store::open(config_path)?;
        println!("Using the existing config: {}", config_path.display());
        cfg
    } else {
        let ip = match ip.or_else(detect_lan_ip) {
            Some(ip) => ip,
            None => bail!(
                "could not find this machine's LAN address (192.168.x.x, 10.x.x.x or \
                 172.16-31.x.x). Connect it to the network, or run `lancache setup --ip <address>`"
            ),
        };
        let text = config_for(ip);
        Config::from_toml(&text)?;
        if let Some(dir) = config_path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(config_path, &text).with_context(|| {
            format!(
                "writing {} (run as administrator/root)",
                config_path.display()
            )
        })?;
        println!("Wrote {} with cache IP {ip}", config_path.display());
        Config::from_toml(&text)?
    };
    if install_service {
        service::install(config_path)?;
        check_running(&cfg, config_path)?;
    }
    println!();
    println!("lancache is set up.");
    println!(
        "  Dashboard:  http://127.0.0.1:9581/  (on this machine; set an admin password there)"
    );
    if cfg!(unix) {
        println!("              No browser here? Set it with: sudo lancache set-password");
    }
    println!("  Cache IP:   {}", cfg.cache_ip);
    println!();
    println!("Next steps:");
    println!(
        "  1. In your router, set the DNS server it gives out (DHCP) to {} only.",
        cfg.cache_ip
    );
    println!(
        "  2. Give this machine a fixed IP (a DHCP reservation in the router) so it stays {}.",
        cfg.cache_ip
    );
    println!("  3. On each PC, reconnect or run `ipconfig /renew`, then start a download.");
    Ok(())
}

/// Wait a few seconds for the service to accept connections, and explain if it doesn't.
fn check_running(cfg: &Config, config_path: &Path) -> Result<()> {
    if !cfg.http.enabled {
        return Ok(());
    }
    let addr = std::net::SocketAddr::new(IpAddr::V4(cfg.cache_ip), cfg.http.port);
    for _ in 0..20 {
        if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(500))
            .is_ok()
        {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let log = if cfg!(windows) {
        let path = config_path.with_file_name("lancache.log");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(8).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        format!("Last lines of {}:\n{}", path.display(), tail.join("\n"))
    } else {
        "See the log with: journalctl -u lancache -n 30".to_string()
    };
    bail!(
        "the service was installed but is not answering on {addr}. Another program may be \
         using port 53, 80 or 443.\n{log}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_valid_config() {
        let text = config_for(Ipv4Addr::new(192, 168, 50, 7));
        let cfg = Config::from_toml(&text).unwrap();
        assert_eq!(cfg.cache_ip, Ipv4Addr::new(192, 168, 50, 7));
        assert!(cfg.lan_only);
    }

    #[test]
    fn keeps_an_existing_config() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("lancache.toml");
        std::fs::write(&p, "cache_ip = \"10.9.8.7\"\n").unwrap();
        run(&p, Some(Ipv4Addr::new(10, 0, 0, 1)), false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "cache_ip = \"10.9.8.7\"\n"
        );
        let p2 = dir.path().join("new").join("lancache.toml");
        run(&p2, Some(Ipv4Addr::new(10, 0, 0, 1)), false).unwrap();
        assert_eq!(
            Config::load(&p2).unwrap().cache_ip,
            Ipv4Addr::new(10, 0, 0, 1)
        );
    }
}
