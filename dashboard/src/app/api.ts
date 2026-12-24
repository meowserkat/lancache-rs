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
  /** Per-minute samples only: seconds recorded, and the busiest one. */
  secs?: number;
  cache_peak?: number;
  internet_peak?: number;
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
  /** Which PC, and what it asked for: only sent to a logged-in admin. */
  client?: string;
  service: string;
  method: string;
  host?: string;
  path?: string;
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

export interface AdminStatus {
  logged_in: boolean;
  password_set: boolean;
  /** No password yet, and this browser runs on the cache machine. */
  can_set_password: boolean;
}

export interface Settings {
  cache_dir: string;
  upstream_dns: string[];
  cache_ip: string;
  listen_ip: string | null;
}

export interface SettingsInfo {
  current: Settings;
  /** The values in lancache.toml. */
  file: Settings;
  local_ips: string[];
}

/** Sends JSON. Throws an Error with the server's explanation if it is refused. */
export async function postJSON<T>(url: string, body: unknown): Promise<T> {
  let r: Response;
  try {
    r = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  } catch {
    throw new Error("Can't reach the cache.");
  }
  const reply = await r.json().catch(() => ({}));
  if (!r.ok) {
    const text = String(reply.error ?? `Error ${r.status}`);
    throw new Error(`${text[0].toUpperCase()}${text.slice(1)}${/[.!?]$/.test(text) ? "" : "."}`);
  }
  return reply as T;
}

export async function getJSON<T>(url: string): Promise<T> {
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

/** Longest time range that is shown per second. Longer ones are shown per minute. */
export const MAX_SECONDS = 3600;

/** Activity per minute, for time ranges over an hour. Values are averages per second. */
export function useMinutes(windowSecs: number, on: boolean): Sample[] {
  const [minutes, setMinutes] = useState<Sample[]>([]);
  const kept = useRef<{ window: number; minutes: Sample[] }>({ window: 0, minutes: [] });
  const load = useCallback(async () => {
    try {
      const old = kept.current.window === windowSecs ? kept.current.minutes : [];
      const last = old.at(-1)?.t;
      const want = last ? Math.min(windowSecs, Math.max(180, Math.floor(Date.now() / 1000) - last + 120)) : windowSecs;
      const fresh = (await getJSON<Sample[]>(`api/series?seconds=${want}&step=60`)).map((m) => {
        const n = m.secs || 1;
        return {
          ...m,
          cache_bytes: m.cache_bytes / n,
          internet_bytes: m.internet_bytes / n,
          bypass_bytes: m.bypass_bytes / n,
          https_bytes: m.https_bytes / n,
          requests: m.requests / n,
          dns_cached: m.dns_cached / n,
          dns_forwarded: m.dns_forwarded / n,
          dns_cache_hits: m.dns_cache_hits / n,
        };
      });
      // The last minute was still being filled, so newer copies replace what is there.
      const from = fresh[0]?.t ?? Infinity;
      const all = [...old.filter((m) => m.t < from), ...fresh].slice(-windowSecs / 60);
      kept.current = { window: windowSecs, minutes: all };
      setMinutes(all);
    } catch {
      // Keep showing what was loaded before.
    }
  }, [windowSecs]);
  usePoll(load, 10_000, on && windowSecs > MAX_SECONDS);
  return minutes;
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
