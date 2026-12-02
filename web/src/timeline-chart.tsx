import { useLayoutEffect, useRef, useState } from "react";
import { Button, link } from "./ui";

export type TimelinePoint = {
  id: string;
  at_ms: number;
  label: string;
  worker?: string;
  attempt?: number;
  code?: string;
};

export type TimelineInterval = TimelinePoint & { end: number; lane: "launch" | "wait" };

export function elapsed(ms: number) {
  if (ms < 1000) return Math.round(ms) + " ms";
  if (ms < 60_000) return (ms / 1000).toLocaleString(undefined, { maximumFractionDigits: 2 }) + " s";
  return Math.floor(ms / 60_000) + "m " + Math.floor(ms / 1000) % 60 + "s";
}

export function TimelineChart({ points, intervals, workerLinks }: {
  points: TimelinePoint[];
  intervals: TimelineInterval[];
  workerLinks: boolean;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const desiredScroll = useRef<number | null>(null);
  const [scale, setScale] = useState<number>();
  const [selectedId, setSelectedId] = useState<string>();
  const origin = points.reduce((first, point) => Math.min(first, point.at_ms),
    intervals.reduce((first, interval) => Math.min(first, interval.at_ms), Infinity));
  const end = points.reduce((last, point) => Math.max(last, point.at_ms),
    intervals.reduce((last, interval) => Math.max(last, interval.end), origin));
  const duration = Math.max(1000, end - origin);
  const padding = 28;
  function fit() {
    return Math.max(1, (viewport.current?.clientWidth ?? 520) - padding * 2) / duration;
  }
  useLayoutEffect(() => {
    if (scale === undefined && viewport.current) setScale(fit());
    if (desiredScroll.current != null && viewport.current) {
      viewport.current.scrollLeft = desiredScroll.current;
      desiredScroll.current = null;
    }
  });
  const px = scale ?? 0.1;
  function zoom(factor: number) {
    if (!viewport.current) return;
    const newScale = Math.min(Math.max(1, fit()), Math.max(fit() / 4, px * factor));
    if (newScale === px) return;
    const centre = viewport.current.clientWidth / 2;
    desiredScroll.current = Math.max(0, (viewport.current.scrollLeft + centre - padding) * newScale / px + padding - centre);
    setScale(newScale);
  }

  const x = (at: number) => padding + (at - origin) * px;
  const targetTick = Math.max(80 / px, duration / 120);
  const power = 10 ** Math.floor(Math.log10(targetTick));
  const step = ([1, 2, 5, 10].find(unit => unit * power >= targetTick) ?? 10) * power;
  const ticks = Array.from({ length: Math.floor(duration / step) + 1 }, (_, index) => index * step);
  const groups: TimelinePoint[][] = [];
  for (const point of [...points].sort((a, b) => a.at_ms - b.at_ms)) {
    const group = groups.at(-1);
    if (group && x(point.at_ms) - x(group[0].at_ms) < 27) group.push(point);
    else groups.push([point]);
  }
  const tracks: TimelineInterval[][] = [];
  for (const lane of ["launch", "wait"]) {
    const rows: TimelineInterval[][] = [];
    for (const interval of intervals.filter(interval => interval.lane === lane).sort((a, b) => a.at_ms - b.at_ms)) {
      const row = rows.find(row => x(row.at(-1)!.end) + 8 < x(interval.at_ms));
      if (row) row.push(interval);
      else rows.push([interval]);
    }
    tracks.push(...rows);
  }
  const selected: TimelinePoint | TimelineInterval | undefined = [...points, ...intervals].find(point => point.id === selectedId) ??
    points[0] ?? intervals[0];
  const selectedGroup = groups.find(group => group.some(point => point.id === selected?.id));

  return <div className="space-y-2.5">
    <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600">
      <div className="flex flex-wrap items-center gap-3">
        <span>Elapsed time</span>
        {tracks.some(track => track[0]?.lane === "launch") && <span className="flex items-center gap-1"><span className="size-2 rounded-sm bg-indigo-400" /> Launch</span>}
        {tracks.some(track => track[0]?.lane === "wait") && <span className="flex items-center gap-1"><span className="size-2 rounded-sm bg-amber-400" /> Wait</span>}
      </div>
      <div className="flex gap-1.5" aria-label="Timeline zoom">
        <Button className="min-h-7 px-2 py-0 text-xs" aria-label="Zoom out" onClick={() => zoom(0.5)}>−</Button>
        <Button className="min-h-7 px-2 py-0 text-xs" aria-label="Zoom in" onClick={() => zoom(2)}>+</Button>
        <Button className="min-h-7 px-2 py-0 text-xs" aria-label="Fit timeline" onClick={() => {
          if (viewport.current) viewport.current.scrollLeft = 0;
          setScale(fit());
        }}>Fit</Button>
      </div>
    </div>
    <div ref={viewport} tabIndex={0} role="region" aria-label="Scrollable request timeline"
      className="overflow-x-auto rounded-lg border border-slate-200 bg-slate-50/60 focus-visible:ring-2 focus-visible:ring-accent">
      <div className="relative min-w-full" style={{ width: duration * px + padding * 2, height: 66 + 28 * tracks.length }}>
        <div className="absolute top-11 h-px bg-slate-300" style={{ left: padding, width: duration * px }} />
        {ticks.map(tick => <div key={tick} aria-hidden="true" className="absolute inset-y-0 border-l border-slate-200"
          style={{ left: x(origin + tick) }}>
          <span className="absolute left-1 top-2 whitespace-nowrap text-[11px] tabular-nums text-slate-500">{elapsed(tick)}</span>
        </div>)}
        {groups.map(group => {
          const first = group[0];
          const active = group.some(point => point.id === selected?.id);
          const title = (group.length > 1 ? group.length + " events" : first.label) + " at +" + elapsed(first.at_ms - origin);
          return <button key={first.id} type="button" aria-label={title} aria-pressed={active} title={title}
            className={"absolute top-8 grid size-6 -translate-x-1/2 place-items-center rounded-full border text-xs font-semibold shadow-xs " +
              (active ? "border-accent bg-accent text-white" : "border-slate-300 bg-white text-slate-700 hover:border-accent")}
            style={{ left: x(first.at_ms) }} onClick={() => setSelectedId(first.id)}>
            {group.length > 1 ? group.length : <span className="size-1.5 rounded-full bg-current" />}
          </button>;
        })}
        {tracks.flatMap((track, row) => track.map(interval => {
          const title = interval.label + " · " + elapsed(interval.end - interval.at_ms);
          return <button key={interval.id} type="button"
            className={"absolute h-5 min-w-2 rounded border focus-visible:z-10 " +
              (interval.lane === "launch" ? "border-indigo-300 bg-indigo-100" : "border-amber-300 bg-amber-100") +
              (selected?.id === interval.id ? " ring-2 ring-accent" : " hover:brightness-95")}
            style={{ left: x(interval.at_ms), top: 63 + row * 28, width: x(interval.end) - x(interval.at_ms) }}
            title={title} aria-pressed={selected?.id === interval.id} aria-label={title}
            onClick={() => setSelectedId(interval.id)}
          />;
        }))}
      </div>
    </div>
    {selectedGroup && selectedGroup.length > 1 && <div aria-label="Events at this position" className="flex flex-wrap gap-1.5">
      {selectedGroup.map(point => <Button key={point.id} className="min-h-7 px-2 py-0 text-xs"
        aria-pressed={point.id === selected?.id} variant={point.id === selected?.id ? "primary" : "plain"}
        onClick={() => setSelectedId(point.id)}>{point.label}</Button>)}
    </div>}
    {selected && <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1 rounded-lg border border-slate-200 px-3 py-2 text-sm">
      <span className="font-medium">{selected.label}</span>
      <time className="tabular-nums text-slate-600" dateTime={new Date(selected.at_ms).toISOString()} title={new Date(selected.at_ms).toISOString()}>
        +{elapsed(selected.at_ms - origin)} · {new Date(selected.at_ms).toISOString().slice(11, 23)} UTC
      </time>
      {"end" in selected && typeof selected.end === "number" && <span>Duration {elapsed(selected.end - selected.at_ms)}</span>}
      {selected.attempt !== undefined && <span>Attempt {selected.attempt}</span>}
      {selected.worker && (workerLinks ? <a href={"/workers/" + selected.worker} className={link} title={selected.worker}>
        Worker {selected.worker.slice(0, 8)}</a> : <span title={selected.worker}>Worker {selected.worker.slice(0, 8)}</span>)}
      {selected.code && <span className="text-xs text-slate-600">{selected.code.replaceAll("_", " ")}</span>}
    </div>}
  </div>;
}
