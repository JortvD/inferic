import { lanes } from "./model";
import type { Lane, Stage } from "./types";

export const timelinePadding = 24;

export function timelineExtent(stages: Stage[]) {
  const origin = stages[0]?.start_ms ?? 0;
  const end = stages.reduce((last, stage) => Math.max(last, stage.end_ms), origin);
  return { origin, duration: Math.max(1000, end - origin) };
}

export function timelineLayout(stages: Stage[], origin: number, duration: number, px: number) {
  const x = (at: number) => timelinePadding + (at - origin) * px;
  const targetTick = Math.max(80 / px, duration / 120);
  const power = 10 ** Math.floor(Math.log10(targetTick));
  const step = ([1, 2, 5, 10].find((unit) => unit * power >= targetTick) ?? 10) * power;
  const ticks = Array.from({ length: Math.floor(duration / step) + 1 }, (_, index) => index * step);
  const attempts = [...new Set(stages.map((stage) => stage.attempt))].sort((a, b) => (a ?? 0) - (b ?? 0));

  return {
    x,
    ticks,
    attempts: attempts.map((attempt) => ({
      attempt,
      lanes: (Object.keys(lanes) as Lane[]).flatMap((lane) => {
        const rows: { end: number; stages: Stage[] }[] = [];
        for (const stage of stages) {
          if (stage.attempt !== attempt || stage.lane !== lane) continue;
          const end = Math.max(x(stage.end_ms), x(stage.start_ms) + 10);
          const row = rows.find((row) => row.end + 4 < x(stage.start_ms));
          if (row) {
            row.stages.push(stage);
            row.end = end;
          } else {
            rows.push({ end, stages: [stage] });
          }
        }
        return rows.length ? [{ lane, rows }] : [];
      }),
    })),
  };
}
