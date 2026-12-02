import { useCallback, useLayoutEffect, useRef, useState } from "react";

import { Button } from "@/components/Button";

import { elapsed } from "./format";
import { timelineExtent, timelineLayout, timelinePadding } from "./layout";
import { TimelineSelection } from "./TimelineSelection";
import type { TimelineInterval, TimelinePoint } from "./types";

export function TimelineChart({
  points,
  intervals,
  workerLinks,
}: {
  points: TimelinePoint[];
  intervals: TimelineInterval[];
  workerLinks: boolean;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const desiredScroll = useRef<number | null>(null);
  const [scale, setScale] = useState<number>();
  const [selectedId, setSelectedId] = useState<string>();
  const { origin, duration } = timelineExtent(points, intervals);
  const padding = timelinePadding;
  const fit = useCallback(
    () => Math.max(1, (viewport.current?.clientWidth ?? 520) - timelinePadding * 2) / duration,
    [duration],
  );
  useLayoutEffect(() => {
    if (scale === undefined && viewport.current) setScale(fit());
    if (desiredScroll.current != null && viewport.current) {
      viewport.current.scrollLeft = desiredScroll.current;
      desiredScroll.current = null;
    }
  }, [fit, scale]);
  const px = scale ?? 0.1;
  function zoom(factor: number) {
    if (!viewport.current) return;
    const newScale = Math.min(Math.max(1, fit()), Math.max(fit() / 4, px * factor));
    if (newScale === px) return;
    const centre = viewport.current.clientWidth / 2;
    desiredScroll.current = Math.max(
      0,
      ((viewport.current.scrollLeft + centre - padding) * newScale) / px + padding - centre,
    );
    setScale(newScale);
  }

  const { x, ticks, groups, tracks } = timelineLayout(points, intervals, origin, duration, px);
  const selected: TimelinePoint | TimelineInterval | undefined =
    [...points, ...intervals].find((point) => point.id === selectedId) ?? points[0] ?? intervals[0];
  const selectedGroup = groups.find((group) => group.some((point) => point.id === selected?.id));

  return (
    <div className="space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600">
        <div className="flex flex-wrap items-center gap-3">
          <span>Elapsed time</span>
          {tracks.some((track) => track[0]?.lane === "launch") && (
            <span className="flex items-center gap-1">
              <span className="size-2 rounded-sm bg-indigo-400" /> Launch
            </span>
          )}
          {tracks.some((track) => track[0]?.lane === "wait") && (
            <span className="flex items-center gap-1">
              <span className="size-2 rounded-sm bg-amber-400" /> Wait
            </span>
          )}
        </div>
        <div className="flex gap-1.5" aria-label="Timeline zoom">
          <Button className="min-h-7 px-2 py-0 text-xs" aria-label="Zoom out" onClick={() => zoom(0.5)}>
            −
          </Button>
          <Button className="min-h-7 px-2 py-0 text-xs" aria-label="Zoom in" onClick={() => zoom(2)}>
            +
          </Button>
          <Button
            className="min-h-7 px-2 py-0 text-xs"
            aria-label="Fit timeline"
            onClick={() => {
              if (viewport.current) viewport.current.scrollLeft = 0;
              setScale(fit());
            }}
          >
            Fit
          </Button>
        </div>
      </div>
      <div
        ref={viewport}
        tabIndex={0}
        role="region"
        aria-label="Scrollable request timeline"
        className="overflow-x-auto rounded-lg border border-slate-200 bg-slate-50/60 focus-visible:ring-2 focus-visible:ring-accent"
      >
        <div
          className="relative min-w-full"
          style={{ width: duration * px + padding * 2, height: 66 + 28 * tracks.length }}
        >
          <div
            className="absolute top-11 h-px bg-slate-300"
            style={{ left: padding, width: duration * px }}
          />
          {ticks.map((tick) => (
            <div
              key={tick}
              aria-hidden="true"
              className="absolute inset-y-0 border-l border-slate-200"
              style={{ left: x(origin + tick) }}
            >
              <span className="absolute left-1 top-2 whitespace-nowrap text-[11px] tabular-nums text-slate-500">
                {elapsed(tick)}
              </span>
            </div>
          ))}
          {groups.map((group) => {
            const first = group[0];
            const active = group.some((point) => point.id === selected?.id);
            const title =
              (group.length > 1 ? group.length + " events" : first.label) +
              " at +" +
              elapsed(first.at_ms - origin);
            return (
              <button
                key={first.id}
                type="button"
                aria-label={title}
                aria-pressed={active}
                title={title}
                className={
                  "absolute top-8 grid size-6 -translate-x-1/2 place-items-center rounded-full border text-xs font-semibold shadow-xs " +
                  (active
                    ? "border-accent bg-accent text-white"
                    : "border-slate-300 bg-white text-slate-700 hover:border-accent")
                }
                style={{ left: x(first.at_ms) }}
                onClick={() => setSelectedId(first.id)}
              >
                {group.length > 1 ? group.length : <span className="size-1.5 rounded-full bg-current" />}
              </button>
            );
          })}
          {tracks.flatMap((track, row) =>
            track.map((interval) => {
              const title = interval.label + " · " + elapsed(interval.end - interval.at_ms);
              return (
                <button
                  key={interval.id}
                  type="button"
                  className={
                    "absolute h-5 min-w-2 rounded border focus-visible:z-10 " +
                    (interval.lane === "launch"
                      ? "border-indigo-300 bg-indigo-100"
                      : "border-amber-300 bg-amber-100") +
                    (selected?.id === interval.id ? " ring-2 ring-accent" : " hover:brightness-95")
                  }
                  style={{
                    left: x(interval.at_ms),
                    top: 63 + row * 28,
                    width: x(interval.end) - x(interval.at_ms),
                  }}
                  title={title}
                  aria-pressed={selected?.id === interval.id}
                  aria-label={title}
                  onClick={() => setSelectedId(interval.id)}
                />
              );
            }),
          )}
        </div>
      </div>
      {selectedGroup && selectedGroup.length > 1 && (
        <div aria-label="Events at this position" className="flex flex-wrap gap-1.5">
          {selectedGroup.map((point) => (
            <Button
              key={point.id}
              className="min-h-7 px-2 py-0 text-xs"
              aria-pressed={point.id === selected?.id}
              variant={point.id === selected?.id ? "primary" : "plain"}
              onClick={() => setSelectedId(point.id)}
            >
              {point.label}
            </Button>
          ))}
        </div>
      )}
      {selected && <TimelineSelection selected={selected} origin={origin} workerLinks={workerLinks} />}
    </div>
  );
}
