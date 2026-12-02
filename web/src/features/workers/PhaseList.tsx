import { Badge } from "@/components/Badge";
import { link } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { TransferProgress } from "./TransferProgress";
import type { PhaseNode } from "./types";

export const phaseStyles = {
  running: {
    label: "In progress",
    tone: "active",
    marker: "border-accent bg-accent ring-4 ring-blue-100",
    surface: "border-blue-200 bg-blue-50/60",
  },
  done: {
    label: "Done",
    tone: "success",
    marker: "border-emerald-600 bg-emerald-600",
    surface: "border-slate-200 bg-white",
  },
  failed: {
    label: "Failed",
    tone: "error",
    marker: "border-rose-500 bg-rose-500",
    surface: "border-rose-200 bg-rose-50/45",
  },
  interrupted: {
    label: "Interrupted",
    tone: "warning",
    marker: "border-amber-500 bg-amber-500",
    surface: "border-amber-200 bg-amber-50/45",
  },
  skipped: {
    label: "Skipped",
    tone: "neutral",
    marker: "border-slate-400 bg-white",
    surface: "border-slate-200 bg-white",
  },
} as const;

const phaseClock = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });

function PhaseDetail({ detail }: { detail: string }) {
  const [summary, ...rest] = detail.split("\n");
  if (rest.length === 0)
    return <p className="text-xs leading-relaxed text-slate-700 [overflow-wrap:anywhere]">{summary}</p>;
  return (
    <div className="space-y-1 text-xs leading-relaxed text-slate-700 [overflow-wrap:anywhere]">
      <p>{summary}</p>
      <details>
        <summary className={link + " cursor-pointer"}>Full details</summary>
        <p className="mt-1 whitespace-pre-wrap">{rest.join("\n")}</p>
      </details>
    </div>
  );
}

export function PhaseList({
  nodes,
  label: listLabel,
  now,
}: {
  nodes: PhaseNode[];
  label: string;
  now: number;
}) {
  return (
    <ol
      aria-label={listLabel}
      className="relative space-y-3 before:absolute before:inset-y-4 before:left-[5px] before:w-px before:bg-slate-200"
    >
      {nodes.map(({ phase, children }) => {
        const { label, tone, marker, surface } = phaseStyles[phase.status];
        const live = phase.status === "running";
        const start = new Date(phase.started_at_ms);
        const duration = live ? Math.max(phase.elapsed_ms, now - phase.started_at_ms) : phase.elapsed_ms;
        return (
          <li key={phase.key} className="relative pl-5 sm:pl-6">
            <span
              aria-hidden="true"
              className={`absolute left-0 top-[1.15rem] size-3 rounded-full border ${marker}`}
            />
            <div className={`space-y-2.5 rounded-lg border px-3 py-3 sm:px-4 ${surface}`}>
              <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                <h3 className="text-sm font-semibold text-slate-950">{phase.title}</h3>
                <Badge tone={tone}>{label}</Badge>
              </div>
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-600 tabular-nums">
                <time dateTime={start.toISOString()}>{phaseClock.format(start)}</time>
                <span>
                  {elapsed(duration)}
                  {live ? " elapsed" : ""}
                </span>
              </div>
              {phase.detail && <PhaseDetail detail={phase.detail} />}
              {phase.transfer && (
                <TransferProgress
                  value={phase.transfer}
                  title={phase.title}
                  milliseconds={phase.elapsed_ms}
                  active={live}
                  phaseKey={phase.key}
                />
              )}
              {children.length > 0 && (
                <details>
                  <summary
                    className={link + " w-fit cursor-pointer text-xs"}
                    aria-label={`${phase.title}, ${children.length} subphases`}
                  >
                    {children.length} {children.length === 1 ? "subphase" : "subphases"}
                  </summary>
                  <div className="mt-2">
                    <PhaseList now={now} nodes={children} label={`${phase.title} subphases`} />
                  </div>
                </details>
              )}
            </div>
          </li>
        );
      })}
    </ol>
  );
}
