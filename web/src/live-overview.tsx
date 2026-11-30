import { useEffect, useId, useState } from "react";
import { Area, AreaChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { errorMessage } from "./api";
import { Button, Card, muted, Notice } from "./ui";

interface WorkerResources {
  cpu_percent: number | null;
  gpu_percent: number | null;
  ram_used_bytes: number | null;
  ram_total_bytes: number | null;
  vram_used_bytes: number | null;
  vram_total_bytes: number | null;
}

interface Sample {
  timestamp_ms: number;
  tokens_per_second: number;
  live_requests: number;
  dispatched_requests: number;
  pending_checkpoint_bytes: number;
  worker_id?: string | null;
  worker?: WorkerResources | null;
}

type ChartPoint = Sample & Partial<WorkerResources>;

type Series = { key: Exclude<keyof ChartPoint, "timestamp_ms" | "worker" | "worker_id">; label: string; color: string };

const throughput: Series = { key: "tokens_per_second", label: "Output", color: "#274ecc" };
const requests = [
  { key: "live_requests", label: "Live", color: "#6d28d9" },
  { key: "dispatched_requests", label: "On worker", color: "#0369a1" },
] satisfies [Series, Series];
const cache: Series = { key: "pending_checkpoint_bytes", label: "Pending bytes", color: "#0f766e" };
const cpu: Series = { key: "cpu_percent", label: "CPU", color: "#4f46e5" };
const gpu: Series = { key: "gpu_percent", label: "GPU", color: "#087552" };
const ram: Series = { key: "ram_used_bytes", label: "RAM used", color: "#0369a1" };
const vram: Series = { key: "vram_used_bytes", label: "VRAM used", color: "#7e22ce" };
const ranges = [1, 5, 15] as const;
const secondsTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
const minuteTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hour12: false });
const rate = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const wholeNumber = new Intl.NumberFormat();
const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
const byteUnits = ["B", "KiB", "MiB", "GiB", "TiB"];

function byteUnit(bytes: number) {
  return bytes < 1024 ? 0 : Math.min(Math.floor(Math.log2(bytes) / 10), byteUnits.length - 1);
}

function formatBytes(bytes: number, unit = byteUnit(bytes), separator = " ") {
  return rate.format(bytes / 1024 ** unit) + separator + byteUnits[unit];
}

function useMetrics() {
  const [samples, setSamples] = useState<Sample[]>([]);
  const [error, setError] = useState("");

  useEffect(() => {
    const controller = new AbortController();
    let pending = false;
    async function refresh() {
      if (pending) return;
      pending = true;
      try {
        const response = await fetch("/api/metrics", { cache: "no-store", signal: controller.signal });
        if (!response.ok) throw new Error("Could not load live metrics (HTTP " + response.status + ").");
        const points: Sample[] = await response.json();
        if (!controller.signal.aborted) {
          setSamples(points);
          setError("");
        }
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      } finally {
        pending = false;
      }
    }
    void refresh();
    const interval = window.setInterval(refresh, 2_000);
    return () => {
      controller.abort();
      window.clearInterval(interval);
    };
  }, []);

  return { samples, error };
}

function MetricChart({ title, unit, description, samples, series, format, formatAxis, maximum, capacity, empty = "Collecting samples…", discrete = false, step = false }: {
  title: string;
  unit?: string;
  description: string;
  samples: ChartPoint[];
  series: readonly [Series, ...Series[]];
  format: (value: number) => string;
  formatAxis: (value: number) => string;
  maximum?: number;
  capacity?: number | null;
  empty?: string;
  discrete?: boolean;
  step?: boolean;
}) {
  const id = useId();
  const latest = samples.at(-1);
  const value = latest?.[series[0].key];
  const hasGraph = samples.filter(sample => typeof sample[series[0].key] === "number").length >= 2;
  const first = samples[0]?.timestamp_ms ?? 0;
  const last = latest?.timestamp_ms ?? first;
  const time = last - first < 120_000 ? secondsTime : minuteTime;
  const ticks = last - first < 8_000 ? [first, last] : [first, Math.round((first + last) / 2), last];

  return <Card title={title} titleId={id}>
    <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
      <span className="text-3xl font-semibold tracking-tight text-slate-950 tabular-nums">
        {typeof value === "number" ? format(value) : "—"}
      </span>
      {unit && <span className="text-xs text-slate-600">{unit}</span>}
      {capacity != null && <span className="text-xs text-slate-600">of {formatBytes(capacity)}</span>}
      {series.slice(1).map(({ key, label, color }) => <span key={key} className="flex items-center gap-1.5 text-xs text-slate-700">
        <span aria-hidden="true" className="w-2.5 border-t-2 border-dashed" style={{ borderColor: color }} />
        {typeof latest?.[key] === "number" ? format(latest[key]) : "—"} {label.toLowerCase()}
      </span>)}
    </div>
    <p className="mt-1 text-xs leading-relaxed text-slate-600 lg:min-h-9">{description}</p>

    <div className="mt-3 h-36 min-w-0">
      {!hasGraph
        ? <p className="flex h-full items-center justify-center rounded-lg border border-dashed border-slate-200 px-3 text-center text-xs text-slate-600">{empty}</p>
        : <ResponsiveContainer width="100%" height="100%" minWidth={0}>
          <AreaChart data={samples} accessibilityLayer title={title} margin={{ left: 0, right: 15, top: 5, bottom: 0 }}>
            <CartesianGrid vertical={false} stroke="#e2e8f0" />
            <XAxis dataKey="timestamp_ms" type="number" domain={[first, last]} ticks={ticks}
              padding={{ left: 7, right: 12 }} tickFormatter={value => time.format(value)} tickLine={false} axisLine={false}
              tick={{ fill: "#475569", fontSize: 10 }} tickMargin={8} minTickGap={9} />
            <YAxis width={56} tickCount={4} allowDecimals={!discrete} domain={[0, maximum ?? (max => Math.max(1, max))]}
              tickFormatter={formatAxis} tick={{ fill: "#475569", fontSize: 10 }} tickLine={false} axisLine={false} />
            <Tooltip labelFormatter={value => secondsTime.format(Number(value))}
              formatter={(value, name) => [format(Number(value)) + (unit === "%" ? "%" : unit ? " " + unit : ""), name]}
              contentStyle={{ fontSize: 12, borderRadius: 8, borderColor: "#e2e8f0" }} />
            {series.map(({ key, label, color }, index) => <Area key={key} dataKey={key} name={label} type={step ? "stepAfter" : "linear"}
              stroke={color} strokeWidth={2} fill={color} fillOpacity={index === 0 ? 0.12 : 0} dot={false}
              strokeDasharray={index === 0 ? undefined : "4 3"} isAnimationActive={false} />)}
          </AreaChart>
        </ResponsiveContainer>}
    </div>
  </Card>;
}

export default function LiveOverview() {
  const { samples, error } = useMetrics();
  const [minutes, setMinutes] = useState<typeof ranges[number]>(5);
  const last = samples.at(-1)?.timestamp_ms;
  const visible = last === undefined ? [] : samples.filter(({ timestamp_ms }) => timestamp_ms >= last - minutes * 60_000);
  const cacheUnit = byteUnit(visible.reduce((max, { pending_checkpoint_bytes }) => Math.max(max, pending_checkpoint_bytes), 0));
  const hardware: ChartPoint[] = [];
  let previous: Sample | undefined;
  for (const sample of visible) {
    if (previous?.worker_id && sample.worker_id && previous.worker_id !== sample.worker_id) {
      hardware.push({ ...sample, timestamp_ms: (previous.timestamp_ms + sample.timestamp_ms) / 2, worker_id: null, worker: null });
    }
    hardware.push({ ...sample, ...sample.worker });
    previous = sample;
  }
  const latestWorker = visible.at(-1)?.worker;
  const memoryAxis = (key: "ram_total_bytes" | "vram_total_bytes") => {
    const unit = byteUnit(hardware.reduce((max, point) => Math.max(max, point[key] ?? 0), 0));
    return (value: number) => formatBytes(value, unit, "\u00a0");
  };
  const percent = (value: number) => rate.format(value);
  const percentAxis = (value: number) => rate.format(value) + "%";
  const workerEmpty = latestWorker ? "Waiting for more worker samples…" : "Worker telemetry is unavailable.";
  return <section aria-labelledby="live-overview" className="space-y-5">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h2 id="live-overview" className="text-lg font-semibold tracking-tight text-slate-950">Live overview</h2>
        {last !== undefined && <p className={muted}>Last sample at {secondsTime.format(last)}</p>}
      </div>
      <div role="group" aria-label="Chart time range" className="flex gap-1 rounded-lg border border-slate-200 bg-white p-1">
        {ranges.map(range => <Button key={range} variant="plain" aria-pressed={minutes === range}
          className="min-h-7 px-2 py-0.5 text-xs aria-pressed:bg-blue-100" onClick={() => setMinutes(range)}>
          {range}m
        </Button>)}
      </div>
    </div>
    {error && <Notice tone="warning">{error}{samples.length > 0 && " Showing the last available samples."}</Notice>}
    <div className="grid items-stretch gap-4 sm:grid-cols-2 lg:grid-cols-3">
      <MetricChart title="Output throughput" unit="tokens/s" description="New output tokens checkpointed by the gateway."
        samples={visible} series={[throughput]} format={value => rate.format(value)} formatAxis={value => compact.format(value)} />
      <MetricChart title="Live requests" description="All admitted requests, including those waiting for a worker."
        samples={visible} series={requests} format={value => wholeNumber.format(value)}
        formatAxis={value => wholeNumber.format(value)} discrete step />
      <MetricChart title="Pending checkpoints" description="Output awaiting Object Storage confirmation."
        samples={visible} series={[cache]} format={formatBytes}
        formatAxis={value => formatBytes(value, cacheUnit, "\u00a0")} discrete step />
    </div>
    <section aria-labelledby="worker-resources" className="space-y-3">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h3 id="worker-resources" className="text-lg font-semibold tracking-tight text-slate-950">Worker resources</h3>
        {!latestWorker && <p className="text-xs text-slate-600">No current worker sample</p>}
      </div>
      <div className="grid items-stretch gap-4 sm:grid-cols-2">
        <MetricChart title="CPU utilization" unit="%" description="Busy CPU time across the worker VM."
          samples={hardware} series={[cpu]} format={percent} formatAxis={percentAxis} maximum={100} empty={workerEmpty} />
        <MetricChart title="GPU utilization" unit="%" description="Time the GPU spends executing work."
          samples={hardware} series={[gpu]} format={percent} formatAxis={percentAxis} maximum={100} empty={workerEmpty} />
        <MetricChart title="RAM usage" description="Memory in use on the worker VM."
          samples={hardware} series={[ram]} format={formatBytes} formatAxis={memoryAxis("ram_total_bytes")}
          capacity={latestWorker?.ram_total_bytes} empty={workerEmpty} />
        <MetricChart title="VRAM usage" description="Device memory used by the GPU."
          samples={hardware} series={[vram]} format={formatBytes} formatAxis={memoryAxis("vram_total_bytes")}
          capacity={latestWorker?.vram_total_bytes} empty={workerEmpty} />
      </div>
    </section>
  </section>;
}

