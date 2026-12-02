import type { ReactNode } from "react";

import { Button } from "@/components/Button";

export const copyTextStyle = "min-w-0 font-mono text-xs leading-5 text-slate-900";

export function CopyBox({
  label,
  buttonBelow = false,
  copied,
  busy,
  onCopy,
  children,
}: {
  label: string;
  buttonBelow?: boolean;
  copied?: boolean;
  busy?: boolean;
  onCopy: () => void;
  children: ReactNode;
}) {
  return (
    <div
      className={
        "grid items-start gap-2 rounded-lg bg-slate-50 p-2 ring-1 ring-inset ring-slate-200 sm:gap-3 sm:px-3 " +
        (buttonBelow ? "grid-cols-1" : "grid-cols-[minmax(0,1fr)_auto]")
      }
    >
      {children}
      <Button
        compact
        className="ml-auto w-16"
        aria-label={label}
        aria-busy={busy}
        disabled={busy}
        onClick={onCopy}
      >
        {copied ? "Copied" : "Copy"}
      </Button>
    </div>
  );
}
