# How lancache-rs matches lancache.net

lancache-rs aims to behave exactly like the official lancache stack
([monolithic](https://github.com/lancachenet/monolithic) +
[lancache-dns](https://github.com/lancachenet/lancache-dns), configured by
[dnstool](https://github.com/lancachenet/dnstool)). This table lists every lancache behaviour
and where lancache-rs implements it.

## DNS (lancache-dns)

| lancache-dns | lancache-rs |
|---|---|
| Hostnames from [cache-domains](https://github.com/uklans/cache-domains) are rewritten with an RPZ zone: `host CNAME <service>.cache.lancache.net`, which has A records for the cache | Same answer shape: CNAME to `<service>.cache.lancache.net` plus A records (`src/dns.rs`) |
| `*.example.com` lines match subdomains only | Same |
| CNAME TTL 60, A record TTL 600 | Same (`dns.ttl`, default 600) |
| `LANCACHE_IP` (one or more IPs, rotated with `rrset-order cyclic`) | `cache_ip`, or `dns.answer_ips` for several IPs, rotated per query |
| `<SERVICE>CACHE_IP` per-service IPs | `[dns.service_ips]` |
| `DISABLE_<SERVICE>=true` | `cache_domains.disabled_services` (or `enabled_services`) |
| Cache IPs must be private (RFC 1918), because Steam, Origin and Riot only use a private cache | Same check at startup |
| Lookups from the cache's own IPs are never rewritten (`rpz-client-ip ... rpz-passthru`) | Same; plus `dns.passthru_ips` = `PASSTHRU_IPS` |
| AAAA and other types for cached names: CNAME only, so clients use IPv4 | Same |
| Everything else forwarded to `UPSTREAM_DNS` (default 8.8.8.8), DNSSEC validation off | Forwarded to `upstream_dns` (default 8.8.8.8, 8.8.4.4), asked in parallel |
| bind caches forwarded answers for their TTL | Same: answers kept in memory for their TTL (at most 1 hour; NXDOMAIN and empty answers 1 minute), TTLs counted down, the client's query ID and spelling kept |
| `CACHE_DOMAINS_REPO`, `NOFETCH` (use stored copy when offline) | `cache_domains.url` / `cache_domains.path`; falls back to the saved copy when offline |

## HTTP cache (monolithic)

| monolithic (nginx) | lancache-rs |
|---|---|
| `$cacheidentifier`: `steam` for user agent `Valve/Steam HTTP Client 1.0`, the cache-domains service for known hosts, otherwise the Host header | Same (`Proxy::identifier`) |
| Cache key `$cacheidentifier$uri$slice_range` (no query string) | Same: service + path + slice |
| `slice 1m` | `http.slice_size_mib = 1` |
| `proxy_cache_valid 200 206` for `CACHE_MAX_AGE` (3560d); 301/302 never cached; errors not cached | Same; objects never expire, only the size/free-space limits remove them |
| `proxy_ignore_headers Expires Cache-Control` | Same (headers ignored) |
| `proxy_cache_lock on`, `proxy_cache_lock_age 2m` (one download per slice; after 2 minutes a second request may fetch) | Same (per-slice lock, 2 minute age) |
| `proxy_ignore_client_abort on` | Same: slice downloads keep going if the client disconnects |
| `proxy_next_upstream error timeout http_404` | Same: error or 404 retried on a fresh connection to another CDN server (up to 3 tries) |
| Upstream 301/302/307 followed internally (the `upstream_redirect` proxy on :3128), final content cached under the original key | Same (redirects followed, up to 10) |
| `proxy_hide_header ETag` ("Battle.net fix") | Same: ETag is never sent to clients |
| `proxy_set_header Host $host`, `X-Real-IP`, `X-Forwarded-For` | Same |
| `resolver UPSTREAM_DNS ipv6=off` | Same: CDN lookups are IPv4 only, via `upstream_dns` |
| Loop detection: `X-LanCache-Processed-By: $hostname` sent upstream; `508` if it comes back | Same |
| `/lancache-heartbeat` answers `204` with `X-LanCache-Processed-By` on any host (Steam uses this) | Same |
| `/lancache-whoami` | Same |
| `/server-status` never cached (Steam) | Same |
| League of Legends `releaselisting_*` and `*version` never cached | Same |
| Guild Wars 2 `/latest64` never cached | Same |
| WSUS `authrootstl.cab`, `pinrulesstl.cab`, `disallowedcertstl.cab` never cached | Same |
| `?nocache=1` bypasses the cache | Same |
| Debug headers `X-Upstream-Cache-Status`, `X-Clacks-Overhead` | Same |
| Access log `/data/logs/access.log` in `cachelog` format | `<cache_dir>/logs/access.log`, same format, written when a request ends, with the bytes sent (`access_log` to change). `HIT` or `MISS` is about the first slice of the request, as with nginx |
| `CACHE_DISK_SIZE` (LRU pruning) | `cache_max_size_gb` |
| `MIN_FREE_DISK` (default 10g) | `cache_min_free_gb` (default 10) |
| `proxy_max_temp_file_size 40960m` | No limit |
| nginx keeps the cache index and LRU order in memory (`keys_zone`) | Download metadata kept in memory; last-used time written to disk at most every 10 minutes per download; cache size tracked as it grows, full disk walk only at startup, every 6 hours, or when a limit is reached |
| HTTP/1.1 keep-alive and pipelining (Steam pipelines chunk requests) | Same |
| `access_log ... buffer` | access.log buffered and written once a second |
| Metrics on :8080 `/nginx_status` | Netdata-style admin dashboard on :9581: live traffic from cache vs from internet, per-service split, request list, DNS. JSON at `/api/stats`, `/api/series`, `/api/requests`, `/api/system` |

## HTTPS (monolithic stream / sniproxy)

| lancache | lancache-rs |
|---|---|
| Port 443 `ssl_preread`, `proxy_pass $ssl_preread_server_name:443` for any SNI | Same: any SNI is passed through untouched |
| `resolver UPSTREAM_DNS ipv6=off` | Same |

## Not carried over

- `CACHE_INDEX_SIZE`, `NGINX_WORKER_PROCESSES`, `WEBUSER`, `LOGFILE_RETENTION`,
  `FORCE_PERMS_CHECK`: nginx/Docker details with no equivalent in a single program.
- `CONFIGHASH`: lancache-rs stores the slice size with each download and ignores downloads made
  with a different slice size instead of refusing to start.
- IPv6: like lancache, IPv6 is not used. Make sure clients cannot get IPv6 DNS servers from
  your router, or they can bypass the cache.
