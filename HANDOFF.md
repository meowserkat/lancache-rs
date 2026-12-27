# lancache-rs handoff

> Moved to `meowserkat/lancache-rs`. The project is now the repository root; any `lancache-rs/` paths and `claude-projects` references below are from before the move.

Written 2026-12-26 from the "LANCACHE" project chat, updated after testing on the cache PC. [README.md](README.md) covers install and
settings, and [CHANGELOG.md](CHANGELOG.md) covers every version. This file covers why things are
the way they are, and what's left.

**Goal:** one Rust program for Windows and Ubuntu that does what [lancache.net](https://lancache.net/)
does, so Steam, Epic, Battle.net and Windows updates download once per LAN party.
**Use:** events of up to a week, behind a firewall, with many untrusted guest PCs using it for all their DNS.
**Repo:** `meowserkat/claude-projects` (private), folder `lancache-rs/`. The older
`meowserkat/lancache-rs` repo is retired: its code and history moved here at 0.0.14.

## Current status

- **0.0.18 is released** (2026-12-25), with a Windows installer and Linux download, and runs on the cache PC.
- CI passes on Windows and Ubuntu: format, lint, tests, `cargo audit`, and a check that the built dashboard matches its source.
- **Confirmed on the Windows cache PC:**
  - Steam: one PC downloaded Party Animals through the cache, and repeat downloads came from cache
    (on versions before 0.0.17).
  - Epic's CDN: a 264 MB file fetched over HTTP with curl was stored, served from cache and matched
    Epic's copy.
  - The Windows installer, and the service coming back after a reboot (0.0.17): ready in about
    12 seconds with its settings, admin password and stored files intact.
  - Upgrading to 0.0.18 with the installer: about 8 seconds offline, everything kept, and
    `lancache diagnose` passes. 8 slow downloads took it to 60 MB of memory, and Windows is set to
    restart it after a crash.
  - Admin settings: a bad DNS server was refused. Changing the upstream DNS order and the cache folder
    applied without a restart, and a running download finished correctly.
- **Not confirmed:**
  - A game downloaded with the Epic launcher. If it uses HTTPS, it passes through and isn't cached.
  - A second PC getting a game from cache. All Steam downloads so far came from one PC.
  - Changing the cache IP or listening address on the admin page.
  - Any version as an installed service on Linux. 0.0.18 passes its tests there on CI.
  - The service restarting after a real crash. Only the setting was checked.
- The automated tests use a simulated CDN and DNS server, not real ones.

## What 0.0.18 fixed

- Whole files were read into memory for PCs slower than the disk, because of hyper's `pipeline_flush`.
  That also made **Active downloads** drop to 0 early. It is off now. To keep the speed on Windows,
  `ClientStream` in `src/net.rs` uses a 4 MB send buffer and 128 KiB writes. Measured on one PC
  against 0.0.17: six downloads at once are the same (about 34 Gbit/s), but a single one drops from
  about 14 to 3.5 Gbit/s. That only matters on 10 Gbit/s networks. More prefetch, a bigger buffer or
  smaller writes didn't clearly help. Speed on Linux wasn't measured.
- `access.log` and the request list record the bytes sent, when the request ends. `HIT` or `MISS` is
  still about the first slice only, as in lancache, so measure savings with the dashboard's totals.
- Windows restarts the service after a crash: after 5 and 10 seconds, then every minute.
  `sc.exe qfailure lancache` shows the setting.

## Architecture decisions

| Decision | Why / what to keep in mind |
|---|---|
| One Rust binary, no nginx or Docker | Has to run on Windows as well as Ubuntu. |
| Match lancache.net's behaviour | It is known to work. Check [docs/lancache-compatibility.md](docs/lancache-compatibility.md) before changing DNS or proxy behaviour. |
| DNS answers cached hostnames with the cache's IP and forwards the rest | Hostnames come from the community cache-domains lists. Upstream answers are cached. The cache IP must be private or Steam ignores it. |
| `/lancache-heartbeat` is answered on every hostname | Steam uses it to detect the cache. Not doing this was the likely 0.0.7 failure. |
| Files are stored in 1 MiB slices, each fetched once | Supports resumed downloads and many PCs asking at the same time. |
| HTTPS is passed through, never decrypted | Logins and manifests keep working, but HTTPS downloads aren't cached. |
| Dashboard is React (Evil Charts, Board UI) built into `src/dashboard.html` | Building the Rust program needs no Node.js. Never edit that file by hand: edit `dashboard/`, run `npm ci` and `npm run build`, and commit both. |
| Dashboard on port 9581, open only on the cache PC by default | It is plain HTTP, so log in only from the cache PC. |
| Client IPs, hostnames and URLs are sent only to a logged-in admin | Hidden on the server, not just in the page. The password is stored as an Argon2id hash. |
| Admin settings are saved separately from `lancache.toml` | Keeps the file's comments. An admin change wins until that setting is edited in the file. Changing the cache folder doesn't move stored games. |
| A session is one run of the cache, start to stop | The last 100 are kept, plus a week of history. |
| Console times are local; `access.log` keeps lancache's format | Existing lancache log tools can still read it. |

## Accepted risks

Reviewed on 2026-12-24 with guests treated as untrusted. Anthony accepted these as normal for a lancache:

- Any client can use the cache as a web proxy, including to internal devices.
- There is no per-client limit on downloads, and uploads of up to 16 MiB each are held in memory.
- A client can plant bad Steam cache entries. Steam checks each chunk, so they can't install.
- The Windows service runs as LocalSystem.

Checking that DNS replies match the question was the one fix requested (0.0.16). Don't forward ports 53, 80 or 443 from the internet.

## Next steps

1. Set up the router: hand out only the cache's IP as DNS (it handed out itself when checked), and
   reserve the cache PC's address, which comes from DHCP.
2. Install a small Epic game with the launcher on a PC that uses the cache, then again on a second PC.
   The second should show as **from cache**. Do the same with a Steam game. Don't use the cache PC:
   it always gets the real addresses, so its downloads skip the cache.
   If it fails, run `lancache diagnose` and check the last 20 lines of `<cache_dir>/logs/access.log`.
3. Before an event, finish [docs/lan-party-checklist.md](docs/lan-party-checklist.md). The cache PC's own
   items pass. Still to do: the router (step 1), pre-filling the games, and a check from a guest PC.
   Only Party Animals and Banana are stored so far.
4. Optional hardening: limit the proxy to known download hosts, stream uploads, and add per-client limits.

## Working rules

- Versions are `0.0.x`. To release, bump `version` in `Cargo.toml` (and `Cargo.lock`), add a
  CHANGELOG section and merge to `main`. `.github/workflows/lancache-rs-release.yml` publishes it.
- Clippy on Windows misses code that only builds for Linux, so wait for CI before merging.
- Before a pull request: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Changes must not slow down or alter caching, which is the server's main job.
