type Event = { at_ms: number; kind: string; worker?: string; attempt?: number; code?: string };

type Launch = { worker: string; start_ms: number; end_ms: number; outcome: string };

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

export type Timeline = { entries: Event[]; launches: Launch[]; checkpoints: Checkpoint[] };

export type TimelinePoint = {
  id: string;
  at_ms: number;
  label: string;
  worker?: string;
  attempt?: number;
  code?: string;
};

export type TimelineInterval = TimelinePoint & { end: number; lane: "launch" | "wait" };
