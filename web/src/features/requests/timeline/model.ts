import type { Timeline, TimelineInterval, TimelinePoint } from "./types";

const labels: Record<string, string> = {
  admitted: "Admitted to gateway queue",
  waiting_for_worker: "Waiting for a worker",
  dispatch_unavailable: "Worker unavailable at dispatch",
  dispatched: "Dispatched to worker",
  retried: "Retried on the same worker",
  replaced: "Dispatched to replacement worker",
  first_useful_output: "First useful output",
  input_saved: "Input checkpoint saved",
  checkpoint_saved: "First output checkpoint saved",
  gpu_checkpoint_saved: "GPU checkpoint saved",
  replay_memory_exhausted: "Replay memory exhausted. Stream continued without worker recovery.",
  attempt_failed: "Attempt failed",
  recovering: "Recovery started",
  recovered: "Output resumed",
  terminal: "Turn ended",
  wait_started: "Started waiting",
  wait_ended: "Wait ended",
};

export const waitLabels: Record<string, string> = {
  worker_reconnect: "Reconnecting to worker",
  engine_recovery: "Restarting the inference engine",
  checkpoint_credits: "Waiting for checkpoint buffer credits",
  checkpoint_upload: "Uploading a checkpoint",
  checkpoint_acknowledgement: "Waiting for a frame acknowledgement",
};

export const decisions: Record<string, string> = {
  no_checkpoint: "No usable GPU snapshot",
  recompute_requested: "Recompute requested",
  recompute_sparse_evidence: "Recomputed · gathering measurements",
  recompute_faster: "Recomputation estimated faster",
  import_requested: "GPU import requested",
  import_estimated_faster: "GPU import estimated faster",
};

const launchLabels: Record<string, string> = {
  ready: "Spot worker became ready",
  ended_before_ready: "Spot launch ended before readiness",
  waiting: "Waited for spot launch",
};

export function records(timeline: Timeline, end: number) {
  const points = timeline.entries.map((event, index) => ({
    ...event,
    id: "event-" + index,
    label:
      (event.kind === "wait_started" && event.code ? waitLabels[event.code] : undefined) ??
      labels[event.kind] ??
      event.kind,
  }));
  const intervals: TimelineInterval[] = timeline.launches.map((launch) => ({
    id: "launch-" + launch.worker + "-" + launch.start_ms,
    label: launchLabels[launch.outcome] ?? "Spot launch",
    worker: launch.worker,
    at_ms: launch.start_ms,
    end: launch.end_ms,
    code: launch.outcome,
    lane: "launch",
  }));
  const waits = new Map<string, TimelinePoint>();
  const currentWaits = new Map<string, number>();
  function close(reason: string, at: number) {
    const start = waits.get(reason);
    if (!start) return;
    intervals.push({ ...start, id: "wait-" + start.id, end: Math.max(start.at_ms, at), lane: "wait" });
    waits.delete(reason);
  }
  for (const point of points) {
    if (["dispatched", "retried", "replaced", "terminal"].includes(point.kind)) {
      for (const reason of waits.keys()) close(reason, point.at_ms);
      currentWaits.clear();
    } else if (point.kind === "waiting_for_worker" && !waits.has("worker")) {
      waits.set("worker", point);
    } else if (point.kind === "wait_started" && point.code) {
      // The interval keeps its first start, while the live timer shows the latest report.
      if (!waits.has(point.code)) waits.set(point.code, point);
      currentWaits.set(point.code, point.at_ms);
    } else if (point.kind === "wait_ended" && point.code) {
      close(point.code, point.at_ms);
      currentWaits.delete(point.code);
    }
  }
  for (const reason of waits.keys()) close(reason, end);
  return { points, intervals, currentWaits };
}
