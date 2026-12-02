import type { ReactNode } from "react";

import { Button } from "@/components/Button";

export const copyTextStyle = "min-w-0 font-mono text-xs leading-5 text-slate-900";

export function CopyBox({
  label,
  heading,
  copied,
  busy,
  onCopy,
  children,
}: {
  label: string;
  heading?: string;
  copied?: boolean;
  busy?: boolean;
  onCopy: () => void;
  children: ReactNode;
}) {
  return (
    <div className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-2 rounded-lg bg-slate-50 p-2 ring-1 ring-inset ring-slate-200 sm:gap-3 sm:px-3">
      {heading ? <h3 className="self-center text-xs font-medium text-slate-600">{heading}</h3> : children}
      <Button compact className="w-16" aria-label={label} aria-busy={busy} disabled={busy} onClick={onCopy}>
        {copied ? "Copied" : "Copy"}
      </Button>
      {heading && <div className="col-span-2 min-w-0">{children}</div>}
    </div>
  );
}
