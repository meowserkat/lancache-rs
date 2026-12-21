//! `lancache diagnose`: checks a running cache from the cache machine and explains failures.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::net::UdpSocket;

use crate::config::Config;
use crate::upstream::Upstream;

struct Report {
    failures: usize,
}

impl Report {
    fn check(&mut self, what: &str, res: Result<String>) {
        match res {
            Ok(detail) => println!("  OK    {what}: {detail}"),
            Err(e) => {
                self.failures += 1;
                println!("  FAIL  {what}: {e:#}");
            }
        }
    }
}

fn dns_query(id: u16, name: &str) -> Vec<u8> {
    let mut p = id.to_be_bytes().to_vec();
    p.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.extend_from_slice(&[0, 0, 1, 0, 1]);
    p
}

/// Ask our own DNS server for `name`; returns the A records in the answer.
async fn ask(server: SocketAddr, name: &str) -> Result<Vec<IpAddr>> {
    let sock = UdpSocket::bind(if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    let q = dns_query(0x5ca1, name);
    sock.send_to(&q, server).await?;
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(8), sock.recv(&mut buf))
        .await
        .map_err(|_| anyhow::anyhow!("no reply from {server} (is lancache running?)"))??;
    let r = &buf[..n];
    if n < 12 {
        bail!("short reply");
    }
    let rcode = r[3] & 0x0f;
    if rcode != 0 {
        bail!(
            "DNS error {}",
            match rcode {
                2 => "SERVFAIL (upstream DNS did not answer)".to_string(),
                3 => "NXDOMAIN (name does not exist)".to_string(),
                5 => "REFUSED".to_string(),
                c => c.to_string(),
            }
        );
    }
    // Walk the answer section for A records.
    let ancount = u16::from_be_bytes([r[6], r[7]]) as usize;
    let mut pos = q.len();
    let mut ips = Vec::new();
    for _ in 0..ancount {
        // name: pointer or labels
        loop {
            let Some(&len) = r.get(pos) else {
                bail!("truncated answer")
            };
            if len & 0xc0 == 0xc0 {
                pos += 2;
                break;
            }
            pos += 1 + len as usize;
            if len == 0 {
                break;
            }
        }
        let Some(hdr) = r.get(pos..pos + 10) else {
            bail!("truncated answer")
        };
        let ty = u16::from_be_bytes([hdr[0], hdr[1]]);
        let rdlen = u16::from_be_bytes([hdr[8], hdr[9]]) as usize;
        pos += 10;
        if ty == 1 && rdlen == 4 {
            let d = &r[pos..pos + 4];
            ips.push(IpAddr::from([d[0], d[1], d[2], d[3]]));
        }
        pos += rdlen;
    }
    Ok(ips)
}

pub async fn run(cfg: &Config) -> Result<()> {
    let mut rep = Report { failures: 0 };
    let cache_ip = IpAddr::V4(cfg.cache_ip);
    let listen = cfg.listen_ip();
    let connect_ip = if listen.is_unspecified() {
        cache_ip
    } else {
        listen
    };

    println!(
        "1. This machine can reach the real DNS servers ({:?})",
        cfg.upstream_dns
    );
    let upstream = Upstream::new(&cfg.upstream_dns, vec![cache_ip, listen])?;
    for name in [
        "api.steampowered.com",
        "store.epicgames.com",
        "level3.blizzard.com",
    ] {
        let r = upstream.lookup(name).await.map(|ips| format!("{ips:?}"));
        rep.check(name, r);
    }

    if cfg.dns.enabled {
        let dns = SocketAddr::new(connect_ip, cfg.dns.port);
        println!("2. lancache's DNS server at {dns}");
        let cache_ips: Vec<IpAddr> = cfg
            .answer_ips("steam")
            .into_iter()
            .map(IpAddr::V4)
            .collect();
        let r = match ask(dns, "lancache.steamcontent.com").await {
            Err(e) if e.to_string().contains("NXDOMAIN") => Ok(vec![]),
            other => other,
        }
        .map(|ips| {
            if !ips.is_empty() && ips.iter().all(|ip| cache_ips.contains(ip)) {
                format!("points at the cache ({ips:?})")
            } else {
                // Like lancache-dns, lookups from the cache machine itself get real answers.
                format!(
                    "DNS server answers (this machine gets the real address {ips:?}, as with \
                     lancache-dns). From another PC run: nslookup lancache.steamcontent.com {cache_ip}"
                )
            }
        });
        rep.check("lancache.steamcontent.com", r);
        for name in [
            "api.steampowered.com",
            "login.steampowered.com",
            "store.epicgames.com",
            "www.microsoft.com",
        ] {
            let r = ask(dns, name).await.and_then(|ips| {
                if ips.contains(&cache_ip) {
                    bail!("points at the cache, but it should be forwarded")
                } else {
                    Ok(format!("forwarded, {} answer(s)", ips.len()))
                }
            });
            rep.check(name, r);
        }
    }

    if cfg.http.enabled {
        let http = SocketAddr::new(connect_ip, cfg.http.port);
        println!("3. lancache's HTTP cache at {http}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .resolve("lancache.steamcontent.com", http)
            .resolve("cdn1.epicgames.com", http)
            .build()?;
        let port = if cfg.http.port == 80 {
            String::new()
        } else {
            format!(":{}", cfg.http.port)
        };
        let r = async {
            let resp = client
                .get(format!(
                    "http://lancache.steamcontent.com{port}/lancache-heartbeat"
                ))
                .header("user-agent", "Valve/Steam HTTP Client 1.0")
                .send()
                .await?;
            if resp.status() == 204 && resp.headers().contains_key("x-lancache-processed-by") {
                Ok("answers like a lancache (204)".to_string())
            } else {
                bail!("unexpected reply {}", resp.status())
            }
        }
        .await;
        rep.check("Steam heartbeat", r);
        let r = async {
            let resp = client
                .get(format!("http://cdn1.epicgames.com{port}/"))
                .send()
                .await?;
            let st = resp.status();
            if st == 502 {
                bail!(
                    "the cache could not reach the CDN: {}",
                    resp.text().await.unwrap_or_default().trim()
                )
            }
            Ok(format!("CDN answered {st} through the cache"))
        }
        .await;
        rep.check("Fetch through the cache to Epic's CDN", r);
    }

    if cfg.https_passthrough.enabled {
        let https = SocketAddr::new(connect_ip, cfg.https_passthrough.port);
        println!("4. lancache's HTTPS pass-through at {https}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .resolve("download.epicgames.com", https)
            .build()?;
        let port = if cfg.https_passthrough.port == 443 {
            String::new()
        } else {
            format!(":{}", cfg.https_passthrough.port)
        };
        let r = async {
            let resp = client
                .get(format!("https://download.epicgames.com{port}/"))
                .send()
                .await?;
            Ok::<_, anyhow::Error>(format!("real server answered {} over HTTPS", resp.status()))
        }
        .await;
        rep.check("download.epicgames.com over HTTPS", r);
    }

    println!();
    if rep.failures == 0 {
        println!("All checks passed. If a PC still has trouble, check that PC's DNS settings.");
        Ok(())
    } else {
        bail!("{} check(s) failed; see above", rep.failures)
    }
}
