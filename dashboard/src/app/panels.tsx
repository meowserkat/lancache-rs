import { memo, type ReactNode } from "react";
import type { RemixiconComponentType } from "@remixicon/react";
import { Chip, type ChipColor } from "@/components/base/badges/chip";
import { StatusDot } from "@/components/base/badges/status-dot";
import { Table, TableBody, TableCell, TableColumn, TableHeader, TableRow } from "@/components/base/table/table";
import { cx } from "@/utils/cx";
import type { RequestRow, Session, Stats, SystemInfo } from "./api";
import { Swatch } from "./charts";
import { clock, dateTime, fmtBytes, fmtDuration, fmtRate, type Units } from "./format";

export function Section({ id, title, children, intro }: { id: string; title: string; intro?: ReactNode; children: ReactNode }) {
  return (
    <section id={id} aria-labelledby={`${id}-title`} className="flex scroll-mt-20 flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 id={`${id}-title`} className="text-title-2-semibold text-text-primary">
          {title}
        </h2>
        {intro && <p className="max-w-4xl text-body-regular text-text-secondary">{intro}</p>}
      </div>
      {children}
    </section>
  );
}

export function Card({ title, note, children, className }: { title?: string; note?: string; children: ReactNode; className?: string }) {
  return (
    <div className={cx("min-w-0 overflow-hidden rounded-2xl bg-background-secondary-default", className)}>
      {title && (
        <div className="px-4 pt-4 pb-3">
          <h3 className="text-headline-medium text-text-primary">{title}</h3>
          {note && <p className="text-body-2-regular text-text-secondary">{note}</p>}
        </div>
      )}
      {children}
    </div>
  );
}

function Empty({ children }: { children: ReactNode }) {
  return <p className="px-4 py-10 text-center text-body-regular text-text-secondary">{children}</p>;
}

export function StatTile({ icon: Icon, label, value, note }: { icon: RemixiconComponentType; label: string; value: string; note: string }) {
  return (
    <section className="flex min-w-0 flex-col gap-3 rounded-2xl bg-background-secondary-default p-4">
      <div className="flex items-center gap-2">
        <span className="grid size-8 shrink-0 place-items-center rounded-2lg bg-stat-card-icon-background">
          <Icon className="size-4.5 text-foreground-icon-secondary" aria-hidden />
        </span>
        <p className="min-w-0 text-body-medium text-text-secondary">{label}</p>
      </div>
      <div>
        <p className="text-title-1-medium whitespace-nowrap text-text-primary tabular-nums">{value}</p>
        <p className="text-body-2-regular text-text-secondary tabular-nums">{note}</p>
      </div>
    </section>
  );
}

const right = "text-end! tabular-nums";
const ratio = (hit: number, miss: number) => (hit + miss > 0 ? `${((hit / (hit + miss)) * 100).toFixed(1)}%` : "-");

export function ServicesTable({ services }: { services: Stats["services"] }) {
  const rows = Object.entries(services)
    .map(([name, s]) => ({ name, ...s, total: s.hit_bytes + s.miss_bytes }))
    .sort((a, b) => b.total - a.total);
  if (!rows.length) return <Card><Empty>No game downloads yet. Start a download on a PC that uses this cache for DNS.</Empty></Card>;
  return (
    <Card>
      <Table aria-label="Services">
        <TableHeader>
          <TableColumn isRowHeader>Service</TableColumn>
          <TableColumn className="w-1/3 min-w-44">Cache and internet</TableColumn>
          <TableColumn className={right}>From cache</TableColumn>
          <TableColumn className={right}>From internet</TableColumn>
          <TableColumn className={right}>Hit ratio</TableColumn>
          <TableColumn className={right}>Requests</TableColumn>
        </TableHeader>
        <TableBody>
          {rows.map((s) => (
            <TableRow key={s.name} id={s.name}>
              <TableCell>{s.name}</TableCell>
              <TableCell>
                {/* The two shares, with a gap between them. */}
                <div className="flex h-2 gap-0.5 overflow-hidden rounded-full" title={`${ratio(s.hit_bytes, s.miss_bytes)} from cache`}>
                  {s.hit_bytes > 0 && <span className="rounded-e-xs" style={{ flexGrow: s.hit_bytes, flexBasis: 2, background: "var(--lc-cache)" }} />}
                  {s.miss_bytes > 0 && <span className="rounded-s-xs" style={{ flexGrow: s.miss_bytes, flexBasis: 2, background: "var(--lc-internet)" }} />}
                </div>
              </TableCell>
              <TableCell className={right}>{fmtBytes(s.hit_bytes)}</TableCell>
              <TableCell className={right}>{fmtBytes(s.miss_bytes)}</TableCell>
              <TableCell className={right}>{ratio(s.hit_bytes, s.miss_bytes)}</TableCell>
              <TableCell className={right}>{s.requests.toLocaleString()}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      <p className="flex flex-wrap gap-x-4 border-t border-separator-border px-4 py-2.5 text-body-2-regular text-text-secondary">
        <span className="flex items-center gap-1.5"><Swatch tone="cache" /> From cache</span>
        <span className="flex items-center gap-1.5"><Swatch tone="internet" /> From internet</span>
      </p>
    </Card>
  );
}

export const sessionEnd = (s: Session) => (s.current ? Math.floor(Date.now() / 1000) : (s.ended ?? s.last_update));

export function SessionsTable({
  sessions,
  selected,
  onSelect,
  units,
}: {
  sessions: Session[];
  selected: string | null;
  onSelect: (id: string) => void;
  units: Units;
}) {
  if (!sessions.length) return <Card><Empty>No sessions yet.</Empty></Card>;
  return (
    <Card>
      <Table aria-label="Sessions" containerClassName="lc-scroll max-h-80" onRowAction={(key) => onSelect(String(key))}>
        <TableHeader>
          <TableColumn isRowHeader>Started</TableColumn>
          <TableColumn className={right}>Duration</TableColumn>
          <TableColumn className={right}>Downloaded from internet</TableColumn>
          <TableColumn className={right}>Served from cache</TableColumn>
          <TableColumn className={right}>Hit ratio</TableColumn>
          <TableColumn className={right}>Peak from cache</TableColumn>
          <TableColumn className={right}>Peak from internet</TableColumn>
        </TableHeader>
        <TableBody>
          {sessions.map((s) => (
            <TableRow
              key={s.id}
              id={s.id}
              className={cx("cursor-pointer hover:bg-background-secondary-hover", s.id === selected && "bg-background-tertiary-default")}
            >
              <TableCell>
                <span className="flex items-center gap-2 whitespace-nowrap">
                  {dateTime(s.started)}
                  {s.current && <Chip color="lime">Running</Chip>}
                  {!s.current && s.ended === null && (
                    <Chip color="yellow" title="The cache did not shut down cleanly. This is the last time it was saved.">
                      Stopped unexpectedly
                    </Chip>
                  )}
                </span>
              </TableCell>
              <TableCell className={right}>{fmtDuration(Math.max(0, sessionEnd(s) - s.started))}</TableCell>
              <TableCell className={right}>{fmtBytes(s.internet_bytes)}</TableCell>
              <TableCell className={right}>{fmtBytes(s.cache_bytes)}</TableCell>
              <TableCell className={right}>{ratio(s.cache_bytes, s.internet_bytes)}</TableCell>
              <TableCell className={right}>{fmtRate(s.cache_peak, units)}</TableCell>
              <TableCell className={right}>{fmtRate(s.internet_peak, units)}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Card>
  );
}

const CACHE_CHIP: Record<string, ChipColor> = { HIT: "blue", MISS: "orange", BYPASS: "gray" };

/** One finished request. It never changes, so it is only drawn once. */
const Request = memo(function Request({ r, admin }: { r: RequestRow; admin: boolean }) {
  return (
    <tr>
      <td className="whitespace-nowrap tabular-nums">{clock(r.t)}</td>
      {admin && <td className="whitespace-nowrap">{r.client}</td>}
      <td className="whitespace-nowrap">{r.service}</td>
      <td className="tabular-nums">{r.status}</td>
      <td><Chip color={CACHE_CHIP[r.cache] ?? "neutral"}>{r.cache}</Chip></td>
      <td className={cx(right, "whitespace-nowrap")}>{fmtBytes(r.bytes)}</td>
      <td className={cx(right, "whitespace-nowrap")}>{r.ms} ms</td>
      {admin && (
        <td className="max-w-md truncate text-text-secondary!" title={`${r.method} http://${r.host}${r.path}`}>
          {r.method} {r.host}{r.path}
        </td>
      )}
    </tr>
  );
}, (a, b) => a.admin === b.admin && requestKey(a.r) === requestKey(b.r));

const requestKey = (r: RequestRow) => `${r.t}|${r.client}|${r.method}|${r.host}${r.path}|${r.status}|${r.cache}|${r.bytes}|${r.ms}`;

export function RequestsTable({ requests, admin }: { requests: RequestRow[]; admin: boolean }) {
  // The same request can be in the list more than once, so count repeats from the oldest up.
  const seen = new Map<string, number>();
  const keyed = requests.toReversed().map((r) => {
    const k = requestKey(r);
    const n = seen.get(k) ?? 0;
    seen.set(k, n + 1);
    return <Request key={`${k}|${n}`} r={r} admin={admin} />;
  });
  return (
    <Card title="Recent requests" note={admin ? "Newest first, last 200" : "Newest first, last 200. Log in as admin to see which PC asked for what."}>
      {requests.length ? (
        <div className="lc-scroll max-h-105">
          <table className="bui-table bui-table-sm">
            <thead>
              <tr>
                <th>Time</th>{admin && <th>Client</th>}<th>Service</th><th>Status</th><th>Cache</th>
                <th className={right}>Size</th><th className={right}>Time taken</th>{admin && <th>URL</th>}
              </tr>
            </thead>
            <tbody>{keyed.reverse()}</tbody>
          </table>
        </div>
      ) : (
        <Empty>No requests yet.</Empty>
      )}
    </Card>
  );
}

function Facts({ rows }: { rows: [string, ReactNode][] }) {
  return (
    <Card>
      <dl className="divide-y divide-separator-border px-4">
        {rows.map(([name, value]) => (
          <div key={name} className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-4 py-2.5">
            <dt className="text-body-regular text-text-secondary">{name}</dt>
            <dd className="text-body-medium wrap-anywhere text-text-primary">{value}</dd>
          </div>
        ))}
      </dl>
    </Card>
  );
}

function OnOff({ on }: { on: boolean }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <StatusDot color={on ? "green" : "yellow"} />
      {on ? "On" : "Off"}
    </span>
  );
}

export function SystemPanel({ sys, stats }: { sys: SystemInfo; stats: Stats }) {
  return (
    <div className="grid gap-4 xl:grid-cols-2">
      <Facts
        rows={[
          ["Cache IP (DNS answer)", sys.cache_ip],
          ["Listening on", sys.listen_ip],
          ["Upstream DNS", sys.upstream_dns.join(", ")],
          ["DNS server (port 53)", <OnOff on={sys.dns} />],
          ["HTTP cache (port 80)", <OnOff on={sys.http} />],
          ["HTTPS pass-through (port 443)", <OnOff on={sys.https_passthrough} />],
          ["Hostname", sys.hostname],
          ["OS", sys.os],
          ["Version", sys.version],
        ]}
      />
      <Facts
        rows={[
          ["Cache folder", sys.cache_dir],
          ["Cache size", `${fmtBytes(stats.cache_size_bytes)} of ${fmtBytes(sys.cache_max_bytes)}`],
          ["Free disk", sys.disk_free_bytes === null ? "-" : `${fmtBytes(sys.disk_free_bytes)} (keeps at least ${fmtBytes(sys.cache_min_free_bytes)})`],
          ["Slice size", `${sys.slice_size_bytes / 1048576} MiB (like lancache's nginx slice 1m)`],
          ["Services cached", `${sys.services.length} (${sys.services.join(", ")})`],
          ["Hostnames known", sys.hostnames.toLocaleString()],
          [
            "DNS answers",
            `${stats.dns_cached_answers.toLocaleString()} pointed at cache, ${stats.dns_forwarded.toLocaleString()} forwarded, ${stats.dns_cache_hits.toLocaleString()} from memory`,
          ],
          ["HTTPS connections", stats.https_connections.toLocaleString()],
        ]}
      />
    </div>
  );
}
