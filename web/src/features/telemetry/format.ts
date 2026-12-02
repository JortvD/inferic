export const historyDate = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

export const historyTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

export const secondsTime = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

export const minuteTime = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

export const rate = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

export const dollars = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 2,
});

const secondsFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });

export const seconds = (ms: number) => secondsFormat.format(ms / 1000);

export const percentAxis = (value: number) => rate.format(value) + "%";

export const wholeNumber = new Intl.NumberFormat();

export const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });

const byteUnits = ["B", "KiB", "MiB", "GiB", "TiB"];

export function byteUnit(bytes: number) {
  return bytes < 1024 ? 0 : Math.min(Math.floor(Math.log2(bytes) / 10), byteUnits.length - 1);
}

export function formatBytes(bytes: number, unit = byteUnit(bytes), separator = " ") {
  return rate.format(bytes / 1024 ** unit) + separator + byteUnits[unit];
}

export function duration(ms: number) {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  if (seconds < 60) return seconds + " s";
  if (seconds < 3600) return Math.floor(seconds / 60) + " min";
  return Math.floor(seconds / 3600) + " hr " + Math.floor((seconds % 3600) / 60) + " min";
}

export function count(value: number | null | undefined) {
  return value == null ? "—" : wholeNumber.format(value);
}

export function percentage(value: number | null | undefined) {
  return value == null ? "—" : percentAxis(value);
}

export function usedMemory(used?: number | null, total?: number | null) {
  if (used == null) return "—";
  if (total == null) return formatBytes(used);
  const unit = byteUnit(total);
  return rate.format(used / 1024 ** unit) + " / " + formatBytes(total, unit);
}
