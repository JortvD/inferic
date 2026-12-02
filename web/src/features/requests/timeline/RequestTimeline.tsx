import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";
import { useClock } from "@/hooks/useClock";
import { usePolling } from "@/hooks/usePolling";

import { formatResponseId } from "../format";
import { checkpointSummary, formatDiagnostics } from "./diagnostics";
import { records, waitLabels } from "./model";
import { TimelineChart } from "./TimelineChart";
import type { Timeline } from "./types";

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
  const responseId = formatResponseId(id);

  const last = timeline?.entries.at(-1)?.at_ms ?? now;
  const { points, intervals, currentWaits } = timeline
    ? records(timeline, running ? Math.max(last, now) : last)
    : { points: [], intervals: [], currentWaits: new Map<string, number>() };

  const measurements = timeline?.checkpoints ?? [];
  return (
    <section aria-label="Request timeline" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <code className="break-all text-xs">{responseId}</code>
        <Button
          onClick={() => {
            void copy(formatDiagnostics(responseId, [...points, ...intervals], measurements));
          }}
          disabled={!timeline}
        >
          Copy diagnostics
        </Button>
      </div>
      {running && !!currentWaits.size && (
        <ul aria-label="Current waits" className="space-y-1 text-sm text-amber-900">
          {[...currentWaits].map(([reason, since]) => (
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
