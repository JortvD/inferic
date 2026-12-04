import { link } from "@/components/styles";

import { elapsed } from "./format";
import { decisions, lanes, metricLabels, stageOutcome } from "./model";
import type { Stage } from "./types";

export function TimelineSelection({
  selected,
  origin,
  workerLinks,
}: {
  selected: Stage;
  origin: number;
  workerLinks: boolean;
}) {
  const { worker, attempt, metrics, decision } = selected;
  return (
    <div aria-live="polite" className="rounded-lg border border-slate-200 px-3 py-2 text-sm">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <span className="font-medium">{selected.label}</span>
        <span className="text-slate-600">{lanes[selected.lane].label}</span>
        <time
          className="tabular-nums text-slate-600"
          dateTime={new Date(selected.start_ms).toISOString()}
          title={new Date(selected.start_ms).toISOString()}
        >
          +{elapsed(selected.start_ms - origin)}
        </time>
        <span>Duration {elapsed(selected.duration_ms)}</span>
        <span className="capitalize">{stageOutcome(selected)}</span>
        {selected.approximate && <span className="text-slate-600">Approximate placement</span>}
        {attempt != null && <span>Attempt {attempt}</span>}
        {worker &&
          (workerLinks ? (
            <a href={"/workers/" + worker} className={link} title={worker}>
              Worker {worker.slice(0, 8)}
            </a>
          ) : (
            <span title={worker}>Worker {worker.slice(0, 8)}</span>
          ))}
      </div>
      {(decision || metrics) && (
        <div className="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-xs text-slate-600">
          {decision && <span>{decisions[decision] ?? decision.replaceAll("_", " ")}</span>}
          {Object.entries(metrics ?? {}).map(([key, value]) => (
            <span key={key}>
              {metricLabels[key as keyof typeof metricLabels]} {value.toLocaleString()}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}
