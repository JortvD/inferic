import type { ReactNode } from "react";

export function DataTable({
  label,
  columns,
  children,
  compact = false,
}: {
  label: string;
  columns: readonly (string | { label: string; content: ReactNode })[];
  children: ReactNode;
  compact?: boolean;
}) {
  return (
    <div
      className="relative overflow-x-auto rounded-lg border border-slate-200"
      tabIndex={0}
      role="region"
      aria-label={label}
    >
      <table className="w-full border-collapse text-left text-sm tabular-nums">
        <thead className="bg-slate-50 text-xs font-medium whitespace-nowrap text-slate-700">
          <tr>
            {columns.map((column) => (
              <th
                key={typeof column === "string" ? column : column.label}
                scope="col"
                className={compact ? "px-3 py-2 font-semibold" : "px-3.5 py-2.5 font-semibold"}
              >
                {typeof column === "string" ? column : column.content}
              </th>
            ))}
          </tr>
        </thead>
        <tbody
          className={
            "divide-y divide-slate-100 border-t border-slate-200 [&_tr:hover]:bg-slate-50/80 " +
            (compact ? "[&_td]:px-3 [&_td]:py-1.5" : "[&_td]:px-3.5 [&_td]:py-2.5")
          }
        >
          {children}
        </tbody>
      </table>
    </div>
  );
}
