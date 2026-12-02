import { formatCount } from "@/lib/format";
import type { ReactNode } from "react";

import { CostValue } from "@/features/costs/CostValue";
import type { Cost } from "@/features/costs/types";

import { formatTime } from "./format";
import type { ApiKey } from "./types";

export function KeyDetails({ apiKey, cost }: { apiKey: ApiKey; cost: Cost | undefined }) {
  const rows: [string, ReactNode][] = [
    ["Type", apiKey.kind === "codex" ? "Codex quick start" : "Standard"],
    ["Inactivity revocation", apiKey.revoke_on_inactive ? "After 24 hours" : "Off"],
    ["Last used", formatTime(apiKey.last_used_at)],
    ...(apiKey.revoked_at !== null ? [["Revoked", formatTime(apiKey.revoked_at)] as [string, string]] : []),
    ["Requests", formatCount(apiKey.requests)],
    ["Completed", formatCount(apiKey.completed)],
    ["Failed", formatCount(apiKey.failed)],
    ["Output tokens", formatCount(apiKey.output_tokens)],
  ];
  return (
    <div className="space-y-3 px-3 py-3 sm:px-5">
      <dl className="grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-3 lg:grid-cols-4">
        {rows.map(([label, value]) => (
          <div key={label} className="min-w-0">
            <dt className="text-xs text-slate-600">{label}</dt>
            <dd className="font-medium tabular-nums text-slate-900 [overflow-wrap:anywhere]">{value}</dd>
          </div>
        ))}
      </dl>
      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-200 pt-3">
        <dl className="flex flex-wrap gap-x-5 gap-y-2">
          <div>
            <dt className="text-xs text-slate-600">Estimated cost</dt>
            <dd>
              <CostValue value={cost} />
            </dd>
          </div>
          <div>
            <dt className="text-xs text-slate-600">Cost per completed turn</dt>
            <dd>
              <CostValue value={cost} perTurn />
            </dd>
          </div>
          <div>
            <dt className="text-xs text-slate-600">Completed in period</dt>
            <dd>{formatCount(cost?.completed)}</dd>
          </div>
        </dl>
      </div>
    </div>
  );
}
