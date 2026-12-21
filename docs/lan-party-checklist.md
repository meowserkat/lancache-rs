# LAN party checklist

## A week before

- [ ] Cache machine has a fixed IP on the LAN and a fast disk (SSD or NVMe is best; one
      spinning disk becomes the bottleneck with many PCs).
- [ ] Wired gigabit (or faster) from the cache machine to the main switch.
- [ ] `lancache check-config` passes and lists the services you expect.
- [ ] The service is installed and starts on boot (`systemctl status lancache`, or
      `sc query lancache` on Windows).
- [ ] **Pre-fill the cache:** on one PC that uses the cache, install the games everyone will
      play. Each byte downloaded once is served from the cache afterwards.
      Check the admin page: open http://127.0.0.1:9581/ on the cache machine.

## Setting up on the night

- [ ] Router DHCP hands out **only** the cache IP as DNS. No second DNS server, or PCs will
      sometimes skip the cache.
- [ ] Guests' PCs pick up the new DNS: reconnect, or `ipconfig /renew` on Windows.
- [ ] PCs with a hard-coded DNS (8.8.8.8, 1.1.1.1) or "DNS over HTTPS" in the browser/OS
      bypass the cache; set them to automatic.

## Checking it works

From a guest PC:

```bat
nslookup lancache.steamcontent.com
```
should answer with the cache IP. Then start a download and look at the cache machine's log
(`journalctl -u lancache -f`, or `C:\ProgramData\lancache\lancache.log`): you should see
`caching new download` lines, and later downloads of the same game show up as hits on the
stats page.

Steam shows its download source in *Steam > Settings > Downloads*; with the cache working,
the second PC's download speed should be close to your LAN speed.

## Troubleshooting

First run `lancache --config <your config> diagnose` on the cache machine: it checks
upstream DNS, lancache's DNS, the HTTP cache and HTTPS pass-through and says what fails.

| Symptom | Likely cause |
|---|---|
| `nslookup` doesn't return the cache IP | PC isn't using the cache for DNS (see above). |
| lancache won't start: port 53/80/443 in use | See "Ports already in use?" in the README. |
| Downloads fail with 502 | The cache can't reach the internet or `upstream_dns`; check the log. |
| Cache fills the disk | Lower `cache_max_size_gb`; cleanup runs every 10 minutes. |
| One service shouldn't be cached | Add it to `cache_domains.disabled_services`. |
