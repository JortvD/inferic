import type { ReactNode } from "react";

export function Instructions({ children }: { children: ReactNode }) {
  return (
    <ol className="list-decimal space-y-2.5 pl-5 text-sm leading-relaxed text-slate-700 marker:font-semibold marker:text-slate-500 [overflow-wrap:anywhere]">
      {children}
    </ol>
  );
}
