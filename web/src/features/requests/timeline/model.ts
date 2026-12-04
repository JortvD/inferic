import type { Lane, Stage } from "./types";

export const lanes = {
  gateway: { label: "Gateway", color: "border-sky-400 bg-sky-100 text-sky-950" },
  worker_startup: { label: "Worker startup", color: "border-indigo-400 bg-indigo-100 text-indigo-950" },
  inference: { label: "Inference", color: "border-emerald-500 bg-emerald-100 text-emerald-950" },
  recovery: { label: "Recovery", color: "border-amber-500 bg-amber-100 text-amber-950" },
} satisfies Record<Lane, { label: string; color: string }>;

export const metricLabels = {
  output_tokens: "Output tokens",
  prompt_tokens: "Prompt tokens",
  cached_tokens: "Cached prompt tokens",
  queue_ms: "vLLM queue (ms)",
  prefill_ms: "vLLM prefill (ms)",
  bytes: "Transferred bytes",
  total_bytes: "Total bytes",
  files: "Transferred files",
  total_files: "Total files",
  replay_frames: "Replay frames",
} satisfies Record<keyof NonNullable<Stage["metrics"]>, string>;

export const decisions: Record<string, string> = {
  no_checkpoint: "No usable GPU snapshot",
  recompute_requested: "Recompute requested",
  recompute_sparse_evidence: "Recomputed · gathering measurements",
  recompute_faster: "Recomputation estimated faster",
  import_requested: "GPU import requested",
  import_estimated_faster: "GPU import estimated faster",
};

export function stageOutcome(stage: Stage) {
  return stage.outcome.replaceAll("_", " ");
}
