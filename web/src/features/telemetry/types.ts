interface WorkerResources {
  cpu_percent: number | null;
  gpu_percent: number | null;
  ram_used_bytes: number | null;
  ram_total_bytes: number | null;
  vram_used_bytes: number | null;
  vram_total_bytes: number | null;
}

export interface EngineResources {
  running: number | null;
  waiting: number | null;
  max_num_seqs: number | null;
  kv_capacity_tokens: number | null;
}

export type EngineCounters = Record<
  | "preemptions"
  | "drafts"
  | "draft_tokens"
  | "accepted_tokens"
  | "finish_stop"
  | "finish_length"
  | "finish_abort",
  number | null
>;

export type CheckpointOperations = Record<
  "put" | "get" | "delete",
  { attempts: number; succeeded: number; failed: number }
>;

export interface Sample {
  timestamp_ms: number;
  output_tokens_per_second: number | null;
  prefill_tokens_per_second: number | null;
  live_requests: number;
  queued_requests: number;
  oldest_queued_ms: number | null;
  idle_deadline_ms: number | null;
  first_useful_output_p50_ms: number | null;
  first_useful_output_p95_ms: number | null;
  decode_p10: number | null;
  decode_p50: number | null;
  first_model_token_p95_ms: number | null;
  checkpoint_lag_ms: number | null;
  output_cost_per_million_usd: number | null;
  kv_cache_percent: number | null;
  prefix_cache_hit_percent: number | null;
  gateway?: {
    cpu_percent: number | null;
    resident_memory_bytes: number | null;
    admission_limit: number;
    replay_memory_bytes: number;
    replay_memory_limit_bytes: number;
    replay_memory_exhausted_streams: number;
  };
  checkpoint_operations: CheckpointOperations;
  worker_checkpoint_buffer_bytes?: number;
  worker_checkpoint_peak_bytes?: number;
  confirmed_checkpoint_batches: number;
  confirmed_checkpoint_bytes: number;
  checkpoint_confirmed_at: number | null;
  checkpoint_failed_at: number | null;
  gpu_checkpoint_handoff: { worker_id: string; at: number; saved: boolean } | null;
  worker_id: string | null;
  worker: (WorkerResources & { engine?: EngineResources }) | null;
}

export type ChartPoint = { timestamp_ms: number } & Partial<
  Pick<
    Sample,
    | "output_tokens_per_second"
    | "prefill_tokens_per_second"
    | "live_requests"
    | "queued_requests"
    | "first_useful_output_p50_ms"
    | "first_useful_output_p95_ms"
    | "first_model_token_p95_ms"
    | "decode_p10"
    | "decode_p50"
    | "kv_cache_percent"
    | "checkpoint_lag_ms"
    | "output_cost_per_million_usd"
    | "prefix_cache_hit_percent"
  > &
    WorkerResources & { replay_memory_bytes: number; replay_memory_limit_bytes: number }
>;

type ResourcePoint = { timestamp_ms: number } & WorkerResources;

export type Series = { key: Exclude<keyof ChartPoint, "timestamp_ms">; label: string; color: string };

export type ChartSummary = Partial<Record<Series["key"], number | null | undefined>>;

interface LatencyWindow {
  p50_ms: number | null;
  p95_ms: number | null;
}

export interface LiveHistory {
  tax_percent?: number | null;
  samples: Sample[];
  latency: LatencyWindow;
  useful_output?: LatencyWindow;
  timing?: {
    decode_p10: number | null;
    decode_p50: number | null;
    queue_p95_ms: number | null;
    prefill_p95_ms: number | null;
  };
  checkpoint?: {
    batches: number;
    upload_ms: number;
    credit_wait_ms: number;
    retries: number;
    peak_buffer_bytes: number;
  };
  engine?: EngineCounters;
  stream_reconnects?: number;
  totals?: {
    completed: number;
    failed: number;
    incomplete: number;
    active_keys: number;
    recovered_24h: number;
    spot_interruptions_24h: number;
    worker_spend_microusd: number | null;
  } | null;
}

export interface ResourceHistory {
  samples: ResourcePoint[];
  means: Pick<WorkerResources, "cpu_percent" | "gpu_percent" | "ram_used_bytes" | "vram_used_bytes">;
}
