import { formatDateTime } from "@/lib/format";
import { useId } from "react";
import {
  Area,
  AreaChart,
  CartesianGrid,
  ReferenceLine,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

import { Card } from "@/components/Card";

import { formatBytes, historyDate, minuteTime, secondsTime } from "./format";
import type { ChartPoint, ChartSummary, Series } from "./types";

export function MetricChart({
  title,
  unit,
  description,
  samples,
  series,
  format,
  formatAxis,
  summary,
  summaryLabel = "Window mean",
  maximum,
  reference,
  capacity,
  empty = "Collecting samples…",
  discrete = false,
  step = false,
  historical = false,
}: {
  title: string;
  unit?: string;
  description: string;
  samples: ChartPoint[];
  series: readonly [Series, ...Series[]];
  format: (value: number) => string;
  formatAxis: (value: number) => string;
  summary?: ChartSummary | undefined;
  summaryLabel?: string;
  maximum?: number;
  reference?: number;
  capacity?: number | null | undefined;
  empty?: string;
  discrete?: boolean;
  step?: boolean;
  historical?: boolean;
}) {
  const id = useId();
  const latest = samples.at(-1);
  const summarize = (key: Series["key"]) => {
    if (summary) return summary[key];
    let sum = 0;
    let count = 0;
    for (const sample of samples) {
      const value = sample[key];
      if (typeof value === "number") {
        sum += value;
        count += 1;
      }
    }
    return count ? sum / count : null;
  };
  const value = summarize(series[0].key);
  const counts = series.map(({ key }) => samples.filter((sample) => typeof sample[key] === "number").length);
  const hasGraph = counts.some((count) => count > 0);
  const started = samples[0]?.timestamp_ms ?? 0;
  const ended = latest?.timestamp_ms ?? started;
  const first = started === ended ? started - 1000 : started;
  const last = started === ended ? ended + 1000 : ended;
  const time = last - first < 120_000 ? secondsTime : last - first < 86_400_000 ? minuteTime : historyDate;
  const ticks = last - first < 8_000 ? [first, last] : [first, Math.round((first + last) / 2), last];

  return (
    <Card title={title} titleId={id} compact>
      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
        <span className="text-3xl font-semibold tracking-tight text-slate-950 tabular-nums">
          {typeof value === "number" ? format(value) : "—"}
        </span>
        {(unit || series.length > 1) && (
          <span className="text-xs text-slate-600">
            {[unit, series.length > 1 ? series[0].label : undefined].filter(Boolean).join(" ")}
          </span>
        )}
        {capacity != null && <span className="text-xs text-slate-600">of {formatBytes(capacity)}</span>}
        {series.slice(1).map(({ key, label, color }) => {
          const value = summarize(key);
          return (
            <span key={key} className="flex items-center gap-1.5 text-xs text-slate-700">
              <span
                aria-hidden="true"
                className="w-2.5 border-t-2 border-dashed"
                style={{ borderColor: color }}
              />
              {typeof value === "number" ? format(value) : "—"} {label}
            </span>
          );
        })}
      </div>
      <p className="mt-1 text-xs leading-relaxed text-slate-600">
        {summaryLabel} · {description}
      </p>

      <div className={historical ? "mt-2 h-36 min-w-0" : "mt-auto h-38 min-w-0 pt-2"}>
        {!hasGraph ? (
          <p className="flex h-full items-center justify-center rounded-lg border border-dashed border-slate-200 px-3 text-center text-xs text-slate-600">
            {empty}
          </p>
        ) : (
          <ResponsiveContainer width="100%" height="100%" minWidth={0}>
            <AreaChart
              data={samples}
              accessibilityLayer
              title={title}
              margin={{ left: 0, right: 8, top: 4, bottom: 0 }}
            >
              <CartesianGrid vertical={false} stroke="#e2e8f0" />
              <XAxis
                dataKey="timestamp_ms"
                type="number"
                domain={[first, last]}
                ticks={ticks}
                padding={{ left: 4, right: 15 }}
                tickFormatter={(value) => time.format(Number(value))}
                tickLine={false}
                axisLine={false}
                tick={{ fill: "#475569", fontSize: 10 }}
                tickMargin={5}
                height={23}
                minTickGap={9}
              />
              <YAxis
                width={historical ? 46 : 36}
                tickCount={4}
                allowDecimals={!discrete}
                domain={[0, maximum ?? ((max) => Math.max(1, max))]}
                tickFormatter={formatAxis}
                tick={{ fill: "#475569", fontSize: 10 }}
                tickLine={false}
                axisLine={false}
              />
              <Tooltip
                labelFormatter={(value) =>
                  historical ? formatDateTime(Number(value), "second") : secondsTime.format(Number(value))
                }
                formatter={(value, name) => [
                  format(Number(value)) + (unit === "%" ? "%" : unit ? " " + unit : ""),
                  name,
                ]}
                contentStyle={{ fontSize: 12, borderRadius: 8, borderColor: "#e2e8f0" }}
              />
              {reference != null && <ReferenceLine y={reference} stroke="#b45309" strokeDasharray="4 3" />}
              {series.map(({ key, label, color }, index) => (
                <Area
                  key={key}
                  dataKey={key}
                  name={label}
                  type={step ? "stepAfter" : "linear"}
                  stroke={color}
                  strokeWidth={2}
                  fill={color}
                  fillOpacity={index === 0 ? 0.12 : 0}
                  dot={counts[index] === 1 ? { r: 3 } : false}
                  connectNulls={false}
                  {...(index === 0 ? {} : { strokeDasharray: "4 3" })}
                  isAnimationActive={false}
                />
              ))}
            </AreaChart>
          </ResponsiveContainer>
        )}
      </div>
    </Card>
  );
}
