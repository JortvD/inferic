import { elapsed } from "./format";
import { decisions, lanes, metricLabels, stageOutcome } from "./model";
import type { Checkpoint, Stage } from "./types";

export function checkpointSummary({ attempt, pressure: p, recovery: r }: Checkpoint) {
  const average = (sum: number, count: number) => (count ? Math.round(sum / count).toLocaleString() : "—");
  const counters = [
    `Peak ${p.high_water_bytes.toLocaleString()} B`,
    `Credit wait ${p.credit_wait_ms} ms`,
    `Acknowledgement ${average(p.acknowledgement_wait_ms, p.acknowledged_frames)} ms avg`,
    `${p.batches} batches · ${average(p.batch_bytes, p.batches)} B avg`,
    `Batch age ${average(p.batch_age_ms, p.batches)} ms avg`,
    `Upload ${average(p.upload_ms, p.batches)} ms avg`,
    `${p.retries} retries`,
  ];
  const recovery = r
    ? [
        r.decision ? (decisions[r.decision] ?? r.decision) : null,
        r.import_ms === null
          ? null
          : `${r.import_succeeded ? "Imported" : "Fell back to recomputation"} · ${r.import_ms} ms transfer · ${r.import_queue_ms ?? 0} ms queue`,
        r.cached_tokens === null ? null : `${r.cached_tokens.toLocaleString()} cached prompt tokens`,
        r.prefill_ms === null ? null : `${r.prefill_ms.toFixed(1)} ms prefill`,
      ].filter(Boolean)
    : [];
  return [`Attempt ${attempt}`, ...counters, ...recovery].join(" · ");
}

export function formatDiagnostics(responseId: string, records: Stage[], measurements: Checkpoint[]) {
  const lines = records.map((stage) =>
    [
      new Date(stage.start_ms).toISOString(),
      lanes[stage.lane].label,
      stage.label,
      elapsed(stage.duration_ms),
      stage.approximate ? "approximate placement" : "",
      stage.attempt == null ? "" : `attempt ${stage.attempt}`,
      stage.worker,
      stageOutcome(stage),
      stage.decision ? decisions[stage.decision] : "",
      ...Object.entries(metricLabels).flatMap(([key, label]) => {
        const value = stage.metrics?.[key as keyof typeof metricLabels];
        return value == null ? [] : [`${label} ${value}`];
      }),
    ]
      .filter(Boolean)
      .join(" · "),
  );
  return [responseId, ...lines, ...measurements.map(checkpointSummary)].join("\n");
}
