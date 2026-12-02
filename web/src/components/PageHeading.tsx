import type { ReactNode } from "react";

import { muted } from "./styles";

export function PageHeading({
  title,
  description,
  action,
  level = 1,
}: {
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  level?: 1 | 2;
}) {
  const Heading = level === 1 ? "h1" : "h2";
  return (
    <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-3">
      <div className="min-w-0">
        <Heading
          className={
            "font-semibold tracking-tight text-slate-950 " +
            (level === 1 ? "text-3xl sm:text-[2rem]" : "text-xl sm:text-2xl")
          }
        >
          {title}
        </Heading>
        {description && <p className={"mt-1 " + muted}>{description}</p>}
      </div>
      {action}
    </div>
  );
}
