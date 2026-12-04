import type { StagingStatus } from "@/features/nebius/staging/types";

export interface InferenceLimits {
  context_window: number;
  auto_compact_token_limit: number;
  max_context_window: number;
}

interface Placement {
  region: string;
  gpu: string;
  gpu_hour_microusd: number;
}

interface Offer extends Placement {
  provider: string;
  platform: string;
  preset: string | null;
  project?: string | null;
  penalty_percent: number;
  vram_gb_per_gpu: number | null;
  exclusion?: OfferExclusion | null;
}

export type OfferExclusion =
  | "unsupported_platform"
  | "region_excluded"
  | "above_hourly_cap"
  | "no_project"
  | "no_eligible_placement"
  | "no_compatible_image"
  | "image_check_unavailable";

export interface EffectiveCapacity {
  active_requests: number;
  total_requests: number;
  kv_capacity_tokens: number | null;
  worker_sequence_slots: number | null;
  using_fallback: boolean;
}

export interface CapacitySettings {
  sizing: "automatic" | "manual";
  active_requests: number;
  total_requests: number;
  replay_memory_mib: number;
  worker: {
    max_num_seqs: number;
    max_num_batched_tokens: number;
    kv_cache_gib: number;
  };
}

export interface WarmSchedule {
  enabled: boolean;
  timezone: string;
  weekdays: number[];
  start: string;
  end: string;
}

export interface SpotPenaltySettings {
  percent: number;
  hours: number;
}

export interface HandoffSettings {
  drain_seconds: number;
  export_seconds: number;
  upload_concurrency: number;
  staging_cache_gib: number;
}

export interface GatewayStatus {
  schedule: WarmSchedule;
  schedule_status: { active: boolean; next_change_ms: number | null };
  gateway: string;
  current_worker: CurrentWorker | null;
  current_worker_penalty_percent?: number | null;
  worker: {
    state: string;
    detail: string | null;
    retry_at_ms?: number | null;
    placement: Placement | null;
    offers: Offer[];
    offers_updated_at?: number | null;
    staging: StagingStatus | null;
  };
  artifact_ready: boolean;
  configured: boolean;
  bucket_project: string | null;
  installing: boolean;
  paused: boolean;
  requests: number;
  idle_seconds: number;
  startup_warm_timeout_seconds: number;
  planned_migration: { enabled: boolean; improvement_percent: number };
  migration_candidate: string | null;
  allocation_timeout_seconds: number;
  handoff: HandoffSettings;
  serving_context_window: number | null;
  inference_settings: { context_window: number | null; auto_compact_token_limit: number | null };
  inference_limits: InferenceLimits;
  capacity: CapacitySettings;
  effective_capacity: EffectiveCapacity;
  gpu_scores: Record<string, number>;
  spot_penalty: SpotPenaltySettings;
}

interface CurrentWorker {
  id: string;
  started_at: number;
  ready_ms: number | null;
  state: string;
  offer: Placement;
}
