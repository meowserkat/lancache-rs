# lancache-rs

A LAN party download cache for Steam, Epic, Battle.net and Windows Update,
written in Rust. It runs as a single program on **Ubuntu Linux** and **Windows**.

The first PC to download a game pulls it from the internet; every PC after that
gets it from the cache at LAN speed.

It is inspired by [lancache](https://lancache.net/) ([lancachenet](https://github.com/lancachenet)),
which builds the same idea from nginx, shell scripts and Docker containers on Linux.
lancache-rs puts the pieces into one binary that also runs on Windows.

## How it works

1. **DNS.** Point your LAN's DHCP DNS at the cache box. lancache-rs answers the
   download hostnames of supported services with its own IP address (using the
   community [cache-domains](https://github.com/uklans/cache-domains) lists) and
   forwards every other lookup to your normal DNS.
2. **Caching HTTP proxy.** Game launchers fetch content over plain HTTP from those
   hostnames. lancache-rs serves it from disk when it has it, or fetches it from the
   real CDN, stores it in chunks, and serves it.
3. **HTTPS pass-through.** HTTPS traffic to those hostnames is passed through
   untouched, since it can't be cached.

## Status

Pre-release, versioned `0.0.x`. See [CHANGELOG.md](CHANGELOG.md).

| Version | Milestone |
|---|---|
| v0.0.1 | Repo, project skeleton, CI on Ubuntu and Windows |
| v0.0.2 | DNS server with cache-domains support |
| v0.0.3+ | Caching proxy: Steam first, then Epic, Battle.net, Windows Update |
| up to v0.0.9 | Config file, systemd and Windows service, stats, LAN party checklist |

## Build

```sh
cargo build --release
./target/release/lancache --version
```

## License

MIT
