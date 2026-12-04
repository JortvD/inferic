type Pressure = {
  buffered_bytes: number;
  high_water_bytes: number;
  credit_wait_ms: number;
  acknowledgement_wait_ms: number;
  acknowledged_frames: number;
  batches: number;
  batch_bytes: number;
  batch_age_ms: number;
  upload_ms: number;
  retries: number;
};

type Recovery = {
  decision: string | null;
  prefill_ms: number | null;
  prompt_tokens: number | null;
  cached_tokens: number | null;
  import_bytes: number | null;
  import_ms: number | null;
  import_queue_ms: number | null;
  import_succeeded: boolean;
};

export type Checkpoint = { attempt: number; worker: string; pressure: Pressure; recovery: Recovery | null };

export type Lane = "gateway" | "worker_startup" | "inference" | "recovery";

export type Stage = {
  id: string;
  lane: Lane;
  label: string;
  start_ms: number;
  end_ms: number;
  duration_ms: number;
  outcome: string;
  worker: string | null;
  attempt: number | null;
  approximate: boolean;
  decision?: string;
  metrics?: Partial<{
    output_tokens: number;
    prompt_tokens: number;
    cached_tokens: number;
    queue_ms: number;
    prefill_ms: number;
    bytes: number;
    total_bytes: number;
    files: number;
    total_files: number;
    replay_frames: number;
  }>;
};

export type Timeline = { stages: Stage[]; checkpoints: Checkpoint[] };
