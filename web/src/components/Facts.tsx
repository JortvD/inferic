import type { ReactNode } from "react";

export function Facts({ rows }: { rows: readonly (readonly [string, ReactNode])[] }) {
  return (
    <dl className="divide-y divide-slate-100 text-sm">
      {rows.map(([label, value], index) => (
        <div
          key={label + "-" + index}
          className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] items-baseline gap-3 py-2.5 first:pt-0 last:pb-0"
        >
          <dt className="text-slate-600">{label}</dt>
          <dd className="text-right font-medium text-slate-800 tabular-nums [overflow-wrap:anywhere]">
            {value}
          </dd>
        </div>
      ))}
    </dl>
  );
}
