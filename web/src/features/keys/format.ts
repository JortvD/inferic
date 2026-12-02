import { formatDateTime } from "@/lib/format";

import type { KeyOption } from "./types";

export const count = new Intl.NumberFormat();

export const formatTime = (value: number | null) => (value === null ? "Never" : formatDateTime(value * 1000));

export function keyLabel(key: KeyOption) {
  return key.kind === "codex" ? `${key.name} · ${formatDateTime(key.created_at * 1000, "second")}` : key.name;
}
