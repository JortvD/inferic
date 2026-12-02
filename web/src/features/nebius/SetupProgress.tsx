export const setupSteps = [
  "Service account",
  "Connect credentials",
  "Object Storage",
  "Review and start",
  "Stage artifacts",
];

export function SetupProgress({ active, complete }: { active: number; complete: boolean }) {
  return (
    <div className="mb-4 space-y-2 sm:mb-5">
      {!complete && (
        <p className="text-xs font-medium text-slate-600 sm:hidden">
          Step {active + 1} of {setupSteps.length}
        </p>
      )}
      <ol className="grid grid-cols-5 gap-1.5 xl:gap-2" aria-label="Nebius setup steps">
        {setupSteps.map((label, index) => {
          const current = index === active && !complete;
          const done = index < active || complete;
          return (
            <li
              key={label}
              aria-current={current ? "step" : undefined}
              className={
                "flex min-w-0 flex-wrap items-center gap-1.5 rounded-md border-t-4 sm:rounded-lg sm:border sm:border-t-4 sm:px-2 sm:py-2.5 sm:text-xs xl:px-3 " +
                (current
                  ? "border-blue-200 border-t-accent bg-blue-50 font-semibold text-accent"
                  : done
                    ? "border-slate-200 border-t-emerald-500 text-slate-700"
                    : "border-slate-200 text-slate-600")
              }
            >
              <span
                aria-hidden="true"
                className={
                  "hidden size-6 shrink-0 place-items-center rounded-full font-semibold tabular-nums sm:grid " +
                  (current
                    ? "bg-accent text-white"
                    : done
                      ? "bg-emerald-50 text-emerald-800"
                      : "bg-slate-100")
                }
              >
                {done ? "✓" : index + 1}
              </span>
              <span className="sr-only [overflow-wrap:anywhere] sm:not-sr-only">
                {label}
                {done && <span className="sr-only"> completed</span>}
              </span>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
