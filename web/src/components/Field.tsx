import { cloneElement, useId } from "react";
import type { ReactElement, ReactNode } from "react";

export function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: ReactNode;
  children: ReactElement<{ id?: string; "aria-describedby"?: string }>;
}) {
  const id = useId();
  const hintId = id + "-hint";
  const description = [children.props["aria-describedby"], hint ? hintId : undefined]
    .filter(Boolean)
    .join(" ");
  return (
    <div className="grid min-w-0 content-start gap-1.5">
      <label htmlFor={id} className="text-sm font-medium text-slate-800">
        {label}
      </label>
      {cloneElement(children, { id, ...(description ? { "aria-describedby": description } : {}) })}
      {hint && (
        <p id={hintId} className="text-xs leading-relaxed text-slate-600 [overflow-wrap:anywhere]">
          {hint}
        </p>
      )}
    </div>
  );
}
