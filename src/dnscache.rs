//! A small cache of upstream DNS answers.
//!
//! lancache-dns runs bind, which caches every answer it forwards. Without a cache, every PC at
//! a LAN party asking for the same name would cost a round trip to the internet.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::dns::Question;

/// Most answers kept; the whole cache is dropped when it fills (cheap and rare).
const MAX_ENTRIES: usize = 20_000;
/// Longest time an answer is kept, whatever its TTL says.
const MAX_TTL: u32 = 3600;
/// How long NXDOMAIN and empty answers are kept.
const NEGATIVE_TTL: u32 = 60;
const TYPE_OPT: u16 = 41;
const TYPE_SOA: u16 = 6;

struct Entry {
    resp: Vec<u8>,
    /// Offsets of every record's TTL field, so served copies count down.
    ttl_offsets: Vec<usize>,
    stored: Instant,
    expires: Instant,
}

#[derive(Default)]
pub struct DnsCache {
    entries: Mutex<HashMap<Vec<u8>, Entry>>,
}

/// Key for a query, or `None` if it must not be cached (EDNS options such as cookies are
/// per client, so those queries always go upstream).
pub fn key(pkt: &[u8], q: &Question, tcp: bool) -> Option<Vec<u8>> {
    let an = u16::from_be_bytes([pkt[6], pkt[7]]);
    let ns = u16::from_be_bytes([pkt[8], pkt[9]]);
    let ar = u16::from_be_bytes([pkt[10], pkt[11]]);
    if an != 0 || ns != 0 || ar > 1 {
        return None;
    }
    let mut k = Vec::with_capacity(q.end + 12);
    k.push(tcp as u8);
    k.push(pkt[2] & 0x01); // RD
    k.push(pkt[3] & 0x10); // CD
    k.extend(pkt[12..q.end].iter().map(|b| b.to_ascii_lowercase()));
    if ar == 1 {
        // Only a bare OPT record: root name, type 41, then class/ttl and an empty rdata.
        let opt = pkt.get(q.end..)?;
        if opt.len() != 11 || opt[0] != 0 || u16::from_be_bytes([opt[1], opt[2]]) != TYPE_OPT {
            return None;
        }
        if opt[9] != 0 || opt[10] != 0 {
            return None;
        }
        k.extend_from_slice(&opt[3..9]); // UDP size, extended rcode, version, DO flag
    }
    Some(k)
}

fn skip_name(p: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *p.get(pos)? as usize;
        if len & 0xc0 == 0xc0 {
            return Some(pos + 2);
        }
        if len & 0xc0 != 0 {
            return None;
        }
        pos += 1 + len;
        if len == 0 {
            return Some(pos);
        }
    }
}

/// Find each record's TTL and work out how long the answer may be kept.
fn inspect(resp: &[u8]) -> Option<(Vec<usize>, u32)> {
    if resp.len() < 12 || resp[2] & 0x02 != 0 {
        return None; // truncated
    }
    let rcode = resp[3] & 0x0f;
    if rcode != 0 && rcode != 3 {
        return None; // SERVFAIL, REFUSED and so on are not cached
    }
    let qd = u16::from_be_bytes([resp[4], resp[5]]);
    let an = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let ns = u16::from_be_bytes([resp[8], resp[9]]) as usize;
    let ar = u16::from_be_bytes([resp[10], resp[11]]) as usize;
    if qd != 1 {
        return None;
    }
    let mut pos = skip_name(resp, 12)? + 4;
    let mut offsets = Vec::new();
    let mut min_ttl = u32::MAX;
    let mut soa_ttl = None;
    for i in 0..an + ns + ar {
        pos = skip_name(resp, pos)?;
        let rtype = u16::from_be_bytes([*resp.get(pos)?, *resp.get(pos + 1)?]);
        let ttl_at = pos + 4;
        let ttl = u32::from_be_bytes(resp.get(ttl_at..ttl_at + 4)?.try_into().ok()?);
        let rdlen = u16::from_be_bytes([*resp.get(pos + 8)?, *resp.get(pos + 9)?]) as usize;
        pos += 10 + rdlen;
        if pos > resp.len() {
            return None;
        }
        if rtype == TYPE_OPT {
            continue; // its "TTL" holds flags
        }
        offsets.push(ttl_at);
        if i < an {
            min_ttl = min_ttl.min(ttl);
        } else if rtype == TYPE_SOA && i < an + ns {
            soa_ttl = Some(ttl);
        }
    }
    let keep = if an == 0 || rcode == 3 {
        soa_ttl.unwrap_or(NEGATIVE_TTL).min(NEGATIVE_TTL)
    } else {
        min_ttl.min(MAX_TTL)
    };
    (keep > 0).then_some((offsets, keep))
}

impl DnsCache {
    /// A cached answer for `pkt`, with the client's ID and question and TTLs counted down.
    pub fn get(&self, key: &[u8], pkt: &[u8], q: &Question) -> Option<Vec<u8>> {
        let mut entries = self.entries.lock().unwrap();
        let e = entries.get(key)?;
        let now = Instant::now();
        if now >= e.expires {
            entries.remove(key);
            return None;
        }
        let age = now.duration_since(e.stored).as_secs() as u32;
        let mut out = e.resp.clone();
        let offsets = e.ttl_offsets.clone();
        drop(entries);
        out[0..2].copy_from_slice(&pkt[0..2]);
        // The client's own spelling of the name (some resolvers randomise case).
        if out.len() >= q.end {
            out[12..q.end].copy_from_slice(&pkt[12..q.end]);
        }
        for at in offsets {
            let ttl = u32::from_be_bytes(out[at..at + 4].try_into().ok()?);
            out[at..at + 4].copy_from_slice(&ttl.saturating_sub(age).to_be_bytes());
        }
        Some(out)
    }

    pub fn put(&self, key: Vec<u8>, resp: &[u8]) {
        let Some((ttl_offsets, keep)) = inspect(resp) else {
            return;
        };
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap();
        if entries.len() >= MAX_ENTRIES {
            entries.retain(|_, e| e.expires > now);
            if entries.len() >= MAX_ENTRIES {
                entries.clear();
            }
        }
        entries.insert(
            key,
            Entry {
                resp: resp.to_vec(),
                ttl_offsets,
                stored: now,
                expires: now + Duration::from_secs(keep as u64),
            },
        );
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::parse_query;
    use crate::dns::tests::query;

    fn answer(q: &[u8], ttl: u32) -> Vec<u8> {
        let mut r = q.to_vec();
        r[2] |= 0x80;
        r[3] = 0x80;
        r[7] = 1; // one answer
        r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1]);
        r.extend_from_slice(&ttl.to_be_bytes());
        r.extend_from_slice(&[0, 4, 1, 2, 3, 4]);
        r
    }

    #[test]
    fn caches_and_rewrites() {
        let c = DnsCache::default();
        let q1 = query(1, "Example.com", 1);
        let p1 = parse_query(&q1).unwrap();
        let k1 = key(&q1, &p1, false).unwrap();
        assert!(c.get(&k1, &q1, &p1).is_none());
        c.put(k1.clone(), &answer(&q1, 300));
        let q2 = query(77, "example.COM", 1);
        let p2 = parse_query(&q2).unwrap();
        let k2 = key(&q2, &p2, false).unwrap();
        assert_eq!(k1, k2, "names are matched without case");
        let r = c.get(&k2, &q2, &p2).unwrap();
        assert_eq!(&r[0..2], &77u16.to_be_bytes());
        assert_eq!(&r[12..p2.end], &q2[12..p2.end], "client's spelling kept");
        assert_eq!(&r[r.len() - 10..r.len() - 6], &300u32.to_be_bytes());
        // Over TCP and for other types the key differs.
        assert_ne!(key(&q2, &p2, true).unwrap(), k2);
        let q3 = query(1, "example.com", 28);
        assert_ne!(key(&q3, &parse_query(&q3).unwrap(), false).unwrap(), k2);
    }

    #[test]
    fn skips_truncated_failed_and_zero_ttl() {
        let c = DnsCache::default();
        let q = query(1, "a.com", 1);
        let p = parse_query(&q).unwrap();
        let k = key(&q, &p, false).unwrap();
        let mut tc = answer(&q, 300);
        tc[2] |= 0x02;
        c.put(k.clone(), &tc);
        let mut fail = answer(&q, 300);
        fail[3] = 0x82;
        c.put(k.clone(), &fail);
        c.put(k.clone(), &answer(&q, 0));
        assert!(c.is_empty());
    }

    #[test]
    fn edns_options_are_not_cached() {
        let mut q = query(1, "a.com", 1);
        q[11] = 1;
        let p = parse_query(&q).unwrap();
        let mut bare = q.clone();
        bare.extend_from_slice(&[0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        assert!(key(&bare, &p, false).is_some());
        let mut cookie = q.clone();
        cookie.extend_from_slice(&[0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 12]);
        cookie.extend_from_slice(&[0, 10, 0, 8, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(key(&cookie, &p, false).is_none());
    }
}
