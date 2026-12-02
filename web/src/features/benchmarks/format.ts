import { elapsed, formatDateTime } from "@/lib/format";

import type { Run } from "./types";

const names: Record<string, string> = {
  baseline: "Baseline",
  decode_compiled: "Compiled decode",
  decode_quick: "Quick decode",
  bf16_kv: "BF16 KV cache",
  mixed_fastokens: "Short mixed + fastokens",
  mtp_adaptive: "Adaptive MTP",
  combined: "Combined profile",
  solo: "Solo interactive",
  long_context: "Long context",
  confirm: "Confirmation",
  screen: "Screening",
};

export const label = (s: string) =>
  names[s] ??
  s
    .replaceAll("_", " ")
    .replace(/^mtp\b/, "MTP")
    .replace(/^./, (c) => c.toUpperCase());

export const active = (run: Run) => run.status === "running" || run.status === "cancelling";

export const decimal = (n: number | null | undefined, suffix = "") =>
  n == null ? "—" : `${n.toLocaleString(undefined, { maximumFractionDigits: 1 })}${suffix}`;

export const duration = (n: number | null | undefined) =>
  n == null ? "—" : n < 1000 ? decimal(n, " ms") : elapsed(n);

export const relative = (n: number | null) =>
  n == null ? "—" : `${n > 1 ? "+" : ""}${((n - 1) * 100).toFixed(1)}%`;

export const date = formatDateTime;

export const readable = (value: unknown) =>
  typeof value === "string" ? value : value == null ? "—" : JSON.stringify(value);

export const number = (value: unknown) =>
  typeof value === "number" && Number.isFinite(value) ? value : null;
