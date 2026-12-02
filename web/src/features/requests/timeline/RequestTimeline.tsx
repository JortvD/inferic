import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";
import { useClock } from "@/hooks/useClock";
import { usePolling } from "@/hooks/usePolling";

import { elapsed } from "./format";
import { decisions, records, waitLabels } from "./model";
import { TimelineChart } from "./TimelineChart";
import type { Checkpoint, Timeline } from "./types";

export function RequestTimeline({
  id,
  running,
  workerLinks,
}: {
  id: string;
  running: boolean;
  workerLinks: boolean;
}) {
  const { data: timeline, error } = usePolling<Timeline>(`/api/requests/${id}/timeline`, {
    description: "Could not load timeline",
    interval: running ? 3_000 : undefined,
  });
  const { copy, status: copyStatus } = useClipboard();
  const now = useClock(running ? 1_000 : null);
  const responseId = "resp_" + id.replaceAll("-", "");

  const waiting = new Map<string, number>();
  for (const event of timeline?.entries ?? []) {
    if (["dispatched", "retried", "replaced", "terminal"].includes(event.kind)) waiting.clear();
    if (event.code && event.kind === "wait_started") waiting.set(event.code, event.at_ms);
    if (event.code && event.kind === "wait_ended") waiting.delete(event.code);
  }

  const last = timeline?.entries.at(-1)?.at_ms ?? now;
  const { points, intervals } = timeline
    ? records(timeline, running ? Math.max(last, now) : last)
    : { points: [], intervals: [] };

  async function copyDiagnostics() {
    const lines = [...points, ...intervals]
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
    await copy([responseId, ...lines, ...measurements.map(checkpointSummary)].join("\n"));
  }

  const measurements = timeline?.checkpoints ?? [];
  function checkpointSummary({ attempt, pressure: p, recovery: r }: Checkpoint) {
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

  return (
    <section aria-label="Request timeline" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <code className="break-all text-xs">{responseId}</code>
        <Button onClick={() => void copyDiagnostics()} disabled={!timeline}>
          Copy diagnostics
        </Button>
      </div>
      {running && !!waiting.size && (
        <ul aria-label="Current waits" className="space-y-1 text-sm text-amber-900">
          {[...waiting].map(([reason, since]) => (
            <li key={reason}>
              {waitLabels[reason] ?? reason} · {Math.max(0, Math.floor((now - since) / 1000))}s
            </li>
          ))}
        </ul>
      )}
      {copyStatus !== "idle" && (
        <p className={muted} role="status">
          {copyStatus === "copied" ? "Diagnostics copied." : "Could not copy diagnostics."}
        </p>
      )}
      {error && <Notice tone="error">{error}</Notice>}
      {!timeline && !error && <p className={muted}>Loading timeline…</p>}
      {timeline && !(points.length || intervals.length) && (
        <p className={muted}>No timeline entries for this request.</p>
      )}
      {!!measurements.length && (
        <details>
          <summary className="cursor-pointer text-sm font-medium">Checkpoint measurements</summary>
          <ul className="mt-1 space-y-1 text-xs text-slate-600">
            {measurements.map((sample) => (
              <li key={sample.attempt}>{checkpointSummary(sample)}</li>
            ))}
          </ul>
        </details>
      )}
      {!!(points.length || intervals.length) && (
        <TimelineChart points={points} intervals={intervals} workerLinks={workerLinks} />
      )}
    </section>
  );
}
