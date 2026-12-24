import { memo, useMemo, useState, type ReactNode } from "react";
import { ReferenceLine } from "recharts";
import { EvilAreaChart } from "@/registry/charts/recharts-area-chart";
import { EvilBarChart } from "@/registry/charts/recharts-bar-chart";
import { EvilRadialChart } from "@/registry/charts/recharts-radial-chart";
import type { ChartConfig } from "@/registry/ui/recharts-chart";
import { ChartTooltip, ChartTooltipContent } from "@/registry/ui/recharts-tooltip";
import { cx } from "@/utils/cx";
import { bucketize, niceMax, timeTicks, type Domain } from "./buckets";
import { clock, clockShort, day, dayOrClock, fmtNum, fmtStep } from "./format";

export type Tone = "cache" | "internet" | "other";
const toneVar = (tone: Tone) => `var(--lc-${tone})`;

export function Swatch({ tone, className }: { tone: Tone; className?: string }) {
  return <span aria-hidden className={cx("inline-block size-2.5 shrink-0 rounded-[3px]", className)} style={{ background: toneVar(tone) }} />;
}

export interface Series<S> {
  key: string;
  label: string;
  tone: Tone;
  read: (sample: S) => number;
  /** The highest value within a sample that is itself an average. */
  peak?: (sample: S) => number | undefined;
  /** Drawn below the zero line. */
  below?: boolean;
}

interface TimeChartProps<S extends { t: number }> {
  title: string;
  unit: string;
  samples: S[];
  domain: Domain;
  series: Series<S>[];
  /** Turns a sample's value into the unit on the axis. */
  scale?: (v: number) => number;
  kind?: "area" | "bars";
  height?: number;
  actions?: ReactNode;
  footer?: ReactNode;
  /** Shown in place of the plot, e.g. the same data as a table. */
  instead?: ReactNode;
}

const same = (v: number) => v;
// Wide enough for "1200", so the plots of all charts line up.
const AXIS_WIDTH = 44;

/** A card with one chart over time and its legend (now, average and highest value). */
export function TimeChart<S extends { t: number }>({
  title,
  unit,
  samples,
  domain,
  series,
  scale = same,
  kind = "area",
  height = 260,
  actions,
  footer,
  instead,
}: TimeChartProps<S>) {
  const [hidden, setHidden] = useState<string[]>([]);
  const shown = series.filter((s) => !hidden.includes(s.key));
  const maxPoints = kind === "bars" ? 60 : 360;

  const { rows, per, top, bottom } = useMemo(() => {
    const read = Object.fromEntries(series.map((s) => [s.key, (x: S) => scale(s.read(x)) * (s.below ? -1 : 1)]));
    const { rows, per } = bucketize(samples, domain, maxPoints, read);
    let up = 0;
    let down = 0;
    for (const row of rows) {
      for (const s of series) {
        if (hidden.includes(s.key)) continue;
        up = Math.max(up, row[s.key] ?? 0);
        down = Math.max(down, -(row[s.key] ?? 0));
      }
    }
    // A mirrored chart has one scale for both halves, so their heights compare. The lower
    // half is only as deep as it needs to be, in whole grid steps.
    const mirrored = series.some((s) => s.below);
    const top = niceMax(Math.max(up, down));
    const step = top / 2;
    return { rows, per, top, bottom: mirrored ? -step * Math.max(1, Math.ceil(down / step)) : 0 };
  }, [samples, domain, series, scale, hidden, maxPoints]);

  const legend = useMemo(
    () =>
      series.map((s) => {
        const inside = samples.filter((x) => x.t >= domain.t0 && x.t <= domain.t1);
        const values = inside.map((x) => scale(s.read(x)));
        return {
          ...s,
          last: values.at(-1) ?? 0,
          mean: values.length ? values.reduce((a, b) => a + b, 0) / values.length : 0,
          max: inside.reduce((a, x) => Math.max(a, scale(s.peak?.(x) ?? s.read(x))), 0),
        };
      }),
    [samples, domain, series, scale],
  );

  const toggle = (key: string) => setHidden((h) => (h.includes(key) ? h.filter((k) => k !== key) : [...h, key]));

  return (
    <section className="flex min-w-0 flex-col gap-4 rounded-2xl bg-background-secondary-default p-4">
      <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-3">
        <div className="min-w-0">
          <h3 className="text-headline-medium text-text-primary">{title}</h3>
          <p className="text-body-2-regular text-text-secondary">
            {unit}
            {per > domain.step && `, ${fmtStep(per)} averages`}
          </p>
        </div>
        <div className="flex flex-wrap items-start gap-2">
          {legend.map((s) => (
            <button
              key={s.key}
              type="button"
              aria-pressed={!hidden.includes(s.key)}
              title="Click to show or hide"
              disabled={series.length < 2}
              onClick={() => toggle(s.key)}
              className={cx(
                "min-w-36 rounded-xl border border-separator-border px-3 py-2 text-start outline-none transition-[background-color,opacity] duration-150",
                "focus-visible:ring-2 focus-visible:ring-border-focus-ring enabled:cursor-pointer enabled:hover:bg-background-secondary-hover",
                hidden.includes(s.key) && "opacity-45",
              )}
            >
              <span className="flex items-center gap-1.5 text-body-2-medium text-text-secondary">
                <Swatch tone={s.tone} />
                {s.label}
              </span>
              <span className="block text-title-2-medium text-text-primary tabular-nums">{fmtNum(s.last)}</span>
              <span className="block text-body-2-regular whitespace-nowrap text-text-secondary tabular-nums">
                avg {fmtNum(s.mean)} · max {fmtNum(s.max)}
              </span>
            </button>
          ))}
          {actions}
        </div>
      </div>
      {instead ?? (
        <Plot
          rows={rows}
          per={per}
          top={top}
          bottom={bottom}
          domain={domain}
          series={shown as Series<never>[]}
          kind={kind}
          height={height}
          unit={unit}
        />
      )}
      {footer && <p className="text-body-regular text-text-secondary">{footer}</p>}
    </section>
  );
}

type Row = { t: number } & Record<string, number | null>;

const Plot = memo(function Plot({
  rows,
  per,
  top,
  bottom,
  domain,
  series,
  kind,
  height,
  unit,
}: {
  rows: Row[];
  per: number;
  top: number;
  bottom: number;
  domain: Domain;
  series: Series<never>[];
  kind: "area" | "bars";
  height: number;
  unit: string;
}) {
  const config = useMemo<ChartConfig>(
    () => Object.fromEntries(series.map((s) => [s.key, { label: s.label, colors: { light: [toneVar(s.tone)] } }])),
    [series],
  );
  const long = domain.t1 - domain.t0 > 12 * 3600;
  const ticks = timeTicks(domain, 6);
  const yTicks = bottom < 0 ? [...(bottom < -top / 2 ? [-top] : []), -top / 2, 0, top / 2, top] : [0, top / 4, top / 2, (top * 3) / 4, top];

  const tooltip = (
    <ChartTooltip
      isAnimationActive={false}
      cursor={kind === "bars" ? false : { strokeDasharray: "3 3" }}
      content={
        <ChartTooltipContent
          roundness="xl"
          variant="frosted-glass"
          className="min-w-44"
          labelFormatter={(_, payload) => {
            const t = (payload?.[0]?.payload as Row | undefined)?.t ?? 0;
            return `${long ? `${day(t)} ` : ""}${clock(t)}${per > 1 ? ` (${fmtStep(per)} average)` : ""}`;
          }}
          formatter={(value, name) => {
            const s = series.find((x) => x.key === name);
            if (!s) return null;
            return (
              <>
                <Swatch tone={s.tone} />
                <span className="flex-1 text-muted-foreground">{s.label}</span>
                <span className="font-medium text-foreground tabular-nums">
                  {fmtNum(Math.abs(Number(value)))} {unit}
                </span>
              </>
            );
          }}
        />
      }
    />
  );
  const tick = { fill: "var(--color-text-secondary)" };
  const xAxis = {
    tick,
    dataKey: "t",
    ticks,
    tickFormatter: (t: number) => (long ? dayOrClock(t) : clockShort(t)),
  };
  const yAxis = {
    tick,
    domain: [bottom, top] as [number, number],
    ticks: yTicks,
    tickFormatter: (v: number) => fmtNum(Math.abs(v)),
    width: AXIS_WIDTH,
  };
  const chartProps = { margin: { top: 6, right: 12, bottom: 0, left: 0 } };

  return (
    <div style={{ height }}>
      {kind === "bars" ? (
        <EvilBarChart config={config} data={rows} className="aspect-auto h-full" barRadius={3} barCategoryGap={2} chartProps={chartProps}>
          <EvilBarChart.Grid stroke="var(--color-separator-border)" />
          <EvilBarChart.XAxis {...xAxis} />
          <EvilBarChart.YAxis {...yAxis} />
          {tooltip}
          {series.map((s) => (
            <EvilBarChart.Bar key={s.key} dataKey={s.key} variant="gradient" enableHoverHighlight />
          ))}
        </EvilBarChart>
      ) : (
        <EvilAreaChart config={config} data={rows} className="aspect-auto h-full" curveType="monotone" chartProps={chartProps}>
          <EvilAreaChart.Grid stroke="var(--color-separator-border)" />
          <EvilAreaChart.XAxis {...xAxis} type="number" domain={[domain.t0, domain.t1]} allowDataOverflow />
          <EvilAreaChart.YAxis {...yAxis} />
          {bottom < 0 && <ReferenceLine y={0} stroke="var(--color-text-tertiary)" strokeOpacity={0.6} />}
          {tooltip}
          {series.map((s) => (
            <EvilAreaChart.Area
              key={s.key}
              dataKey={s.key}
              variant={s.below ? "gradient-reverse" : "gradient"}
              strokeVariant="solid"
              strokeWidth={2}
            >
              <EvilAreaChart.ActiveDot variant="border" />
            </EvilAreaChart.Area>
          ))}
        </EvilAreaChart>
      )}
    </div>
  );
});

/** Half-circle gauge: how much of `max` is in use. */
export const Gauge = memo(function Gauge({
  title,
  value,
  max,
  text,
  unit,
  tone,
  sub,
}: {
  title: string;
  value: number;
  max: number;
  text: string;
  unit: string;
  tone: Tone;
  sub: string;
}) {
  const share = max > 0 ? Math.min(100, Math.max(0, (value / max) * 100)) : 0;
  const data = useMemo(() => [{ name: "value", value: share }], [share]);
  const config = useMemo<ChartConfig>(() => ({ value: { label: title, colors: { light: [toneVar(tone)] } } }), [title, tone]);
  return (
    <section className="flex min-w-0 flex-col rounded-2xl bg-background-secondary-default p-4">
      <h3 className="flex items-center gap-1.5 text-body-medium text-text-secondary">
        <Swatch tone={tone} />
        {title}
      </h3>
      <div className="relative mx-auto h-36 w-full max-w-60" role="img" aria-label={`${title}: ${text} ${unit}`}>
        <EvilRadialChart
          className="aspect-auto h-full"
          config={config}
          data={data}
          nameKey="name"
          variant="semi"
          max={100}
          innerRadius={78}
          outerRadius={98}
          chartProps={{ cy: "82%", margin: { top: 0, right: 0, bottom: 0, left: 0 } }}
        >
          <EvilRadialChart.RadialBar dataKey="value" barSize={14} cornerRadius={7} radialBarProps={{ isAnimationActive: false }} />
        </EvilRadialChart>
        <div className="pointer-events-none absolute inset-x-0 bottom-3 text-center">
          <p className="text-title-1-medium text-text-primary tabular-nums">{text}</p>
          <p className="text-body-2-medium text-text-secondary">{unit}</p>
        </div>
      </div>
      <p className="text-center text-body-2-regular text-text-secondary tabular-nums">{sub}</p>
    </section>
  );
});

