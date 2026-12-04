import { useLayoutEffect, useRef, useState } from "react";

import { Button } from "@/components/Button";

import { elapsed } from "./format";
import { timelineExtent, timelineLayout, timelinePadding } from "./layout";
import { lanes } from "./model";
import { TimelineSelection } from "./TimelineSelection";
import type { Stage } from "./types";

export function TimelineChart({ stages, workerLinks }: { stages: Stage[]; workerLinks: boolean }) {
  const viewport = useRef<HTMLDivElement>(null);
  const desiredScroll = useRef<number | null>(null);
  const [width, setWidth] = useState(520);
  const [scale, setScale] = useState<number>();
  const [selectedId, setSelectedId] = useState<string>();
  const { origin, duration } = timelineExtent(stages);
  const fit = Math.max(1, width - timelinePadding * 2) / duration;
  const px = scale ?? fit;

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node) return;
    const update = () => setWidth(node.clientWidth);
    const observer = new ResizeObserver(update);
    observer.observe(node);
    update();
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    if (desiredScroll.current != null && viewport.current) {
      viewport.current.scrollLeft = desiredScroll.current;
      desiredScroll.current = null;
    }
  }, [px]);

  function zoom(factor: number) {
    if (!viewport.current) return;
    const next = Math.min(Math.max(1, fit), Math.max(fit / 4, px * factor));
    if (next === px) return;
    const center = viewport.current.clientWidth / 2;
    desiredScroll.current = Math.max(
      0,
      ((viewport.current.scrollLeft + center - timelinePadding) * next) / px + timelinePadding - center,
    );
    setScale(next);
  }

  const { x, ticks, attempts } = timelineLayout(stages, origin, duration, px);
  const selected = stages.find((stage) => stage.id === selectedId) ?? stages[0];

  if (!selected) return null;

  return (
    <div className="min-w-0 space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600">
        <span>Elapsed time</span>
        <div className="flex gap-1.5" role="group" aria-label="Timeline zoom">
          <Button aria-label="Zoom out" onClick={() => zoom(0.5)}>
            −
          </Button>
          <Button aria-label="Zoom in" onClick={() => zoom(2)}>
            +
          </Button>
          <Button
            aria-label="Fit timeline"
            onClick={() => {
              if (viewport.current) viewport.current.scrollLeft = 0;
              setScale(undefined);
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
        <div className="relative min-w-full pb-2 pt-8" style={{ width: duration * px + timelinePadding * 2 }}>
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
          {attempts.map(({ attempt, lanes: tracks }) => (
            <section key={attempt ?? 0} aria-label={attempt == null ? "Request" : `Attempt ${attempt}`}>
              <h3 className="sticky left-0 z-10 w-fit rounded-r bg-slate-100 px-2 py-1 text-xs font-semibold">
                {attempt == null ? "Request" : `Attempt ${attempt}`}
              </h3>
              {tracks.map(({ lane, rows }) => (
                <div key={lane}>
                  <div className="sticky left-0 z-10 w-fit px-2 py-1 text-xs font-medium text-slate-700">
                    {lanes[lane].label}
                  </div>
                  {rows.map((row, index) => (
                    <div className="relative h-6" key={index}>
                      {row.stages.map((stage) => {
                        const title = `${stage.label} · ${elapsed(stage.duration_ms)}`;
                        const active = selected.id === stage.id;
                        return (
                          <button
                            key={stage.id}
                            type="button"
                            aria-label={title}
                            aria-pressed={active}
                            title={title}
                            className={`absolute top-0 h-5 min-w-2.5 truncate rounded border px-0.5 text-left text-[11px] focus-visible:z-10 focus-visible:outline-2 focus-visible:outline-accent ${lanes[lane].color} ${active ? "ring-2 ring-accent" : "hover:brightness-95"} ${stage.approximate ? "border-dashed" : ""}`}
                            style={{ left: x(stage.start_ms), width: x(stage.end_ms) - x(stage.start_ms) }}
                            onClick={() => setSelectedId(stage.id)}
                          >
                            {x(stage.end_ms) - x(stage.start_ms) > 40 ? stage.label : ""}
                          </button>
                        );
                      })}
                    </div>
                  ))}
                </div>
              ))}
            </section>
          ))}
        </div>
      </div>
      <TimelineSelection selected={selected} origin={origin} workerLinks={workerLinks} />
      <details>
        <summary className="cursor-pointer rounded text-sm font-medium focus-visible:outline-2 focus-visible:outline-accent">
          Chronological steps ({stages.length})
        </summary>
        <ol className="mt-1 max-h-72 overflow-y-auto rounded-lg border border-slate-200">
          {stages.map((stage) => (
            <li key={stage.id} className="border-b border-slate-100 last:border-b-0">
              <button
                type="button"
                aria-pressed={selected.id === stage.id}
                className="grid w-full grid-cols-[auto_minmax(0,1fr)] items-baseline gap-2 px-2 py-1.5 text-left text-sm hover:bg-slate-50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent aria-pressed:bg-slate-100"
                onClick={() => setSelectedId(stage.id)}
              >
                <span className="tabular-nums text-slate-600">+{elapsed(stage.start_ms - origin)}</span>
                <span>
                  {stage.label}
                  {stage.attempt == null ? "" : ` · Attempt ${stage.attempt}`}
                </span>
              </button>
            </li>
          ))}
        </ol>
      </details>
    </div>
  );
}
