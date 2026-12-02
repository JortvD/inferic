import type { ReactNode } from "react";

export function MetricTiles({ stats }: { stats: readonly (readonly [string, ReactNode])[] }) {
  return (
    <dl className="grid gap-2 min-[375px]:grid-cols-2 lg:grid-cols-3">
      {stats.map(([label, value]) => (
        <div
          key={label}
          className="min-w-0 rounded-lg bg-slate-50 px-3 py-2.5 ring-1 ring-inset ring-slate-200"
        >
          <dt className="text-xs text-slate-600">{label}</dt>
          <dd className="mt-1 text-sm font-medium leading-snug tabular-nums text-slate-950">{value}</dd>
        </div>
      ))}
    </dl>
  );
}
