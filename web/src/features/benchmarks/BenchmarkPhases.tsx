import { Card } from "@/components/Card";
import { muted } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { label, readable } from "./format";
import type { CandidateSelection, Evidence } from "./types";

export function BenchmarkPhases({
  events,
  select,
}: {
  events: Evidence[];
  select: (candidate: CandidateSelection | null, at: number) => void;
}) {
  const phaseEvents = events.filter(
    (event) =>
      event.kind === "terminal" ||
      (event.kind === "transition" &&
        [
          "intentional_restart",
          "active_baseline",
          "failed",
          "unsupported",
          "restored",
          "weights_verified",
        ].includes(String(event.data["state"]))),
  );
  return (
    <Card title="Phase timeline" titleId="benchmark-phases">
      {phaseEvents.length ? (
        <ol className="grid gap-1.5 sm:grid-cols-2">
          {phaseEvents.map((event) => (
            <li key={event.cursor} className="flex min-w-0 items-baseline gap-2 text-sm">
              <span className="min-w-16 text-xs text-slate-600 tabular-nums">{elapsed(event.offset_ms)}</span>
              <button
                type="button"
                className="min-w-0 truncate text-left text-accent hover:underline"
                onClick={() =>
                  select(
                    event.candidate ? { id: event.candidate, phase: event.phase } : null,
                    event.offset_ms,
                  )
                }
              >
                {event.candidate ? label(event.candidate) + " · " : ""}
                {label(readable(event.data["state"] ?? event.data["status"] ?? event.kind))}
              </button>
            </li>
          ))}
        </ol>
      ) : (
        <p className={muted}>Waiting for the worker’s first phase update.</p>
      )}
    </Card>
  );
}
