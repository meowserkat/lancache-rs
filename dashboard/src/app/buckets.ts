/** A time span in whole seconds. `step` is the time between two samples. */
export interface Domain {
  t0: number;
  t1: number;
  step: number;
}

/** Bucket lengths that divide an hour or a day evenly, so buckets line up with the clock. */
const STEPS = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 21600, 43200, 86400];

export function bucketLength({ t0, t1, step }: Domain, maxPoints: number): number {
  const span = t1 - t0 + step;
  return STEPS.find((s) => s >= step && s % step === 0 && span / s <= maxPoints) ?? 86400;
}

/**
 * Averages samples into buckets of a whole number of seconds that start at multiples of that
 * number. A bucket therefore always holds the same samples: past points never change as new
 * data arrives. Buckets without samples are null, which draws as a gap.
 */
export function bucketize<S extends { t: number }, K extends string>(
  samples: S[],
  domain: Domain,
  maxPoints: number,
  read: Record<K, (s: S) => number>,
): { rows: ({ t: number } & Record<K, number | null>)[]; per: number } {
  const per = bucketLength(domain, maxPoints);
  const keys = Object.keys(read) as K[];
  // The bucket that `t0` cuts in half is left out: it would shrink as it scrolls away.
  const first = Math.ceil(domain.t0 / per) * per;
  const sums = new Map<number, { n: number; totals: number[] }>();
  for (const s of samples) {
    if (s.t < first || s.t > domain.t1) continue;
    const t = Math.floor(s.t / per) * per;
    let b = sums.get(t);
    if (!b) sums.set(t, (b = { n: 0, totals: keys.map(() => 0) }));
    b.n++;
    keys.forEach((k, i) => (b.totals[i] += read[k](s)));
  }
  const rows = [];
  for (let t = first; t <= domain.t1; t += per) {
    const b = sums.get(t);
    const row = { t } as { t: number } & Record<K, number | null>;
    keys.forEach((k, i) => ((row as Record<K, number | null>)[k] = b ? b.totals[i] / b.n : null));
    rows.push(row);
  }
  return { rows, per };
}

/** Round clock times for the time axis, about `count` of them. */
export function timeTicks({ t0, t1 }: Domain, count: number): number[] {
  const span = t1 - t0;
  const steps = [60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];
  const step = steps.find((s) => span / s <= count) ?? 2592000;
  const tz = new Date(t1 * 1000).getTimezoneOffset() * 60;
  const ticks = [];
  for (let t = Math.ceil((t0 - tz) / step) * step + tz; t <= t1; t += step) ticks.push(t);
  return ticks;
}

/** The next round number at or above `v`, for the top of a value axis. */
export function niceMax(v: number): number {
  if (!(v > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  const m = v / p;
  return ([1, 1.2, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find((s) => m <= s) ?? 10) * p;
}
