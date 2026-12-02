import { formatDateTime } from "@/lib/format";

export function timestamp(time: number | null) {
  return time === null ? "—" : formatDateTime(time * 1000, "second");
}

export function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  const scale = Math.min(units.length, Math.floor(Math.log(bytes) / Math.log(1024)));
  return `${(bytes / 1024 ** scale).toFixed(scale < 3 ? 1 : 2)} ${units[scale - 1]}`;
}
