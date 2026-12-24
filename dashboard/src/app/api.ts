import { useCallback, useEffect, useRef, useState } from "react";

export interface Sample {
  t: number;
  cache_bytes: number;
  internet_bytes: number;
  bypass_bytes: number;
  https_bytes: number;
  requests: number;
  dns_cached: number;
  dns_forwarded: number;
  dns_cache_hits: number;
  active_requests: number;
}

export interface Stats {
  version: string;
  uptime_secs: number;
  dns_cached_answers: number;
  dns_forwarded: number;
  dns_cache_hits: number;
  http_requests: number;
  https_connections: number;
  active_requests: number;
  hit_bytes: number;
  miss_bytes: number;
  bypass_bytes: number;
  https_bytes: number;
  hit_ratio: number;
  cache_size_bytes: number;
  services: Record<string, { hit_bytes: number; miss_bytes: number; requests: number }>;
}

export interface RequestRow {
  t: number;
  client: string;
  service: string;
  method: string;
  host: string;
  path: string;
  status: number;
  cache: string;
  bytes: number;
  ms: number;
}

export interface SystemInfo {
  version: string;
  hostname: string;
  os: string;
  cache_ip: string;
  listen_ip: string;
  upstream_dns: string[];
  cache_dir: string;
  cache_max_bytes: number;
  cache_min_free_bytes: number;
  disk_free_bytes: number | null;
  slice_size_bytes: number;
  services: string[];
  hostnames: number;
  dns: boolean;
  http: boolean;
  https_passthrough: boolean;
}

export interface Session {
  id: string;
  started: number;
  last_update: number;
  ended: number | null;
  version: string;
  cache_bytes: number;
  internet_bytes: number;
  cache_peak: number;
  internet_peak: number;
  current: boolean;
}

export interface Minute {
  t: number;
  cache_bytes: number;
  internet_bytes: number;
}

export interface SessionDetail extends Session {
  minutes: Minute[];
}

async function getJSON<T>(url: string): Promise<T> {
  const r = await fetch(url, { cache: "no-store" });
  if (!r.ok) throw new Error(String(r.status));
  return r.json() as Promise<T>;
}

/** Runs `fn` now and then every `ms`, never two at a time, until `on` is false. */
function usePoll(fn: () => Promise<void>, ms: number, on: boolean) {
  useEffect(() => {
    if (!on) return;
    let busy = false;
    const run = async () => {
      if (busy) return;
      busy = true;
      try {
        await fn();
      } finally {
        busy = false;
      }
    };
    void run();
    const id = setInterval(run, ms);
    return () => clearInterval(id);
  }, [fn, ms, on]);
}

/** Traffic, totals and requests every second. Only new samples are fetched once the window is full. */
export function useLive(windowSecs: number, on: boolean) {
  const [data, setData] = useState<{ series: Sample[]; stats: Stats; requests: RequestRow[] } | null>(null);
  const [failed, setFailed] = useState(false);
  const kept = useRef<{ window: number; series: Sample[] }>({ window: 0, series: [] });

  const load = useCallback(async () => {
    try {
      const old = kept.current.window === windowSecs ? kept.current.series : [];
      const last = old.at(-1)?.t ?? 0;
      const want = old.length ? Math.min(windowSecs, Math.max(5, Math.floor(Date.now() / 1000) - last + 5)) : windowSecs;
      const [fresh, stats, requests] = await Promise.all([
        getJSON<Sample[]>(`api/series?seconds=${want}`),
        getJSON<Stats>("api/stats"),
        getJSON<RequestRow[]>("api/requests"),
      ]);
      const series = want === windowSecs ? fresh : [...old, ...fresh.filter((s) => s.t > last)].slice(-windowSecs);
      kept.current = { window: windowSecs, series };
      setData({ series, stats, requests });
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }, [windowSecs]);

  usePoll(load, 1000, on);
  return { data, failed };
}

/** Any other endpoint, polled. Errors are left to the banner that `useLive` drives. */
export function usePolled<T>(url: string | null, ms: number, on: boolean): T | null {
  const [state, setState] = useState<{ url: string; value: T } | null>(null);
  const load = useCallback(async () => {
    if (!url) return;
    try {
      const value = await getJSON<T>(url);
      setState({ url, value });
    } catch {
      // Keep showing what was loaded before.
    }
  }, [url]);
  usePoll(load, ms, on && url !== null);
  return state?.value ?? null;
}
