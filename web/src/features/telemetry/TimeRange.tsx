export function TimeRange<T extends number | "all">({
  minutes,
  setMinutes,
  options,
}: {
  minutes: T;
  setMinutes: (range: T) => void;
  options: readonly T[];
}) {
  return (
    <div
      role="group"
      aria-label="Chart time range"
      className="inline-flex h-8 shrink-0 items-stretch gap-0.5 rounded-lg border border-slate-300 bg-white p-0.5 shadow-xs"
    >
      {options.map((range) => (
        <button
          key={range}
          type="button"
          aria-pressed={minutes === range}
          className="cursor-pointer rounded-md px-2.5 text-xs font-semibold whitespace-nowrap text-slate-800 hover:bg-slate-50 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent aria-pressed:bg-blue-50 aria-pressed:text-accent"
          onClick={() => setMinutes(range)}
        >
          {range === "all" ? "All" : range + "m"}
        </button>
      ))}
    </div>
  );
}
