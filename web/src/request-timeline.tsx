import { useEffect, useState } from "react";
import { apiFetch, errorMessage } from "./api";
import { Button, muted, Notice } from "./ui";

import { elapsed, TimelineChart, type TimelineInterval, type TimelinePoint } from "./timeline-chart";

type Event = { at_ms: number; kind: string; worker?: string; attempt?: number; code?: string };
type Launch = { worker: string; start_ms: number; end_ms: number; outcome: string };
type Pressure = {
  buffered_bytes: number; high_water_bytes: number; credit_wait_ms: number;
  acknowledgement_wait_ms: number; acknowledged_frames: number;
  batches: number; batch_bytes: number; batch_age_ms: number; upload_ms: number; retries: number;
};
type Recovery = {
  decision: string | null; prefill_ms: number | null; prompt_tokens: number | null;
  cached_tokens: number | null; import_bytes: number | null; import_ms: number | null;
  import_queue_ms: number | null; import_succeeded: boolean;
};
type Checkpoint = { attempt: number; worker: string; pressure: Pressure; recovery: Recovery | null };
type Timeline = { entries: Event[]; launches: Launch[]; checkpoints: Checkpoint[] };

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
  attempt_failed: "Attempt failed",
  recovering: "Recovery started",
  recovered: "Output resumed",
  terminal: "Turn ended",
  wait_started: "Started waiting",
  wait_ended: "Wait ended",
};

const waitLabels: Record<string, string> = {
  worker_reconnect: "Reconnecting to worker",
  engine_recovery: "Restarting the inference engine",
  checkpoint_credits: "Waiting for checkpoint buffer credits",
  checkpoint_upload: "Uploading a checkpoint",
  checkpoint_acknowledgement: "Waiting for a frame acknowledgement",
};

const decisions: Record<string, string> = {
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

function records(timeline: Timeline, end: number) {
  const points = timeline.entries.map((event, index) => ({
    ...event,
    id: "event-" + index,
    label: event.kind === "wait_started" && event.code ? waitLabels[event.code] ?? labels[event.kind] :
      labels[event.kind] ?? event.kind,
  }));
  const intervals: TimelineInterval[] = timeline.launches.map(launch => ({
    id: "launch-" + launch.worker + "-" + launch.start_ms,
    label: launchLabels[launch.outcome] ?? "Spot launch",
    worker: launch.worker, at_ms: launch.start_ms, end: launch.end_ms, code: launch.outcome, lane: "launch",
  }));
  const waits = new Map<string, TimelinePoint>();
  function close(reason: string, at: number) {
    const start = waits.get(reason);
    if (!start) return;
    intervals.push({ ...start, id: "wait-" + start.id, end: Math.max(start.at_ms, at), lane: "wait" });
    waits.delete(reason);
  }
  for (const point of points) {
    if (["dispatched", "retried", "replaced", "terminal"].includes(point.kind)) {
      for (const reason of waits.keys()) close(reason, point.at_ms);
    } else if (point.kind === "waiting_for_worker" && !waits.has("worker")) {
      waits.set("worker", point);
    } else if (point.kind === "wait_started" && point.code) {
      if (!waits.has(point.code)) waits.set(point.code, point);
    } else if (point.kind === "wait_ended" && point.code) {
      close(point.code, point.at_ms);
    }
  }
  for (const reason of waits.keys()) close(reason, end);
  return { points, intervals };
}

export function RequestTimeline({ id, running, workerLinks }: {
  id: string;
  running: boolean;
  workerLinks: boolean;
}) {
  const [timeline, setTimeline] = useState<Timeline | null>(null);
  const [error, setError] = useState("");
  const [copyStatus, setCopyStatus] = useState("");
  const [now, setNow] = useState(Date.now);
  const responseId = "resp_" + id.replaceAll("-", "");

  useEffect(() => {
    const controller = new AbortController();
    let loading = false;
    async function refresh() {
      if (loading) return;
      loading = true;
      try {
        const response = await apiFetch("/api/requests/" + id + "/timeline", { signal: controller.signal });
        if (!response.ok) throw new Error(`Could not load timeline (HTTP ${response.status}).`);
        const value: Timeline = await response.json();
        if (!controller.signal.aborted) {
          setTimeline(value);
          setError("");
        }
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      } finally {
        loading = false;
      }
    }
    void refresh();
    const interval = running ? window.setInterval(refresh, 3_000) : undefined;
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [id, running]);

  const waiting = new Map<string, number>();
  for (const event of timeline?.entries ?? []) {
    if (["dispatched", "retried", "replaced", "terminal"].includes(event.kind)) waiting.clear();
    if (event.code && event.kind === "wait_started") waiting.set(event.code, event.at_ms);
    if (event.code && event.kind === "wait_ended") waiting.delete(event.code);
  }
  useEffect(() => {
    if (!running) return;
    const interval = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(interval);
  }, [running]);

  const last = timeline?.entries.at(-1)?.at_ms ?? now;
  const { points, intervals } = timeline ? records(timeline, running ? Math.max(last, now) : last) :
    { points: [], intervals: [] };

  async function copyDiagnostics() {
    const lines = [...points, ...intervals].sort((a, b) => a.at_ms - b.at_ms).map(row => [
      new Date(row.at_ms).toISOString(),
      row.label,
      "end" in row ? elapsed(row.end - row.at_ms) : "",
      row.attempt === undefined ? "" : `attempt ${row.attempt}`,
      row.worker ?? "",
      row.code ?? "",
    ].filter(Boolean).join(" · "));
    try {
      await navigator.clipboard.writeText([responseId, ...lines, ...measurements.map(checkpointSummary)].join("\n"));
      setCopyStatus("Diagnostics copied.");
    } catch {
      setCopyStatus("Could not copy diagnostics.");
    }
  }

  const measurements = timeline?.checkpoints ?? [];
  function checkpointSummary({ attempt, pressure: p, recovery: r }: Checkpoint) {
    const average = (sum: number, count: number) => count ? Math.round(sum / count).toLocaleString() : "—";
    const counters = [
      `Peak ${p.high_water_bytes.toLocaleString()} B`,
      `Credit wait ${p.credit_wait_ms} ms`,
      `Acknowledgement ${average(p.acknowledgement_wait_ms, p.acknowledged_frames)} ms avg`,
      `${p.batches} batches · ${average(p.batch_bytes, p.batches)} B avg`,
      `Batch age ${average(p.batch_age_ms, p.batches)} ms avg`,
      `Upload ${average(p.upload_ms, p.batches)} ms avg`,
      `${p.retries} retries`,
    ];
    const recovery = r ? [
      r.decision ? decisions[r.decision] ?? r.decision : null,
      r.import_ms === null ? null : `${r.import_succeeded ? "Imported" : "Fell back to recomputation"} · ${r.import_ms} ms transfer · ${r.import_queue_ms ?? 0} ms queue`,
      r.cached_tokens === null ? null : `${r.cached_tokens.toLocaleString()} cached prompt tokens`,
      r.prefill_ms === null ? null : `${r.prefill_ms.toFixed(1)} ms prefill`,
    ].filter(Boolean) : [];
    return [`Attempt ${attempt}`, ...counters, ...recovery].join(" · ");
  }

  return <section aria-label="Request timeline"  className="space-y-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <code className="break-all text-xs">{responseId}</code>
      <Button onClick={() => void copyDiagnostics()} disabled={!timeline}>Copy diagnostics</Button>
    </div>
    {running && !!waiting.size && <ul aria-label="Current waits" className="space-y-1 text-sm text-amber-900">
      {[...waiting].map(([reason, since]) => <li key={reason}>
        {waitLabels[reason] ?? reason} · {Math.max(0, Math.floor((now - since) / 1000))}s
      </li>)}
    </ul>}
    {copyStatus && <p className={muted} role="status">{copyStatus}</p>}
    {error && <Notice tone="error">{error}</Notice>}
    {!timeline && !error && <p className={muted}>Loading timeline…</p>}
    {timeline && !(points.length || intervals.length) && <p className={muted}>No timeline entries for this request.</p>}
    {!!measurements.length && <details>
      <summary className="cursor-pointer text-sm font-medium">Checkpoint measurements</summary>
      <ul className="mt-1 space-y-1 text-xs text-slate-600">
        {measurements.map(sample => <li key={sample.attempt}>{checkpointSummary(sample)}</li>)}
      </ul>
    </details>}
    {!!(points.length || intervals.length) && <TimelineChart points={points} intervals={intervals} workerLinks={workerLinks} />}
  </section>;
}
