export interface Worker {
  id: string;
  offer: {
    gpu: string;
    platform: string;
    preset: string;
    project_id: string;
    region: string;
    gpu_hour_microusd: number;
  };
  model: string;
  revision: string;
  state: string;
  started_at: number;
  ready_ms: number | null;
  ended_at: number | null;
  instance_id: string | null;
  outcome: string | null;
  spot_preempted: boolean;
}

export interface Entry {
  at: number;
  level: string;
  message: string;
  elapsed_ms: number | null;
  bytes: number | null;
}

export interface WorkerPage {
  workers: Worker[];
  page: number;
  total: number;
  snapshot: number;
  gpus: { platform: string; name: string }[];
  regions: string[];
  placement_notes?: string[];
  current_worker: Worker | null;
}

export interface Transfer {
  bytes: number;
  total_bytes: number;
  files: number;
  total_files: number;
}

type PhaseStatus = "running" | "done" | "failed" | "interrupted" | "skipped";

export interface Phase {
  key: string;
  title: string;
  status: PhaseStatus;
  started_at_ms: number;
  elapsed_ms: number;
  detail: string | null;
  transfer: Transfer | null;
}

export interface WorkerDetail {
  worker: Worker;
  entries: Entry[];
  phases?: Phase[];
}

export interface PhaseNode {
  phase: Phase;
  children: PhaseNode[];
}
