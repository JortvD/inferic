import { useMemo } from "react";
import {
  CartesianGrid,
  Line,
  LineChart,
  ReferenceArea,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

import { Card } from "@/components/Card";
import { muted } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { buildChartPoints } from "./chartPoints";
import { decimal } from "./format";
import type { Evidence } from "./types";

const charts = [
  {
    title: "GPU usage and host CPU",
    fields: [
      ["gpu", "GPU %", "#2563eb"],
      ["cpu", "Host CPU %", "#0f766e"],
    ],
  },
  {
    title: "VRAM and worker power",
    fields: [
      ["vram", "VRAM GiB", "#7c3aed"],
      ["power", "Power W", "#c2410c"],
    ],
  },
  {
    title: "GPU clocks and engine CPU",
    fields: [
      ["sm", "SM MHz", "#2563eb"],
      ["memory", "Memory MHz", "#9333ea"],
      ["engineCpu", "Engine CPU %", "#0f766e"],
    ],
  },
  {
    title: "Requests",
    fields: [
      ["running", "Engine running", "#2563eb"],
      ["waiting", "Engine waiting", "#c2410c"],
      ["inFlight", "Harness in flight", "#0f766e"],
    ],
  },
] as const;

export function BenchmarkTimeline({
  events,
  end,
  range,
  select,
  candidate,
}: {
  events: Evidence[];
  end: number;
  range: number | null;
  select: (ms: number) => void;
  candidate: string | undefined;
}) {
  const points = useMemo(() => buildChartPoints(events, end), [events, end]);
  const candidatePoints = candidate ? events.filter((event) => event.candidate === candidate) : [];
  const first = candidatePoints[0];
  const last = candidatePoints.at(-1);
  const selection: [number, number] | null =
    range == null
      ? first && last
        ? [first.offset_ms, last.offset_ms]
        : null
      : [Math.max(0, range - 15_000), Math.min(end, range + 15_000)];
  return (
    <Card title="Machine and engine usage" titleId="benchmark-timeline">
      <p className={muted}>
        All charts share the worker’s elapsed timeline. Select a point to inspect the surrounding 30 seconds
        of requests and logs.
      </p>
      {points.length === 0 ? (
        <p className={"mt-4 " + muted}>Waiting for samples.</p>
      ) : (
        <div className="mt-5 grid gap-4 lg:grid-cols-2">
          {charts.map((chart) => (
            <div key={chart.title} className="min-w-0 rounded-lg border border-slate-100 p-2">
              <h3 className="px-2 text-sm font-semibold">{chart.title}</h3>
              <p className="flex flex-wrap gap-3 px-2 text-xs">
                {chart.fields.map(([, name, color]) => (
                  <span key={name} style={{ color }}>
                    {name}
                  </span>
                ))}
              </p>
              <div className="h-40">
                <ResponsiveContainer width="100%" height="100%">
                  <LineChart
                    data={points}
                    margin={{ top: 12, right: 4, bottom: 0, left: 0 }}
                    onClick={(state) => {
                      const point = Number(state.activeLabel);
                      if (state.activeLabel != null && Number.isFinite(point)) select(point);
                    }}
                  >
                    <CartesianGrid vertical={false} stroke="#e2e8f0" />
                    <XAxis
                      type="number"
                      dataKey="time"
                      domain={[0, end]}
                      allowDataOverflow
                      tickFormatter={(n) => `${Math.round(n / 60000)}m`}
                      tick={{ fontSize: 11 }}
                    />
                    <YAxis yAxisId="left" width={39} tick={{ fontSize: 11 }} domain={[0, "auto"]} />
                    <YAxis
                      yAxisId="right"
                      orientation="right"
                      width={44}
                      tick={{ fontSize: 11 }}
                      domain={[0, "auto"]}
                    />
                    <Tooltip
                      labelFormatter={(n) => elapsed(Number(n))}
                      formatter={(value, name) => [decimal(Number(value)), name]}
                    />
                    {selection && (
                      <ReferenceArea
                        x1={selection[0]}
                        x2={selection[1]}
                        yAxisId="left"
                        fill="#60a5fa"
                        fillOpacity={0.18}
                      />
                    )}
                    {chart.fields.map(([key, name, color]) => (
                      <Line
                        key={key}
                        dataKey={key}
                        name={name}
                        stroke={color}
                        yAxisId={key === "power" || key === "engineCpu" ? "right" : "left"}
                        dot={false}
                        connectNulls={false}
                        isAnimationActive={false}
                      />
                    ))}
                  </LineChart>
                </ResponsiveContainer>
              </div>
            </div>
          ))}
        </div>
      )}
    </Card>
  );
}
