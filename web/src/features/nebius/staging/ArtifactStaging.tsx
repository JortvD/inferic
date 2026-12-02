import { Badge } from "@/components/Badge";
import { ProgressBar } from "@/components/ProgressBar";
import { useClock } from "@/hooks/useClock";

import { duration } from "./format";
import { StagingFailure } from "./StagingFailure";
import { TransferProgress } from "./TransferProgress";
import { phases } from "./types";
import type { StagingStatus } from "./types";

export function ArtifactStaging({
  staging,
  busy,
  detail,
}: {
  staging: StagingStatus | null;
  busy: boolean;
  detail: string | null;
}) {
  const now = useClock(busy ? 1_000 : null) / 1000;
  const ready = staging?.step === "ready";
  const failure = staging?.failure ?? (!busy ? detail : null);
  const history = staging?.phases;
  const completed = history?.filter((phase) => phase.finished_at !== null && !phase.failed).length ?? 0;
  const current = phases.find(([step]) => step === staging?.step)?.[1];
  const totalElapsed = staging
    ? duration((busy ? Math.max(now, staging.updated_at) : staging.updated_at) - staging.started_at)
    : null;
  const rows = phases.filter(
    ([step]) => step === "prepare_bucket" || history?.some((phase) => phase.step === step),
  );
  return (
    <div className="space-y-4">
      <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50 p-4">
        <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
          <p className="font-medium text-slate-900" role="status">
            {ready
              ? "Worker setup complete"
              : failure && !busy
                ? "Object Storage setup stopped"
                : (current ?? "Waiting for the gateway to prepare the bucket")}
          </p>
          {totalElapsed && <p className="text-xs text-slate-700 tabular-nums">{totalElapsed} elapsed</p>}
        </div>
        {staging?.disk_gib && (
          <p className="text-xs text-slate-700">
            Temporary VM · {staging.cpu_preset && <>{staging.cpu_preset} · </>}
            {staging.disk_gib} GiB boot disk
          </p>
        )}
        {history && rows.length > 0 && (
          <div className="space-y-1.5">
            <div className="text-xs text-slate-700">
              {completed} of {rows.length} phases complete
            </div>
            <ProgressBar label="Setup phases complete" fraction={completed / rows.length} />
          </div>
        )}
        {staging && (
          <p className="text-xs text-slate-600 tabular-nums">
            Last update {new Date(staging.updated_at * 1000).toLocaleTimeString()}
          </p>
        )}
      </div>
      {failure && <StagingFailure key={failure} failure={failure} />}
      {rows.length > 0 && (
        <ol className="divide-y divide-slate-200 overflow-hidden rounded-xl border border-slate-200">
          {rows.map(([step, title, description]) => {
            const phase = history?.find((entry) => entry.step === step);
            const current = step === staging?.step;
            const failed = phase?.failed ?? (current && Boolean(failure) && !busy);
            const done = Boolean(phase && phase.finished_at !== null && !failed);
            const running = current && !failed && !done;
            const skipped =
              !phase &&
              history?.some(
                (entry) =>
                  phases.findIndex(([key]) => key === entry.step) > phases.findIndex(([key]) => key === step),
              );
            const transfer = phase?.transfer ?? (current ? staging?.transfer : null);
            const elapsed = phase
              ? (phase.finished_at ?? Math.max(now, staging?.updated_at ?? 0)) - phase.started_at
              : null;
            return (
              <li
                key={step}
                aria-current={running ? "step" : undefined}
                className={
                  "space-y-2.5 px-4 py-3 text-sm " +
                  (failed ? "bg-rose-50/60" : running ? "bg-blue-50/70" : "")
                }
              >
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                  <strong className="font-medium">{title}</strong>
                  <div className="flex items-center gap-2.5">
                    {elapsed !== null && (
                      <span className="text-xs text-slate-600 tabular-nums">{duration(elapsed)}</span>
                    )}
                    <Badge tone={done ? "success" : failed ? "error" : running ? "active" : "neutral"}>
                      {done
                        ? "Done"
                        : failed
                          ? "Failed"
                          : running
                            ? "In progress"
                            : skipped
                              ? "Skipped"
                              : failure
                                ? "Pending"
                                : "Waiting"}
                    </Badge>
                  </div>
                </div>
                {(running || failed) && <p className="text-xs text-slate-700">{description}</p>}
                {transfer && transfer.total_bytes > 0 ? (
                  <TransferProgress
                    transfer={transfer}
                    upload={step === "upload_artifacts"}
                    elapsed={elapsed}
                  />
                ) : (
                  running && <ProgressBar label={title} />
                )}
              </li>
            );
          })}
        </ol>
      )}
    </div>
  );
}
