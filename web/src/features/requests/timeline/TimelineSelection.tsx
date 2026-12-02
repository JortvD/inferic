import { link } from "@/components/styles";

import { elapsed } from "./format";
import type { TimelineInterval, TimelinePoint } from "./types";

export function TimelineSelection({
  selected,
  origin,
  workerLinks,
}: {
  selected: TimelinePoint | TimelineInterval;
  origin: number;
  workerLinks: boolean;
}) {
  return (
    <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1 rounded-lg border border-slate-200 px-3 py-2 text-sm">
      <span className="font-medium">{selected.label}</span>
      <time
        className="tabular-nums text-slate-600"
        dateTime={new Date(selected.at_ms).toISOString()}
        title={new Date(selected.at_ms).toISOString()}
      >
        +{elapsed(selected.at_ms - origin)} · {new Date(selected.at_ms).toISOString().slice(11, 23)} UTC
      </time>
      {"end" in selected && typeof selected.end === "number" && (
        <span>Duration {elapsed(selected.end - selected.at_ms)}</span>
      )}
      {selected.attempt !== undefined && <span>Attempt {selected.attempt}</span>}
      {selected.worker &&
        (workerLinks ? (
          <a href={"/workers/" + selected.worker} className={link} title={selected.worker}>
            Worker {selected.worker.slice(0, 8)}
          </a>
        ) : (
          <span title={selected.worker}>Worker {selected.worker.slice(0, 8)}</span>
        ))}
      {selected.code && <span className="text-xs text-slate-600">{selected.code.replaceAll("_", " ")}</span>}
    </div>
  );
}
