import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { createPortal } from "react-dom";

export function OfferNote({ label, children }: { label: string; children: ReactNode }) {
  const [position, setPosition] = useState<{ left: number; top: number }>();
  useEffect(() => {
    if (!position) return;
    const dismiss = () => setPosition(undefined);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    return () => {
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [position]);
  return (
    <span
      tabIndex={0}
      title={label}
      className="inline-block rounded-sm focus-visible:outline-2 focus-visible:outline-accent"
      onFocus={(event) => {
        const rect = event.currentTarget.getBoundingClientRect();
        setPosition({ left: Math.max(8, Math.min(rect.right, window.innerWidth - 8)), top: rect.top });
      }}
      onBlur={() => setPosition(undefined)}
      onKeyDown={(event) => {
        if (event.key === "Escape") setPosition(undefined);
      }}
    >
      {children}
      <span className="sr-only"> · {label}</span>
      {position &&
        createPortal(
          <span
            aria-hidden="true"
            className="pointer-events-none fixed z-50 max-w-56 -translate-x-full -translate-y-full rounded bg-slate-950 px-2 py-1 text-xs text-white shadow-sm"
            style={position}
          >
            {label}
          </span>,
          document.body,
        )}
    </span>
  );
}
