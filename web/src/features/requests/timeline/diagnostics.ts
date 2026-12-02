import { elapsed } from "./format";
import { decisions } from "./model";
import type { Checkpoint, TimelineInterval, TimelinePoint } from "./types";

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

export function formatDiagnostics(
  responseId: string,
  records: (TimelinePoint | TimelineInterval)[],
  measurements: Checkpoint[],
) {
  const lines = [...records]
    .sort((a, b) => a.at_ms - b.at_ms)
    .map((row) =>
      [
        new Date(row.at_ms).toISOString(),
        row.label,
        "end" in row ? elapsed(row.end - row.at_ms) : "",
        row.attempt === undefined ? "" : `attempt ${row.attempt}`,
        row.worker ?? "",
        row.code ?? "",
      ]
        .filter(Boolean)
        .join(" · "),
    );
  return [responseId, ...lines, ...measurements.map(checkpointSummary)].join("\n");
}
