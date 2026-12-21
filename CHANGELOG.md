# Changelog

All notable changes to this project are documented here.
Versions follow `0.0.x` while the project is pre-release: every step on the
roadmap bumps the patch number and gets a `v0.0.x` git tag.

## [0.0.8] - 2026-12-21

### Fixed
- Steam's cache check (`/lancache-heartbeat`) is now answered for every hostname, as
  lancache does. Before, Steam's check on `lancache.steamcontent.com` was sent to the
  internet and failed, so Steam reported no connection and downloads timed out.
- Hosts outside cache-domains are proxied and cached under their own name instead of being
  refused, matching lancache.
- HTTPS pass-through no longer refuses hostnames outside cache-domains, so clients using
  Encrypted Client Hello keep working.
- DNS forwarding asks all `upstream_dns` servers at once and uses the first answer, so one
  slow or blocked server no longer delays every lookup by 3 seconds.

### Added
- `lancache diagnose`: checks upstream DNS, lancache's DNS, the HTTP cache and HTTPS
  pass-through on a running cache and says what fails and why.
- A request log line for every HTTP request (`lancache::access`), and warnings with the full
  cause when DNS forwarding, a CDN fetch or HTTPS pass-through fails.
- Loop protection: requests are marked with `X-LanCache-Processed-By`; a request that comes
  back to the cache gets `508 Loop Detected`.
- `/server-status` (used by Steam) is never cached.

## [0.0.7] - 2026-12-21

### Added
- Admin web page with a live dashboard (bytes from cache vs internet, hit rate, cache size,
  per-service table). JSON stays available at `/api/stats`.
- Downloads on the GitHub Releases page: a standalone `lancache.exe` (and a zip with docs and
  an example config) for Windows, and a `.tar.gz` for Ubuntu 22.04 and newer.

### Changed
- The admin page moved to port **9581** (`stats.listen`, default `127.0.0.1:9581`).
- `lancache.exe` no longer needs the Visual C++ Redistributable.

## [0.0.6] - 2026-12-21

### Added
- `lancache service install` / `uninstall`: a systemd unit on Ubuntu (unprivileged user
  with permission to bind low ports), and an auto-start Windows service with a Windows
  Firewall rule. Windows service logs go to `lancache.log` next to the config file.
- `docs/lan-party-checklist.md`: before, during and troubleshooting.
- README rewritten with quick start, service setup and port-conflict help.

## [0.0.5] - 2026-12-21

### Added
- Cache size limit (`cache_max_size_gb`): checked at startup and every 10 minutes; the least
  recently used downloads are removed until the cache is under 90% of the limit. Temp files
  left by a crash are cleaned up.
- Stats page (JSON) at `stats.listen`, default `http://127.0.0.1:8081/`: bytes served from
  cache and from the internet per service, hit ratio, cache size, DNS counts.
- A stats summary in the log every `stats.log_interval_secs` (default 5 minutes).

## [0.0.4] - 2026-12-21

### Added
- HTTPS pass-through on port 443. The hostname is read from the TLS ClientHello (SNI) and
  the connection is passed to the real server unchanged, so logins and manifests on cached
  hostnames keep working. Hostnames outside cache-domains are refused.

## [0.0.3] - 2026-12-21

### Added
- Caching HTTP proxy on port 80 for every cache-domains service (Steam, Epic, Battle.net,
  Windows Update and the rest). Downloads are stored on disk in 1 MiB slices, so range
  requests, resumed downloads and several PCs share one copy.
- Only one PC fetches each slice from the internet; the others wait and read it from disk.
- Steam clients are recognized by their user agent, like lancache does.
- Query strings (CDN auth tokens) are left out of the cache key.
- CDNs that ignore Range requests are streamed to the client and stored at the same time.
- Error replies and replies without a length pass through uncached.
- Upstream lookups use `upstream_dns` directly and refuse to loop back to the cache.
- `/lancache-heartbeat` on the cache IP answers 204.

 - 2026-12-21

### Added
- DNS server (UDP and TCP). Hostnames from the cache-domains lists are answered with the
  cache's IP; everything else is forwarded to `upstream_dns`. AAAA queries for cached
  names get an empty answer so clients use IPv4 and reach the cache.
- cache-domains loading: downloaded from GitHub at startup and saved for offline use, or
  read from a local copy (`cache_domains.path`). Services can be enabled or disabled.
- TOML config file (`lancache example-config`, `lancache check-config`).
- Clear hints when a port is already in use (systemd-resolved, HTTP.sys, and so on).

## [0.0.1] - 2026-12-21

### Added
- Project skeleton: `lancache` binary with `--help` and `--version`.
- CI on Ubuntu and Windows (fmt, clippy, tests, release build).
- README with goals and roadmap.
