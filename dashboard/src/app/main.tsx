import { StrictMode, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  RiArrowUpDownLine,
  RiCloudLine,
  RiDownloadLine,
  RiErrorWarningLine,
  RiFlashlightLine,
  RiPauseLine,
  RiPlayLine,
  RiTimeLine,
} from "@remixicon/react";
import { ThemeToggle } from "@/components/application/theme/theme-toggle";
import { SegmentedControl, SegmentedControlItem } from "@/components/base/segmented-control/segmented-control";
import { AdminPanel, LoginButton } from "./admin";
import { MAX_SECONDS, useLive, useMinutes, usePolled, type AdminStatus, type Minute, type Sample, type Session, type SessionDetail, type SystemInfo } from "./api";
import "./app.css";
import type { Domain } from "./buckets";
import { Gauge, TimeChart, type Series } from "./charts";
import { clock, dateTime, fmtBytes, fmtDuration, fmtNum, fmtRate, rateUnit, rateValue, type Units } from "./format";
import { Select } from "./form";
import { Sidebar } from "./nav";
import { Card, RequestsTable, Section, ServicesTable, sessionEnd, SessionsTable, StatTile, SystemPanel } from "./panels";

const HOUR = 3600;
const WINDOWS = [
  { secs: 300, label: "Last 5 min" },
  { secs: 900, label: "Last 15 min" },
  ...[1, 3, 6, 12, 24, 48, 72, 168].map((h) => ({ secs: h * HOUR, label: `Last ${h} hr` })),
];

const TRAFFIC: Series<Sample>[] = [
  { key: "cache", label: "From cache", tone: "cache", read: (s) => s.cache_bytes, peak: (s) => s.cache_peak },
  { key: "internet", label: "From internet", tone: "internet", read: (s) => s.internet_bytes, peak: (s) => s.internet_peak, below: true },
];
const INTERNET: Series<Sample>[] = [
  {
    key: "misses",
    label: "Cache misses",
    tone: "internet",
    read: (s) => Math.max(0, s.internet_bytes - s.bypass_bytes - s.https_bytes),
  },
  { key: "uncached", label: "Not cacheable", tone: "other", read: (s) => s.bypass_bytes + s.https_bytes },
];
const REQUESTS: Series<Sample>[] = [{ key: "requests", label: "Requests", tone: "cache", read: (s) => s.requests }];
const DNS: Series<Sample>[] = [
  { key: "pointed", label: "Pointed at cache", tone: "cache", read: (s) => s.dns_cached },
  { key: "forwarded", label: "Forwarded upstream", tone: "internet", read: (s) => s.dns_forwarded },
  { key: "memory", label: "From DNS memory", tone: "other", read: (s) => s.dns_cache_hits },
];
const SESSION: Series<Minute>[] = [
  { key: "cache", label: "From cache", tone: "cache", read: (m) => m.cache_bytes / 60 },
  { key: "internet", label: "From internet", tone: "internet", read: (m) => m.internet_bytes / 60, below: true },
];

const mean = (samples: Sample[], secs: number, read: (s: Sample) => number) => {
  const last = samples.slice(-secs);
  return last.length ? last.reduce((a, s) => a + read(s), 0) / last.length : 0;
};

/** A setting kept in the browser. */
function useSaved(key: string, initial: string) {
  const [value, setValue] = useState(() => {
    try {
      return localStorage.getItem(key) ?? initial;
    } catch {
      return initial;
    }
  });
  const save = (next: string) => {
    setValue(next);
    try {
      localStorage.setItem(key, next);
    } catch {
      // Still works for this visit.
    }
  };
  return [value, save] as const;
}

function App() {
  const [savedUnits, setUnits] = useSaved("lc-units", "bits");
  const [savedWindow, setWindow] = useSaved("lc-window", "300");
  const [live, setLive] = useState(true);
  const units: Units = savedUnits === "bytes" ? "bytes" : "bits";
  const windowSecs = WINDOWS.find((w) => String(w.secs) === savedWindow)?.secs ?? 300;

  const long = windowSecs > MAX_SECONDS;
  // The current speed always comes from the seconds.
  const { data, failed } = useLive(long ? 300 : windowSecs, live);
  const minutes = useMinutes(windowSecs, live);
  const [changes, setChanges] = useState(0);
  const sys = usePolled<SystemInfo>(`api/system?${changes}`, 30_000, live);
  const [logins, setLogins] = useState(0);
  const status = usePolled<AdminStatus>(`api/admin?${logins}`, 15_000, true);
  const admin = status?.logged_in ?? false;
  const onLogin = () => {
    setLogins((n) => n + 1);
    // Fetches the request list again, with or without the PCs.
    setLive(true);
  };
  const sessions = usePolled<Session[]>("api/sessions", 5_000, live);

  const seconds = data?.series ?? [];
  const series = long ? minutes : seconds;
  const step = long ? 60 : 1;
  const now = seconds.at(-1)?.t ?? Math.floor(Date.now() / 1000);
  const lastT = now - (now % step);
  const domain = useMemo<Domain>(() => ({ t0: lastT - windowSecs + step, t1: lastT, step }), [lastT, windowSecs, step]);
  const scale = useMemo(() => (v: number) => rateValue(v, units), [units]);

  return (
    <div className="mx-auto flex max-w-[1680px] gap-6 p-3">
      <Sidebar version={data?.stats.version} />
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="sticky top-0 z-30 -mx-3 flex flex-wrap items-center gap-2 bg-background-full/85 px-3 py-3 backdrop-blur-md">
          <div className="me-auto min-w-0">
            <h1 className="truncate text-headline-semibold text-text-primary">{sys?.hostname ?? "lancache-rs"}</h1>
            <p className="truncate text-body-2-regular text-text-secondary">{sys ? `Cache at ${sys.cache_ip}` : "Connecting"}</p>
          </div>
          <SegmentedControl
            aria-label="Units for transfer rates"
            selectedKeys={[units]}
            onSelectionChange={(keys) => setUnits(String([...keys][0]))}
          >
            <SegmentedControlItem id="bits">Mbit/s</SegmentedControlItem>
            <SegmentedControlItem id="bytes">MB/s</SegmentedControlItem>
          </SegmentedControl>
          <Select aria-label="Time shown in the charts" className="h-9 bg-background-secondary-default" value={String(windowSecs)} onChange={setWindow}>
            {WINDOWS.map((w) => (
              <option key={w.secs} value={w.secs}>
                {w.label}
              </option>
            ))}
          </Select>
          <button
            type="button"
            title="Pause or resume live updates"
            onClick={() => setLive(!live)}
            className="inline-flex h-9 cursor-pointer items-center gap-1.5 rounded-2lg bg-background-secondary-default px-3 text-body-medium text-text-primary outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring"
          >
            {live ? <RiPauseLine className="size-4" aria-hidden /> : <RiPlayLine className="size-4" aria-hidden />}
            {live ? "Live" : "Paused"}
          </button>
          <LoginButton admin={admin} onChange={onLogin} />
          <ThemeToggle appearance="segmented" />
        </header>

        <main className="flex flex-col gap-10 pt-3 pb-10">
          {failed && (
            <p role="alert" className="flex items-center gap-2 rounded-2xl bg-status-rose-background px-4 py-3 text-body-medium text-status-rose-text">
              <RiErrorWarningLine className="size-5 shrink-0" aria-hidden />
              Can't reach the cache. Is lancache still running?
            </p>
          )}
          {data && (
            <>
              <Overview seconds={seconds} series={series} stats={data.stats} sys={sys} units={units} />
              <Traffic series={series} domain={domain} units={units} scale={scale} />
              <Section
                id="internet"
                title="From the internet"
                intro="Cache misses are downloads being stored as they arrive, so the next PC gets them from cache. Not cacheable is HTTPS (logins, store pages, launcher updates) and HTTP that lancache never stores."
              >
                <TimeChart title="Internet traffic by kind" unit={rateUnit(units)} samples={series} domain={domain} series={INTERNET} scale={scale} height={220} />
              </Section>
              <Section id="services" title="Services" intro="Each game service since the cache started.">
                <ServicesTable services={data.stats.services} />
              </Section>
              <Sessions sessions={sessions ?? []} units={units} scale={scale} live={live} />
              <Section id="requests" title="Requests">
                <TimeChart title="HTTP requests" unit="requests/s" samples={series} domain={domain} series={REQUESTS} kind="bars" height={200} />
                <RequestsTable requests={data.requests} admin={admin} />
              </Section>
              <Section
                id="dns"
                title="DNS"
                intro="Pointed at cache are game download names answered with this cache's IP. Everything else goes to the upstream DNS servers. Repeat lookups are answered from memory until they expire."
              >
                <TimeChart title="DNS answers" unit="queries/s" samples={series} domain={domain} series={DNS} height={220} />
              </Section>
              <Section id="system" title="System">
                {sys && <SystemPanel sys={sys} stats={data.stats} />}
              </Section>
              <Section id="admin" title="Admin">
                <AdminPanel status={status} onLogin={onLogin} onSaved={() => setChanges((n) => n + 1)} />
              </Section>
            </>
          )}
        </main>
      </div>
    </div>
  );
}

function Overview({ seconds, series, stats, sys, units }: { seconds: Sample[]; series: Sample[]; stats: NonNullable<ReturnType<typeof useLive>["data"]>["stats"]; sys: SystemInfo | null; units: Units }) {
  const cacheNow = mean(seconds, 3, (s) => s.cache_bytes);
  const internetNow = mean(seconds, 3, (s) => s.internet_bytes);
  const peak = [...series, ...seconds].reduce((a, s) => Math.max(a, s.cache_peak ?? s.cache_bytes, s.internet_peak ?? s.internet_bytes), 1);
  const answered = stats.hit_bytes + stats.miss_bytes > 0;
  const [used, usedUnit] = fmtBytes(stats.cache_size_bytes).split(" ");
  return (
    <Section
      id="overview"
      title="Overview"
      intro="From cache is served from this machine's disk at LAN speed. From internet is what the cache had to download."
    >
      <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
        <Gauge title="From cache" tone="cache" value={cacheNow} max={peak} text={fmtNum(rateValue(cacheNow, units))} unit={rateUnit(units)} sub={`Full is the peak, ${fmtRate(peak, units)}`} />
        <Gauge title="From internet" tone="internet" value={internetNow} max={peak} text={fmtNum(rateValue(internetNow, units))} unit={rateUnit(units)} sub="Same scale as from cache" />
        <Gauge title="Cache hit ratio" tone="cache" value={stats.hit_ratio} max={1} text={answered ? `${(stats.hit_ratio * 100).toFixed(1)}%` : "-"} unit="of game data" sub="Since the cache started" />
        <Gauge
          title="Cache disk used"
          tone="other"
          value={stats.cache_size_bytes}
          max={sys?.cache_max_bytes ?? 0}
          text={`${used} ${usedUnit}`}
          unit={sys ? `of ${fmtBytes(sys.cache_max_bytes)}` : ""}
          sub={sys?.disk_free_bytes != null ? `${fmtBytes(sys.disk_free_bytes)} free on disk` : ""}
        />
      </div>
      <div className="grid grid-cols-2 gap-4 md:grid-cols-3 xl:grid-cols-5">
        <StatTile icon={RiFlashlightLine} label="Served from cache" value={fmtBytes(stats.hit_bytes)} note="Since start" />
        <StatTile icon={RiCloudLine} label="Pulled from internet" value={fmtBytes(stats.miss_bytes + stats.bypass_bytes + stats.https_bytes)} note="Since start, all kinds" />
        <StatTile icon={RiDownloadLine} label="Active downloads" value={String(stats.active_requests)} note="HTTP requests in progress" />
        <StatTile icon={RiArrowUpDownLine} label="HTTP requests" value={stats.http_requests.toLocaleString()} note={`${fmtNum(mean(seconds, 10, (s) => s.requests))} per second now`} />
        <StatTile icon={RiTimeLine} label="Uptime" value={fmtDuration(stats.uptime_secs)} note={`Version ${stats.version}`} />
      </div>
    </Section>
  );
}

const smallButton =
  "cursor-pointer rounded-2lg border border-separator-border px-3 py-1.5 text-body-medium text-text-secondary outline-none hover:bg-background-secondary-hover hover:text-text-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring";

function Traffic({ series, domain, units, scale }: { series: Sample[]; domain: Domain; units: Units; scale: (v: number) => number }) {
  const [asTable, setAsTable] = useState(false);
  const total = (read: (s: Sample) => number) => fmtBytes(series.reduce((a, s) => a + read(s) * (s.secs ?? 1), 0));
  return (
    <Section id="traffic" title="Traffic" intro="From cache is above the line, from internet below it, on the same scale. Hover for exact values, or click a name to hide it.">
      <TimeChart
        title="Cache vs internet"
        unit={rateUnit(units)}
        samples={series}
        domain={domain}
        series={TRAFFIC}
        scale={scale}
        height={340}
        actions={
          <button type="button" className={smallButton} onClick={() => setAsTable(!asTable)}>
            {asTable ? "Show as chart" : "Show as table"}
          </button>
        }
        footer={`In this window: ${total((s) => s.cache_bytes)} from cache, ${total((s) => s.internet_bytes)} from internet.`}
        instead={
          asTable ? (
            <div className="lc-scroll max-h-85">
              <table className="bui-table bui-table-sm">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th className="text-end!">From cache</th>
                    <th className="text-end!">From internet</th>
                  </tr>
                </thead>
                <tbody className="tabular-nums">
                  {series.slice(-120).reverse().map((s) => (
                    <tr key={s.t}>
                      <td>{domain.step > 1 ? dateTime(s.t) : clock(s.t)}</td>
                      <td className="text-end!">{fmtRate(s.cache_bytes, units)}</td>
                      <td className="text-end!">{fmtRate(s.internet_bytes, units)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : undefined
        }
      />
    </Section>
  );
}

function Sessions({ sessions, units, scale, live }: { sessions: Session[]; units: Units; scale: (v: number) => number; live: boolean }) {
  const [picked, setPicked] = useState<string | null>(null);
  const selected = picked ?? sessions.find((s) => s.current)?.id ?? sessions[0]?.id ?? null;
  const detail = usePolled<SessionDetail>(selected && `api/sessions/${encodeURIComponent(selected)}`, 10_000, live);
  const domain = useMemo<Domain | null>(() => {
    if (!detail) return null;
    const t0 = detail.started - (detail.started % 60);
    const end = sessionEnd(detail);
    return { t0, t1: Math.max(t0 + 60, end - (end % 60)), step: 60 };
  }, [detail]);
  return (
    <Section
      id="sessions"
      title="Sessions"
      intro="A session is one run of the cache, from when it starts to when it stops. The last 100 are kept in the cache folder. Click a session to see its bandwidth over time."
    >
      <SessionsTable sessions={sessions} selected={selected} onSelect={setPicked} units={units} />
      {detail && domain ? (
        <TimeChart
          key={detail.id}
          title={detail.current ? "This session" : `Session of ${dateTime(detail.started)}`}
          unit={rateUnit(units)}
          samples={detail.minutes}
          domain={domain}
          series={SESSION}
          scale={scale}
          height={300}
          footer={`Downloaded ${fmtBytes(detail.internet_bytes)} from the internet, served ${fmtBytes(detail.cache_bytes)} from cache. Busiest second: ${fmtRate(detail.cache_peak, units)} from cache, ${fmtRate(detail.internet_peak, units)} from internet.`}
        />
      ) : (
        sessions.length > 0 && <Card className="h-80">{null}</Card>
      )}
    </Section>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
