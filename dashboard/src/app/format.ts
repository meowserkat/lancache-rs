export type Units = "bits" | "bytes";

export function fmtBytes(n: number): string {
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) {
    n /= 1000;
    i++;
  }
  return `${i ? n.toFixed(n < 10 ? 2 : n < 100 ? 1 : 0) : n.toFixed(0)} ${units[i]}`;
}

export function fmtNum(v: number): string {
  const a = Math.abs(v);
  return a === 0 ? "0" : a >= 100 ? v.toFixed(0) : a >= 10 ? v.toFixed(1) : v.toFixed(2);
}

export const rateUnit = (units: Units) => (units === "bits" ? "Mbit/s" : "MB/s");
export const rateValue = (bytesPerSec: number, units: Units) => (bytesPerSec * (units === "bits" ? 8 : 1)) / 1e6;
export const fmtRate = (bytesPerSec: number, units: Units) => `${fmtNum(rateValue(bytesPerSec, units))} ${rateUnit(units)}`;

export function fmtDuration(s: number): string {
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m ${Math.floor(s % 60)}s`;
}

/** A bucket length, e.g. "10 s" or "2 min". */
export function fmtStep(s: number): string {
  return s < 60 ? `${s} s` : s < 3600 ? `${s / 60} min` : `${s / 3600} h`;
}

const TIME: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" };
export const clock = (t: number) => new Date(t * 1000).toLocaleTimeString([], { ...TIME, second: "2-digit" });
export const clockShort = (t: number) => new Date(t * 1000).toLocaleTimeString([], TIME);
export const day = (t: number) => new Date(t * 1000).toLocaleDateString([], { month: "short", day: "numeric" });
/** The date at midnight, otherwise the time, for axes that cover several days. */
export const dayOrClock = (t: number) => {
  const d = new Date(t * 1000);
  return d.getHours() === 0 && d.getMinutes() === 0 ? day(t) : clockShort(t);
};
export const dateTime = (t: number) => new Date(t * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
