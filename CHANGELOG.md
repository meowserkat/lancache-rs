# Changelog

All notable changes to this project are documented here.
Versions follow `0.0.x` while the project is pre-release: every step on the
roadmap bumps the patch number and gets a `v0.0.x` git tag.

## [0.0.19] - 2026-12-27

### Fixed
- Cleanup no longer deletes a game just because it was first used shortly after a restart.
- If a download can't be saved (cache drive unplugged, full or read-only), PCs still get it.
- Windows: other users of the cache PC can no longer add files to the lancache data folder.
  Changing `lancache.toml` needs an Administrator.
- A request is logged as `HIT` only if the first piece it asks for is already stored.
- If publishing stops halfway, running it again restores the "latest" download.

## [0.0.18] - 2026-12-25

### Fixed
- Downloads no longer pile up in memory. When a PC downloaded more slowly than the cache could
  read, the cache read the rest of the file into memory, so a few slow PCs with big games could
  use all of it: 8 slow downloads of a 264 MB file took 2 GB, and now take under 50 MB.
  Several downloads at once are as fast as before. A single one on Windows now reaches about
  3.5 Gbit/s in tests (it was about 14), still more than a 2.5 Gbit/s network can carry.
- **Active downloads** on the dashboard counts a download until it has been sent. It dropped
  to 0 early, because of the problem above.
- `access.log` and the request list show the bytes that were sent. They showed the full size
  even if the download was cut off. As in lancache, a request is now listed when it ends.
- Windows restarts the lancache service if it crashes or stops with an error, as Linux already
  did. Run the new installer to turn this on.

## [0.0.17] - 2026-12-24

### Added
- Admin login. Client addresses, hostnames and URLs are only shown, and only sent, to a
  logged-in admin. The first password is set on the cache PC itself, on the admin page or with
  `lancache set-password`.
- Settings on the admin page: cache folder, upstream DNS servers, cache IP and listening
  address. They apply without a restart and without cutting off downloads, and a change that
  doesn't work is undone.
- `lancache allow-folder <folder>` (Linux) lets the service keep its cache on another disk.

### Changed
- The time range is a drop-down list: 5 min, 15 min, 1, 3, 6, 12, 24, 48, 72 and 168 hr. The
  dashboard's history now covers a week and survives a restart.

### Security
- The admin page refuses requests that come through the cache itself, for example by a
  redirect from a web server.

## [0.0.16] - 2026-12-24

### Changed
- Forwarded DNS replies are now accepted only when their question matches the name and type
  that was asked. Before, a reply was trusted on its transaction id and source address alone,
  so an attacker sharing the LAN segment could race the real server with a forged answer and
  poison the resolver cache for every client. The check runs only on the forwarding path
  (names that aren't cached), so cached lookups and downloads are unaffected.

## [0.0.15] - 2026-12-24

### Changed
- New look for the admin page, built with [Evil Charts](https://evilcharts.com/) and
  [Board UI](https://www.boardui.com/): new gauges, charts, cards and tables, a sidebar with
  icons, and a light theme next to the dark one. It shows the same information as before,
  past points on the graphs still never change, and it still loads nothing from the internet.
- Each graph shows its current, average and highest value above it. Click a name to hide it.
- The admin page now fits phone screens.

### Added
- `THIRD-PARTY-LICENSES.txt` in the downloads, for the software the admin page is built with.

## [0.0.14] - 2026-12-23

### Changed
- lancache-rs now lives in the `lancache-rs/` folder of
  [claude-projects](https://github.com/meowserkat/lancache-rs). Releases are named
  `lancache-rs-vX.Y.Z`, and `lancache-rs-latest` always holds the newest
  `lancache-rs-setup.exe`. No change to the program itself.

## [0.0.13] - 2026-12-23

### Changed
- Console and `lancache.log` times are now in this machine's local time, as
  `2026-12-22 18:24:43.527` (they were UTC, `2026-12-22T18:24:43.527123Z`). `access.log`
  keeps lancache's format so lancache log tools can still read it.

## [0.0.12] - 2026-12-22

### Added
- One-click install. Windows: `lancache-rs-v…-windows-setup.exe` installs the program and
  the service, opens the firewall, writes a config with this PC's LAN address and opens the
  dashboard; running a newer installer upgrades in place and keeps settings. It adds Start
  menu shortcuts (dashboard, diagnose, settings) and a normal uninstaller. Linux: the
  `.tar.gz` has `install.sh` and `uninstall.sh`.
- `lancache setup [--ip <address>]`: writes a config for this machine if there is none,
  installs and starts the service, and checks that it answers.
- Every version bump pushed to `main` publishes a GitHub Release automatically, with the
  installer, the downloads, `SHA256SUMS.txt` and the CHANGELOG notes.
- CI runs `cargo audit` (RustSec) on every push.

### Security
- `lan_only` (default on): DNS, HTTP and HTTPS only answer private, loopback, link-local and
  CGNAT addresses, so an exposed cache can't be used as an open resolver or open proxy.
- Host headers must be plain hostnames or IPv4 addresses, so a crafted Host such as
  `a.com@b.com` can't redirect the upstream request.
- HTTP connections that don't finish sending headers within 30 seconds are closed
  (slow-client protection), on the cache and the admin page.
- Admin page: refuses DNS-rebinding requests (Host must be an IP, `localhost` or this
  machine's name), only allows GET/HEAD, and sends no-sniff, no-frame and
  Content-Security-Policy headers.

### Changed
- Smaller, faster release build (thin LTO, one codegen unit, stripped): the Linux binary
  went from 15 MB to 9.7 MB.
- Installing the service again updates it instead of failing, and on Linux restarts it so an
  upgrade takes effect.
- Running `lancache` with no config explains how to set it up; on Windows, a double-clicked
  `lancache.exe` keeps its window open so the message can be read.
- README: new three-step quick start.

### Fixed
- README named the wrong environment variable for logging (`RUST_LOG`); it is `LANCACHE_LOG`.

## [0.0.11] - 2026-12-22

### Added
- Sessions: each run of the cache, from start to stop, is recorded with its total downloaded
  from the internet, total served from cache, peaks and a per-minute bandwidth history. Saved
  to `<cache_dir>/sessions/` every minute and at shutdown; the last 100 are kept. New
  Sessions section on the dashboard and `/api/sessions`, `/api/sessions/<id>`.
- `systemctl stop` (SIGTERM) now shuts down cleanly on Linux, like Ctrl+C.

### Fixed
- Dashboard charts: past points no longer change every second. Samples are grouped into
  clock-aligned time slots, so each point keeps its value as new data arrives.
- Dashboard menu: the highlighted item is now the section at the top of the screen.

## [0.0.10] - 2026-12-22

### Added
- New admin dashboard on port 9581, styled after Netdata: dark layout with a section menu,
  Live/Paused, a 5 min / 15 min / 1 hour window and Mbit/s or MB/s.
  - Gauges for current speed from cache and from internet, hit ratio and cache disk use.
  - A per-second chart with traffic from cache above the line and from internet below it,
    with hover values, a Last/Mean/Max legend and a table view.
  - Internet traffic split into cache misses and traffic that is never cached (HTTPS and
    bypassed HTTP), per-service table, request rate, the last 200 requests, DNS activity
    and system details.
- `/api/series`, `/api/requests` and `/api/system` for the dashboard.
- HTTPS pass-through and uncached HTTP bytes are now counted as internet traffic.

### Changed (speed, checked against lancache)
- DNS answers from upstream are cached for their TTL, as bind does in lancache-dns. Repeat
  lookups from every PC no longer go to the internet.
- HTTP pipelining: replies to pipelined Steam requests are sent together.
- Download metadata is kept in memory, and the last-used time is written at most every 10
  minutes, so a cache hit no longer costs extra disk reads and writes.
- The cache size is tracked as downloads are stored. The whole cache folder is only walked at
  startup, every 6 hours, or when a limit is reached, instead of every minute.
- access.log is buffered and written once a second; per-request console lines moved to debug
  level (the Windows console is slow). access.log still has every request.

## [0.0.9] - 2026-12-21

Full pass to behave like lancache.net (monolithic + lancache-dns). See
[docs/lancache-compatibility.md](docs/lancache-compatibility.md).

### Changed
- DNS answers now have lancache-dns's shape: a CNAME to `<service>.cache.lancache.net` plus
  A records (TTL 600). Lookups from the cache's own IP are passed through, as with
  lancache-dns.
- `cache_ip` (and any other answer IP) must be a private address, as lancache-dns requires.
- ETag is hidden from clients (lancache's Battle.net fix).
- CDN redirects are followed by the cache and the result cached under the original URL.
- Downloads continue when a client disconnects, and a slice another request has been
  fetching for 2 minutes may be fetched again (nginx's lock age).
- CDN errors and 404s are retried on another CDN server, up to 3 tries.
- CDN lookups are IPv4 only; default `upstream_dns` is now 8.8.8.8 and 8.8.4.4.
- The cache size limit is checked every minute.

### Added
- `dns.answer_ips` (LANCACHE_IP), `[dns.service_ips]` (<SERVICE>CACHE_IP) and
  `dns.passthru_ips` (PASSTHRU_IPS).
- `cache_min_free_gb` (MIN_FREE_DISK, default 10).
- lancache-format `access.log` (default `<cache_dir>/logs/access.log`).
- lancache's never-cache rules: League of Legends release listings, Guild Wars 2
  `/latest64`, WSUS certificate files, `?nocache=1`.
- `/lancache-whoami`, `X-Real-IP`/`X-Forwarded-For` to the CDN, `X-Upstream-Cache-Status`.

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

## [0.0.2] - 2026-12-21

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
