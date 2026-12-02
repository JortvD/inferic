export function ProgressBar({ label, fraction }: { label: string; fraction?: number }) {
  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuenow={fraction === undefined ? undefined : Math.floor(fraction * 100)}
      className="relative h-2.5 overflow-hidden rounded-full bg-slate-200"
    >
      {fraction === undefined ? (
        <div className="absolute inset-0 bg-blue-200 motion-safe:animate-pulse" />
      ) : (
        <div
          className="h-full rounded-full bg-blue-600 motion-safe:transition-[width]"
          style={{ width: `${fraction * 100}%` }}
        />
      )}
    </div>
  );
}
