import { byteUnit, formatDateTime } from "@/lib/format";

export function timestamp(time: number | null) {
  return time === null ? "—" : formatDateTime(time * 1000, "second");
}

export function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const unit = byteUnit(bytes);
  const digits = unit.divisor < 2 ** 30 ? 1 : 2;
  return `${(bytes / unit.divisor).toFixed(digits)} ${unit.label}`;
}
