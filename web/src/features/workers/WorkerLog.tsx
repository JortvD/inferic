import { Badge } from "@/components/Badge";
import { muted } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { formatBytes, timestamp } from "./format";
import type { Entry } from "./types";

export function WorkerLog({ entries, expanded }: { entries: Entry[]; expanded: boolean }) {
  return (
    <details
      open={expanded}
      className="rounded-xl border border-slate-200 bg-white px-4 py-3.5 shadow-xs sm:px-6"
    >
      <summary className="cursor-pointer text-sm font-semibold text-slate-950">
        Event log <span className="ml-1 font-normal text-slate-600">({entries.length})</span>
      </summary>
      <div className="mt-4">
        {entries.length === 0 ? (
          <p className={muted}>Worker events will appear here.</p>
        ) : (
          <ol className="divide-y divide-slate-100">
            {entries.map((entry, index) => (
              <li
                key={index}
                className="grid grid-cols-[1fr_auto] items-baseline gap-x-4 gap-y-1 py-3 text-sm first:pt-0 last:pb-0 sm:grid-cols-[max-content_5rem_minmax(0,1fr)]"
              >
                <time
                  className="text-xs text-slate-600 tabular-nums"
                  dateTime={new Date(entry.at * 1000).toISOString()}
                >
                  {timestamp(entry.at)}
                </time>
                <Badge
                  tone={entry.level === "error" ? "error" : entry.level === "warning" ? "warning" : "neutral"}
                >
                  <span className="capitalize">{entry.level}</span>
                </Badge>
                <div className="col-span-full grid gap-1 text-slate-800 [overflow-wrap:anywhere] sm:col-span-1">
                  <span>{entry.message}</span>
                  {(entry.elapsed_ms !== null || entry.bytes !== null) && (
                    <span className="text-xs text-slate-600 tabular-nums">
                      {[
                        entry.elapsed_ms === null ? null : elapsed(entry.elapsed_ms),
                        entry.bytes === null ? null : formatBytes(entry.bytes),
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </span>
                  )}
                </div>
              </li>
            ))}
          </ol>
        )}
      </div>
    </details>
  );
}
