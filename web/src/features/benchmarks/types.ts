export type Mode = "simple" | "deep";

type Group = "solo" | "concurrent" | "long_context";

type Fields = Record<string, unknown>;

type Offer = { gpu: string; region: string; preset: string; count: number; gpu_hour_microusd: number };

type Gpu = {
  name?: string;
  vram_mib?: number;
  device_uuid?: string;
  pci_device_id?: string;
  pci_bus_id?: string;
  compute_capability?: string;
  driver_version?: string;
  mig_mode?: string;
};

type Hardware = {
  gpus?: Gpu[];
  gpu_count?: number;
  model?: string;
  model_revision?: string;
  context_limit?: number;
  host_vcpus?: number;
  host_ram_bytes?: number;
  cuda_driver_max_version?: string;
};

type Coverage = {
  planned?: string[];
  attempted?: string[];
  confirmed?: string[];
  skipped?: Record<string, string>;
};

export interface Run {
  id: string;
  worker_id: string;
  instance_id: string | null;
  mode: Mode;
  status: string;
  reason: string | null;
  started_ms: number;
  ended_ms: number | null;
  offer: Offer | null;
  hardware: Hardware | null;
  coverage: Coverage | null;
  last_ack: number;
  rejected: number;
}

export interface Listing {
  tax_percent: number | null;
  runs: Run[];
  next_before: number | null;
  eligible: boolean;
  eligibility_reason: string | null;
  offer: Offer | null;
}

interface GroupScore {
  group: Group;
  fixtures: number;
  requests: number;
  first_useful: number;
  throughput: number;
  stream_gap: number;
  score: number;
}

interface Scenario {
  fixture: string;
  scenario: string;
  group: Group;
  concurrency: number;
  achieved_concurrency: number;
  correct: boolean;
  scoreable: boolean;
  first_useful_ms: number | null;
  decode_tokens_per_sec: number | null;
  p95_gap_ms: number | null;
}

export interface Candidate {
  id: string;
  phase: string;
  outcome: string | null;
  reason: string | null;
  requested: Fields | null;
  effective: Fields | null;
  tokenizer: Fields | null;
  startup_ms: number | null;
  eligible: boolean;
  accepted_draft_tokens: number | null;
  requests: number;
  first_useful_ms: number | null;
  throughput_tokens_per_sec: number | null;
  p95_gap_ms: number | null;
  score: { groups: GroupScore[]; balanced: number | null; correct: boolean; passes_threshold: boolean };
  scenarios: Scenario[];
  submitted_scenarios: number;
}

export interface Summary {
  run: Run;
  through_cursor: number;
  completeness: {
    restoration_verified: boolean;
    unacknowledged_tail_may_be_lost: boolean;
    dropped_diagnostic_samples: number;
    diagnostic_gap_markers: number;
  };
  ranking: {
    results: {
      candidates: Candidate[];
      recommendation: {
        balanced: string;
        reason: string;
        final: boolean;
        best_first_useful: string | null;
        highest_throughput: string | null;
        best_long_context: string | null;
      };
    };
  };
}

export interface Evidence {
  cursor: number;
  sequence?: number;
  utc_ms: number;
  offset_ms: number;
  candidate?: string;
  phase: string;
  kind: string;
  data: Fields;
}

export interface EvidencePage {
  events: Evidence[];
  next_cursor: number | null;
}

export interface CandidateSelection {
  id: string;
  phase: string;
}
