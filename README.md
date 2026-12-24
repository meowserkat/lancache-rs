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
| Admin page | 9581 (localhost) | Live dashboard at `http://127.0.0.1:9581/`, built with [Evil Charts](https://evilcharts.com/) and [Board UI](https://www.boardui.com/), dark or light: per-second charts of traffic served from cache vs pulled from the internet, gauges, per-service split, recent requests, DNS activity, system details and past sessions (each run of the cache, with totals and bandwidth over time, kept in `<cache_dir>/sessions/`). Time ranges from 5 minutes to 168 hours, and an admin login for the settings and for seeing which PC downloaded what. JSON at `/api/stats`, `/api/series?seconds=N` (add `&step=60` for per-minute data, up to a week), `/api/requests`, `/api/system` and `/api/sessions`. |

Services covered are whatever cache-domains lists (27 services at the time of writing),
including `steam`, `epicgames`, `blizzard` (Battle.net), `wsus` (Windows Update), `riot`,
`origin` (EA), `uplay` (Ubisoft), `xboxlive`, `rockstar` and `nintendo`. You can limit them with `enabled_services` / `disabled_services`.

## Quick start

You need one PC to be the cache: Windows 10/11 or Ubuntu 22.04+, wired to your network,
with a big disk (an SSD is best).

### 1. Install it

**Windows:** [download lancache-rs-setup.exe](https://github.com/meowserkat/claude-projects/releases/download/lancache-rs-latest/lancache-rs-setup.exe), run it and click **Next** until it
finishes. It installs lancache as a service that starts with Windows, allows it through the
firewall, finds this PC's network address and opens the dashboard. Windows may warn that the
app is from an unknown publisher: click **More info > Run anyway**.

**Ubuntu / Linux:** [download lancache-rs-linux-x64.tar.gz](https://github.com/meowserkat/claude-projects/releases/download/lancache-rs-latest/lancache-rs-linux-x64.tar.gz), then in a terminal:
```sh
tar xzf lancache-rs-linux-x64.tar.gz
sudo ./lancache-rs-v*-linux-x64/install.sh
```

Both print the cache's IP address when they finish, for example `192.168.1.10`.
To upgrade later, run the newer installer the same way; your settings are kept.

### 2. Point your network at it

In your router's settings, find the **DHCP / LAN** page and set the **DNS server** it hands
out to the cache's IP, with no second DNS server. While you're there, give the cache PC a
**fixed address** (often called a DHCP reservation) so its IP never changes.

Then on each gaming PC, reconnect to the network (or run `ipconfig /renew` on Windows).

### 3. Check it works

Open the dashboard on the cache PC: **http://127.0.0.1:9581/** (on Windows there's also a
*lancache dashboard* shortcut in the Start menu). Start a game download on one PC: it shows
up as traffic **from internet**. Download the same game on a second PC: it comes **from
cache**, at your network's full speed.

If something doesn't work, run `lancache diagnose` on the cache PC (Windows: Start menu >
*Check lancache*). It tests each part and says what to fix. See also the
[LAN party checklist](docs/lan-party-checklist.md).

### Admin login

Open the dashboard on the cache PC, click **Log in** and choose an admin password. The first
password can only be set on the cache PC itself; without a browser there, use
`sudo lancache set-password`. The same command replaces a forgotten password.

Once logged in you can:

- see which PC downloaded what. Without a login, client addresses, hostnames and URLs are not
  sent to the browser at all, and downloads from hosts that aren't on the lists show as `other`.
- change the **cache folder**, the **upstream DNS servers**, the **cache IP** and the
  **listening address**. Changes are checked first, apply without a restart and don't cut off
  downloads in progress. Games already stored stay in the old folder.

On Linux the service may only write to its own folders. To use another disk, first run
`sudo lancache allow-folder /mnt/games/lancache` (this restarts the service), then pick that
folder on the admin page.

### Settings and removing it

- Settings file: `C:\ProgramData\lancache\lancache.toml` (Windows, Start menu > *Edit
  settings*) or `/etc/lancache/lancache.toml` (Linux). Restart the service after a change:
  `sc stop lancache && sc start lancache` (Windows, as Administrator) or
  `sudo systemctl restart lancache`. A setting changed on the admin page replaces the one in
  this file until you edit that setting here.
- Logs: `C:\ProgramData\lancache\lancache.log`, or `journalctl -u lancache -f`.
- Remove: *Add or remove programs > lancache-rs* on Windows, or
  `sudo ./uninstall.sh` on Linux. Downloaded games stay in the cache folder until you delete it.

## Manual setup

Prefer to do it by hand? `lancache example-config > lancache.toml`, set `cache_ip`, check it
with `lancache --config lancache.toml check-config`, then either run it in a terminal
(`sudo lancache --config lancache.toml run`, or an Administrator prompt on Windows) or install
the service with `lancache --config lancache.toml service install`. `lancache setup --ip
<address>` does the config and the service in one go.

The Linux service ([dist/lancache.service](dist/lancache.service)) runs as an unprivileged
user that may only bind ports below 1024, and stores the cache in `/var/cache/lancache`. To
use another `cache_dir`, run `sudo lancache allow-folder /your/dir` first.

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
| `access_log` | `<cache_dir>/logs/access.log` | lancache-format access log, one line per request. To also print every request in the console, set the environment variable `LANCACHE_LOG=info,lancache::access=debug`. |
| `dns.answer_ips` | `cache_ip` | IPs given out for cached names (LANCACHE_IP). |
| `cache_domains.enabled_services` | all | Only cache these services. |
| `stats.listen` | `127.0.0.1:9581` | Admin page. `0.0.0.0:9581` opens it to the LAN; `""` turns it off. |
| `lan_only` | `true` | Only answer PCs with private (LAN) addresses, so the cache can't be abused as an open DNS server or proxy from the internet. |

Logging detail can be raised with `LANCACHE_LOG=debug`.

## Development

```sh
cargo test        # unit and end-to-end tests (fake CDN, fake DNS)
cargo clippy --all-targets -- -D warnings
```
CI builds and tests on Ubuntu and Windows for every change.

To publish a release: bump `version` in `lancache-rs/Cargo.toml`, add a CHANGELOG section for
it and merge to `main`. The [lancache-rs release](../.github/workflows/lancache-rs-release.yml)
workflow tests and builds it, then publishes `lancache-rs-vX.Y.Z` and updates
`lancache-rs-latest` with the Windows installer and `.zip`, the Linux `.tar.gz` and
`SHA256SUMS.txt`.

## Security

- The cache only answers PCs on private networks (`lan_only`). Don't forward ports 53, 80
  or 443 to it from the internet.
- The admin page listens on this machine only (`127.0.0.1`), and refuses requests that don't
  use an IP address, `localhost` or the machine's own name, so a web page can't read it
  through DNS rebinding. If you open it to the LAN, anyone there can see traffic figures, but
  client addresses, hostnames, URLs and the settings need the admin login.
- The admin password is stored as an Argon2id hash. After 5 wrong passwords an address has to
  wait, longer each time. A login ends after 12 hours without use.
- The admin page is plain HTTP. On a network with people you don't trust, log in on the cache
  PC itself (or through an SSH tunnel), so nobody can listen in on the password.
- HTTPS is never decrypted: it is passed through untouched.
- As with lancache, Steam downloads from any CDN host share one cache entry per file; Steam
  checks every chunk it receives, so a bad copy can't be installed.
- CI runs `cargo audit` against the RustSec advisory database on every change.

## Status

Pre-release, versioned `0.0.x`. See [CHANGELOG.md](CHANGELOG.md).

## Changing the admin page

The admin page is a small React app in [`dashboard/`](dashboard/). It is built into one file,
`src/dashboard.html`, which is kept in git, so building lancache-rs itself needs no Node.js.
After a change:

```
cd dashboard
npm ci
npm run build
```

`npm run dev` shows changes live, using the data of a cache that runs on the same machine.

## License

MIT
