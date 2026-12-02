import type { ReactNode } from "react";

import { surface } from "./styles";

export function Card({
  title,
  children,
  action,
  titleAside,
  id,
  titleId,
  compact = false,
}: {
  title?: string;
  children: ReactNode;
  action?: ReactNode;
  titleAside?: ReactNode;
  id?: string;
  titleId?: string;
  compact?: boolean;
}) {
  return (
    <section
      id={id}
      className={surface + (compact ? " p-3 sm:p-4" : " p-4 sm:p-6")}
      aria-labelledby={titleId}
    >
      {title && (
        <div
          className={
            "flex items-center justify-between gap-x-1.5 gap-y-2 sm:gap-x-3 " +
            (compact ? "mb-2 " : "mb-4 ") +
            (titleAside ? "" : "flex-wrap")
          }
        >
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
            <h2 id={titleId} className="text-base font-semibold leading-tight tracking-tight text-slate-950">
              {title}
            </h2>
            {titleAside}
          </div>
          {action && <div className={"ml-auto min-w-0 " + (titleAside ? "shrink-0" : "")}>{action}</div>}
        </div>
      )}
      {children}
    </section>
  );
}
