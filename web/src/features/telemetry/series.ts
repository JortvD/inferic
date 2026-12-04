import type { Series } from "./types";

export const throughput: Series = { key: "output_tokens_per_second", label: "Output", color: "#274ecc" };

export const prefill: Series = {
  key: "prefill_tokens_per_second",
  label: "Uncached input",
  color: "#4338ca",
};

export const hitRate: Series = { key: "prefix_cache_hit_percent", label: "Cache hits", color: "#0f766e" };

export const requests = [
  { key: "live_requests", label: "In flight", color: "#6d28d9" },
  { key: "queued_requests", label: "Queued", color: "#b45309" },
] as const satisfies readonly Series[];

export const latency = [
  { key: "first_useful_output_p50_ms", label: "p50", color: "#a21caf" },
  { key: "first_useful_output_p95_ms", label: "p95", color: "#7e22ce" },
  { key: "first_model_token_p95_ms", label: "First model token p95", color: "#0369a1" },
] as const satisfies readonly Series[];

export const decode = [
  { key: "decode_p50", label: "p50", color: "#274ecc" },
  { key: "decode_p10", label: "p10", color: "#b45309" },
] as const satisfies readonly Series[];

export const kvCache: Series = { key: "kv_cache_percent", label: "KV cache", color: "#0f766e" };

export const replayMemory = [
  { key: "replay_memory_bytes", label: "Used", color: "#274ecc" },
  { key: "replay_memory_limit_bytes", label: "Limit", color: "#b45309" },
] as const satisfies readonly Series[];

export const outputCost: Series = { key: "output_cost_per_million_usd", label: "GPU cost", color: "#087552" };

export const cpu: Series = { key: "cpu_percent", label: "CPU", color: "#4f46e5" };

export const gpu: Series = { key: "gpu_percent", label: "GPU", color: "#087552" };

export const ram: Series = { key: "ram_used_bytes", label: "RAM used", color: "#0369a1" };

export const vram: Series = { key: "vram_used_bytes", label: "VRAM used", color: "#7e22ce" };

export const ranges = [1, 5, 15] as const;
