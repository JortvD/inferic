const usd = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  minimumFractionDigits: 2,
  maximumFractionDigits: 6,
});

export function formatPrice(microusd: number | null) {
  return microusd == null ? "—" : usd.format(microusd / 1_000_000);
}

export function elapsed(milliseconds: number) {
  const seconds = milliseconds / 1_000;
  return seconds < 60
    ? `${seconds.toFixed(1)} s`
    : `${Math.floor(seconds / 60)}m ${Math.round(seconds % 60)}s`;
}

const minute = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const second = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

export function formatDateTime(milliseconds: number, precision: "minute" | "second" = "minute") {
  return (precision === "second" ? second : minute).format(milliseconds);
}

const countFormat = new Intl.NumberFormat();

export function formatCount(value: number | null | undefined) {
  return value == null ? "—" : countFormat.format(value);
}

const byteUnits = [
  { label: "B", divisor: 1 },
  { label: "KiB", divisor: 2 ** 10 },
  { label: "MiB", divisor: 2 ** 20 },
  { label: "GiB", divisor: 2 ** 30 },
  { label: "TiB", divisor: 2 ** 40 },
] as const;

export function byteUnit(bytes: number) {
  if (bytes < 1024) return byteUnits[0];
  const index = Math.min(Math.floor(Math.log2(bytes) / 10), byteUnits.length - 1);
  return byteUnits[index] ?? byteUnits[0];
}
