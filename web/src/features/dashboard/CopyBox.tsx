import type { ReactNode } from "react";

import { Button } from "@/components/Button";

export const copyTextStyle = "min-w-0 font-mono text-xs leading-5 text-slate-900";

export function CopyBox({
  label,
  copied,
  busy,
  onCopy,
  children,
}: {
  label: string;
  copied?: boolean;
  busy?: boolean;
  onCopy: () => void;
  children: ReactNode;
}) {
  return (
    <div className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-2 rounded-lg bg-slate-50 p-2 ring-1 ring-inset ring-slate-200 sm:gap-3 sm:px-3">
      {children}
      <Button compact className="w-16" aria-label={label} aria-busy={busy} disabled={busy} onClick={onCopy}>
        {copied ? "Copied" : "Copy"}
      </Button>
    </div>
  );
}
