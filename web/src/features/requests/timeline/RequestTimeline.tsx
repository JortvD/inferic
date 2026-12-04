import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";
import { useClock } from "@/hooks/useClock";
import { usePolling } from "@/hooks/usePolling";

import { formatResponseId } from "../format";
import { checkpointSummary, formatDiagnostics } from "./diagnostics";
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

  const stages = (timeline?.stages ?? []).map((stage) =>
    running && stage.outcome === "running" && now > stage.end_ms
      ? { ...stage, end_ms: now, duration_ms: now - stage.start_ms }
      : stage,
  );
  const current = stages.filter((stage) => stage.outcome === "running");
  const measurements = timeline?.checkpoints ?? [];
  return (
    <section aria-label="Request timeline" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <code className="break-all text-xs">{responseId}</code>
        <Button
          onClick={() => {
            void copy(formatDiagnostics(responseId, stages, measurements));
          }}
          disabled={!timeline}
        >
          Copy diagnostics
        </Button>
      </div>
      {running && current.length > 0 && (
        <ul aria-label="Current steps" className="space-y-1 text-sm text-slate-700">
          {current.map((stage) => (
            <li key={stage.id}>
              {stage.label} · {Math.floor(stage.duration_ms / 1000)}s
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
      {timeline && !stages.length && <p className={muted}>No timeline entries for this request.</p>}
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
      {!!stages.length && <TimelineChart key={id} stages={stages} workerLinks={workerLinks} />}
    </section>
  );
}
