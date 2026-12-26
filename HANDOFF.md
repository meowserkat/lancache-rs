# lancache-rs handoff

Written 2026-12-26 from the "LANCACHE" project chat. [README.md](README.md) covers install and
settings, and [CHANGELOG.md](CHANGELOG.md) covers every version. This file covers why things are
the way they are, and what's left.

**Goal:** one Rust program for Windows and Ubuntu that does what [lancache.net](https://lancache.net/)
does, so Steam, Epic, Battle.net and Windows updates download once per LAN party.
**Use:** events of up to a week, behind a firewall, with many untrusted guest PCs using it for all their DNS.
**Repo:** `meowserkat/claude-projects` (private), folder `lancache-rs/`. The older
`meowserkat/lancache-rs` repo is retired: its code and history moved here at 0.0.14.

## Current status

- **0.0.17 is released** (2026-12-25), with a Windows installer and Linux download. No open lancache-rs pull requests.
- CI passes on Windows and Ubuntu: format, lint, tests, `cargo audit`, and a check that the built dashboard matches its source.
- **Not confirmed on real hardware:**
  - Steam and Epic downloads. Both failed in the 0.0.7 test. 0.0.8 and 0.0.9 fixed the likely
    causes, but a working download was never reported back.
  - The Windows installer, and 0.0.17 as an installed service on either system.
- The tests use a simulated CDN and DNS server, not real ones.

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

1. Install 0.0.17 on the cache PC, click **Log in** on http://127.0.0.1:9581/ and set the admin password.
2. Download a Steam game on one PC, then on a second. The second should show as **from cache**. Repeat with Epic.
   If it fails, run `lancache diagnose` and check the last 20 lines of `<cache_dir>/logs/access.log`.
3. Test the admin settings on the installed service, and that it comes back after a reboot.
4. Before an event, follow [docs/lan-party-checklist.md](docs/lan-party-checklist.md), including pre-filling the cache.
5. Optional hardening: limit the proxy to known download hosts, stream uploads, and add per-client limits.
6. Small cleanup: the `## [0.0.2]` heading is missing from CHANGELOG.md (only its date is left).

## Working rules

- Versions are `0.0.x`. To release, bump `version` in `Cargo.toml` (and `Cargo.lock`), add a
  CHANGELOG section and merge to `main`. `.github/workflows/lancache-rs-release.yml` publishes it.
- Before a pull request: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Changes must not slow down or alter caching, which is the server's main job.
