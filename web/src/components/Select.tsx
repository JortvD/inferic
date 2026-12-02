import type { SelectHTMLAttributes } from "react";

import { control } from "./styles";

export function Select({
  compact = false,
  className = "",
  ...props
}: SelectHTMLAttributes<HTMLSelectElement> & { compact?: boolean }) {
  const size = compact
    ? "h-8 min-w-0 rounded-lg border border-slate-300 bg-white px-2.5 text-xs font-semibold text-slate-800 shadow-xs hover:bg-slate-50"
    : control;
  return <select {...props} className={size + " " + className} />;
}
