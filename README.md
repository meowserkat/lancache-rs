# lancache-rs

A LAN party download cache for **Steam, Epic, Battle.net and Windows Update**, written in Rust.
One program, runs on **Ubuntu Linux** and **Windows**.

The first PC to download a game pulls it from the internet. Every PC after that gets it from
the cache at LAN speed.

It behaves like [lancache](https://lancache.net/) (monolithic + lancache-dns); see
[docs/lancache-compatibility.md](docs/lancache-compatibility.md) for a line-by-line
comparison. It is inspired by [lancache](https://lancache.net/) ([lancachenet on GitHub](https://github.com/lancachenet)),
which builds the same idea from nginx, shell scripts and Docker on Linux. lancache-rs puts
the pieces into one binary that also runs on Windows, with no Docker needed.

## How it works

| Part | Port | What it does |
|---|---|---|
| DNS server | 53 | Answers the download hostnames of supported services with the cache's IP, using the community [cache-domains](https://github.com/uklans/cache-domains) lists. Forwards everything else to your normal DNS (`upstream_dns`). |
| Caching proxy | 80 | Launchers download over plain HTTP. Each file is stored on disk in 1 MiB slices; slices already stored are served from disk, missing ones are fetched once from the real CDN, even when many PCs ask at the same time. |
| HTTPS pass-through | 443 | HTTPS can't be cached, so connections to cached hostnames are passed to the real server unchanged (logins, manifests). |
| Admin page | 9581 (localhost) | Live dashboard at `http://127.0.0.1:9581/`, styled after Netdata: per-second charts of traffic served from cache vs pulled from the internet, gauges, per-service split, recent requests, DNS activity, system details and past sessions (each run of the cache, with totals and bandwidth over time, kept in `<cache_dir>/sessions/`). JSON at `/api/stats`, `/api/series?seconds=N`, `/api/requests`, `/api/system` and `/api/sessions`. |

Services covered are whatever cache-domains lists (27 services at the time of writing),
including `steam`, `epicgames`, `blizzard` (Battle.net), `wsus` (Windows Update), `riot`,
`origin` (EA), `uplay` (Ubisoft), `xboxlive`, `rockstar` and `nintendo`. You can limit them with `enabled_services` / `disabled_services`.

## Quick start

1. Give the cache machine a fixed LAN IP (for example `192.168.1.10`) and a big disk.
2. Download the latest release from the
   [Releases page](https://github.com/meowserkat/lancache-rs/releases): `lancache.exe` for
   Windows (no installer, nothing else needed) or the `linux-x64.tar.gz` for Ubuntu 22.04+.
   Or build it yourself with `cargo build --release`.
3. Write a config file:
   ```sh
   lancache example-config > lancache.toml   # then set cache_ip
   lancache --config lancache.toml check-config
   ```
   Once it is running, `lancache --config lancache.toml diagnose` checks every part and
   explains anything that fails.
4. Run it:
   - **Ubuntu:** `sudo lancache --config lancache.toml run`, or install it as a service (below).
   - **Windows:** from an Administrator prompt, `lancache.exe --config lancache.toml run`.
5. Point your LAN at it: set the **DNS server handed out by your router's DHCP** to the cache IP
   (only the cache IP, no secondary). PCs pick it up when they reconnect or run
   `ipconfig /renew`.

See [docs/lan-party-checklist.md](docs/lan-party-checklist.md) for the night-of checklist.

## Running as a service

**Ubuntu (systemd):**
```sh
sudo install -m 755 target/release/lancache /usr/local/bin/lancache
sudo mkdir -p /etc/lancache && sudo cp lancache.toml /etc/lancache/lancache.toml
sudo lancache --config /etc/lancache/lancache.toml service install
journalctl -u lancache -f
```
The unit ([dist/lancache.service](dist/lancache.service)) runs as an unprivileged user with
only the right to bind ports below 1024, and stores the cache in `/var/cache/lancache`. If
you use another `cache_dir`, add it with `sudo systemctl edit lancache`
(`[Service]` `ReadWritePaths=/your/dir`).

**Windows** (Administrator prompt):
```bat
mkdir C:\ProgramData\lancache
copy lancache.toml C:\ProgramData\lancache\lancache.toml
lancache.exe --config C:\ProgramData\lancache\lancache.toml service install
```
This installs an auto-start service, allows it through Windows Firewall and starts it. Logs go
to `C:\ProgramData\lancache\lancache.log`. Remove it with `lancache.exe service uninstall`.

## Ports already in use?

lancache-rs tells you what is likely holding the port. The usual suspects:

- **Ubuntu, port 53:** `systemd-resolved`. Keep `listen_ip` set to the LAN IP (the default)
  rather than `0.0.0.0`, or set `DNSStubListener=no` in `/etc/systemd/resolved.conf`.
- **Windows, port 80:** the HTTP.sys driver (IIS / World Wide Web Publishing, BranchCache and
  others). Check with `netsh http show servicestate`, then stop the service, for example
  `net stop W3SVC`.
- **Windows, port 53:** Internet Connection Sharing or Hyper-V's Default Switch.

## Configuration

`lancache example-config` prints every option with comments. The important ones:

| Option | Default | Meaning |
|---|---|---|
| `cache_ip` | (required) | This machine's LAN IP. |
| `upstream_dns` | `8.8.8.8`, `8.8.4.4` | Real DNS servers (lancache's UPSTREAM_DNS). Must not be the cache itself. |
| `cache_dir` | `/var/cache/lancache` or `C:\ProgramData\lancache\cache` | Where downloads are stored. |
| `cache_max_size_gb` | `1000` | Least recently used downloads are removed past this (CACHE_DISK_SIZE). |
| `cache_min_free_gb` | `10` | Free disk space to keep (MIN_FREE_DISK). |
| `access_log` | `<cache_dir>/logs/access.log` | lancache-format access log, one line per request. To also print every request in the console, set the environment variable `RUST_LOG=info,lancache::access=debug`. |
| `dns.answer_ips` | `cache_ip` | IPs given out for cached names (LANCACHE_IP). |
| `cache_domains.enabled_services` | all | Only cache these services. |
| `stats.listen` | `127.0.0.1:9581` | Admin page. `0.0.0.0:9581` opens it to the LAN; `""` turns it off. |

Logging detail can be raised with `LANCACHE_LOG=debug`.

## Development

```sh
cargo test        # unit and end-to-end tests (fake CDN, fake DNS)
cargo clippy --all-targets -- -D warnings
```
CI builds and tests on Ubuntu and Windows for every push.

To publish a release: bump `version` in `Cargo.toml` and the CHANGELOG, push, then on GitHub
choose **Releases > Draft a new release**, create tag `vX.Y.Z` (matching `Cargo.toml`) on
`main`, and publish. The Release workflow builds the Windows and Ubuntu downloads and
attaches them to the release.

## Status

Pre-release, versioned `0.0.x`. See [CHANGELOG.md](CHANGELOG.md).

## License

MIT
