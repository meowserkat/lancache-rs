# Changelog

All notable changes to this project are documented here.
Versions follow `0.0.x` while the project is pre-release: every step on the
roadmap bumps the patch number and gets a `v0.0.x` git tag.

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
