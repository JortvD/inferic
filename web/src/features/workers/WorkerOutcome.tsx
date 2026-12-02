import { Card } from "@/components/Card";

import { timestamp } from "./format";
import { phaseStyles } from "./PhaseList";
import type { WorkerDetail } from "./types";

export function WorkerOutcome({ data }: { data: WorkerDetail }) {
  const { worker, entries } = data;
  const latest = [...entries].reverse();
  const phases = data.phases ?? [];
  const notice = entries.find(
    (entry) => entry.level === "shutdown" || entry.message === "Worker received a shutdown notice",
  );
  const handoff = phases.find((phase) => phase.key === "drain");
  const gpu = phases.find((phase) => phase.key === "gpu_export");
  const connection = latest.find((entry) => entry.level === "connection");
  const shutdown = latest.find(
    (entry) => entry.level === "preemption" || entry.level === "provider_shutdown",
  );
  const provider = latest.find((entry) => entry.level === "provider");
  const service = latest.find((entry) => entry.level === "service");
  const outcomeEntry = latest.find((entry) => entry.message === worker.outcome);
  const failed = worker.state === "failed" || outcomeEntry?.level === "error";
  const legacyDisconnect = worker.outcome === "worker connection lost";
  const cause = legacyDisconnect ? "Worker connection lost · cause unknown" : worker.outcome;
  const showHandoff = failed || !!notice || !!handoff || !!gpu;
  const observedAt = outcomeEntry?.at ?? null;
  return (
    <Card
      title="Worker outcome"
      titleId="worker-outcome-title"
      action={
        observedAt !== null ? (
          <time
            dateTime={new Date(observedAt * 1000).toISOString()}
            className="text-xs tabular-nums text-slate-600"
          >
            {timestamp(observedAt)}
          </time>
        ) : undefined
      }
    >
      <p
        className={
          "whitespace-pre-wrap break-words rounded-lg px-3.5 py-3 text-sm font-semibold " +
          (failed ? "bg-rose-50 text-rose-950" : "bg-slate-50 text-slate-900")
        }
      >
        {cause}
      </p>
      <dl className="mt-3 grid gap-x-6 gap-y-3 sm:grid-cols-2">
        {connection && (
          <OutcomeEvidence label="Gateway connection" message={connection.message} at={connection.at} />
        )}
        {shutdown && <OutcomeEvidence label="Shutdown cause" message={shutdown.message} at={shutdown.at} />}
        {provider && <OutcomeEvidence label="Provider status" message={provider.message} at={provider.at} />}
        {service && <OutcomeEvidence label="Guest service exit" message={service.message} at={service.at} />}
        {showHandoff && (
          <>
            <OutcomeEvidence
              label="Shutdown signal"
              message={
                notice?.message ??
                (handoff ? "Worker reported a shutdown notice" : "No shutdown notice recorded")
              }
              at={notice?.at}
            />
            <OutcomeEvidence
              label="GPU checkpoint"
              message={
                gpu
                  ? phaseStyles[gpu.status].label + (gpu.detail ? " · " + gpu.detail.split("\n")[0] : "")
                  : "No GPU checkpoint recorded"
              }
            />
          </>
        )}
        {legacyDisconnect && !provider && (
          <OutcomeEvidence
            label="Provider status"
            message="No provider stop reason was recorded before cleanup"
          />
        )}
      </dl>
    </Card>
  );
}

function OutcomeEvidence({
  label,
  message,
  at,
}: {
  label: string;
  message: string;
  at?: number | undefined;
}) {
  return (
    <div className="min-w-0 rounded-lg border border-slate-200 px-3.5 py-2.5">
      <dt className="text-xs font-semibold text-slate-900">{label}</dt>
      <dd className="mt-1 break-words text-sm leading-snug text-slate-700">{message}</dd>
      {at !== undefined && (
        <dd className="mt-1.5 text-xs tabular-nums text-slate-600">
          <time dateTime={new Date(at * 1000).toISOString()}>{timestamp(at)}</time>
        </dd>
      )}
    </div>
  );
}
