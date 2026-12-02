import type { TimelineInterval, TimelinePoint } from "./types";

export const timelinePadding = 28;

export function timelineExtent(points: TimelinePoint[], intervals: TimelineInterval[]) {
  const origin = points.reduce(
    (first, point) => Math.min(first, point.at_ms),
    intervals.reduce((first, interval) => Math.min(first, interval.at_ms), Infinity),
  );
  const end = points.reduce(
    (last, point) => Math.max(last, point.at_ms),
    intervals.reduce((last, interval) => Math.max(last, interval.end), origin),
  );
  const duration = Math.max(1000, end - origin);
  return { origin, duration };
}

export function timelineLayout(
  points: TimelinePoint[],
  intervals: TimelineInterval[],
  origin: number,
  duration: number,
  px: number,
) {
  const x = (at: number) => timelinePadding + (at - origin) * px;
  const targetTick = Math.max(80 / px, duration / 120);
  const power = 10 ** Math.floor(Math.log10(targetTick));
  const step = ([1, 2, 5, 10].find((unit) => unit * power >= targetTick) ?? 10) * power;
  const ticks = Array.from({ length: Math.floor(duration / step) + 1 }, (_, index) => index * step);
  const groups: [TimelinePoint, ...TimelinePoint[]][] = [];
  for (const point of [...points].sort((a, b) => a.at_ms - b.at_ms)) {
    const group = groups.at(-1);
    if (group && x(point.at_ms) - x(group[0].at_ms) < 27) group.push(point);
    else groups.push([point]);
  }
  const tracks: TimelineInterval[][] = [];
  for (const lane of ["launch", "wait"]) {
    const rows: [TimelineInterval, ...TimelineInterval[]][] = [];
    for (const interval of intervals
      .filter((interval) => interval.lane === lane)
      .sort((a, b) => a.at_ms - b.at_ms)) {
      const row = rows.find((track) => x((track.at(-1) ?? track[0]).end) + 8 < x(interval.at_ms));
      if (row) row.push(interval);
      else rows.push([interval]);
    }
    tracks.push(...rows);
  }
  return { x, ticks, groups, tracks };
}
