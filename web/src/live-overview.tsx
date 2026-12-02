import { useEffect, useId, useState, type ReactNode } from "react";
import { Area, AreaChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { apiFetch, errorMessage } from "./api";
import { Card, muted, Notice } from "./ui";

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
  output_tokens_per_second: number | null;
  prefill_tokens_per_second: number | null;
  prompt_tokens_per_second: number | null;
  live_requests: number;
  dispatched_requests: number;
  queued_requests: number;
  first_model_token_p50_ms: number | null;
  first_model_token_p95_ms: number | null;
  first_model_token_p99_ms: number | null;
  kv_cache_percent: number | null;
  gateway?: {
    cpu_percent: number | null;
    resident_memory_bytes: number | null;
    admission_limit: number;
  };
  pending_checkpoint_bytes: number;
  worker_checkpoint_buffer_bytes?: number;
  worker_checkpoint_peak_bytes?: number;
  confirmed_checkpoint_batches: number;
  confirmed_checkpoint_bytes: number;
  checkpoint_confirmed_at: number | null;
  checkpoint_failed_at: number | null;
  gpu_checkpoint_handoff: { worker_id: string; at: number; saved: boolean } | null;
  worker_id: string | null;
  worker: WorkerResources | null;
}

type ChartPoint = { timestamp_ms: number } &
  Partial<Pick<Sample, "output_tokens_per_second" | "prefill_tokens_per_second" | "prompt_tokens_per_second" | "live_requests" | "dispatched_requests" |
    "queued_requests" | "first_model_token_p50_ms" | "first_model_token_p95_ms" | "first_model_token_p99_ms" | "kv_cache_percent"> & WorkerResources>;
type ResourcePoint = { timestamp_ms: number } & WorkerResources;
type Series = { key: Exclude<keyof ChartPoint, "timestamp_ms">; label: string; color: string };
type ChartSummary = Partial<Record<Series["key"], number | null>>;
interface LiveHistory {
  samples: Sample[];
  latency: { p50_ms: number | null; p95_ms: number | null; p99_ms: number | null };
}
interface ResourceHistory {
  samples: ResourcePoint[];
  means: Pick<WorkerResources, "cpu_percent" | "gpu_percent" | "ram_used_bytes" | "vram_used_bytes">;
}

const throughput: Series = { key: "output_tokens_per_second", label: "Output", color: "#274ecc" };
const prefill: Series = { key: "prompt_tokens_per_second", label: "Prefill", color: "#0f766e" };
const uncached: Series = { key: "prefill_tokens_per_second", label: "Uncached input", color: "#4338ca" };
const requests = [
  { key: "live_requests", label: "Live", color: "#6d28d9" },
  { key: "dispatched_requests", label: "On worker", color: "#0369a1" },
  { key: "queued_requests", label: "Queued", color: "#b45309" },
] as const satisfies readonly Series[];
const latency = [
  { key: "first_model_token_p50_ms", label: "p50", color: "#a21caf" },
  { key: "first_model_token_p95_ms", label: "p95", color: "#7e22ce" },
  { key: "first_model_token_p99_ms", label: "p99", color: "#be123c" },
] as const satisfies readonly Series[];
const kvCache: Series = { key: "kv_cache_percent", label: "KV cache", color: "#0f766e" };
const cpu: Series = { key: "cpu_percent", label: "CPU", color: "#4f46e5" };
const gpu: Series = { key: "gpu_percent", label: "GPU", color: "#087552" };
const ram: Series = { key: "ram_used_bytes", label: "RAM used", color: "#0369a1" };
const vram: Series = { key: "vram_used_bytes", label: "VRAM used", color: "#7e22ce" };
const ranges = [1, 5, 15] as const;
const historyDate = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
const historyTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
const secondsTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
const minuteTime = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hour12: false });
const rate = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const percentAxis = (value: number) => rate.format(value) + "%";
const wholeNumber = new Intl.NumberFormat();
const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
const byteUnits = ["B", "KiB", "MiB", "GiB", "TiB"];

function byteUnit(bytes: number) {
  return bytes < 1024 ? 0 : Math.min(Math.floor(Math.log2(bytes) / 10), byteUnits.length - 1);
}

function formatBytes(bytes: number, unit = byteUnit(bytes), separator = " ") {
  return rate.format(bytes / 1024 ** unit) + separator + byteUnits[unit];
}

function useRange() {
  const [minutes, setMinutes] = useState<typeof ranges[number]>(5);
  const [result, setResult] = useState<{ minutes: number; history?: LiveHistory; error: string }>();

  useEffect(() => {
    const controller = new AbortController();
    let pending = false;
    async function refresh() {
      if (pending) return;
      pending = true;
      try {
        const response = await apiFetch("/api/metrics?minutes=" + minutes, { cache: "no-store", signal: controller.signal });
        if (!response.ok) throw new Error("Could not load live metrics (HTTP " + response.status + ").");
        const history: LiveHistory = await response.json();
        if (!controller.signal.aborted) {
          setResult({ minutes, history, error: "" });
        }
      } catch (error) {
        if (!controller.signal.aborted) setResult(previous => ({
          minutes, error: errorMessage(error),
          history: previous?.minutes === minutes ? previous.history : undefined,
        }));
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
  }, [minutes]);

  const current = result?.minutes === minutes ? result : undefined;
  return { visible: current?.history?.samples ?? [], latencyWindow: current?.history?.latency,
    error: current?.error, minutes, setMinutes };
}

function MetricChart({ title, unit, description, samples, series, format, formatAxis, summary, summaryLabel = "Window mean", maximum, capacity, empty = "Collecting samples…", discrete = false, step = false, historical = false }: {
  title: string;
  unit?: string;
  description: string;
  samples: ChartPoint[];
  series: readonly [Series, ...Series[]];
  format: (value: number) => string;
  formatAxis: (value: number) => string;
  summary?: ChartSummary;
  summaryLabel?: string;
  maximum?: number;
  capacity?: number | null;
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
  const count = samples.filter(sample => typeof sample[series[0].key] === "number").length;
  const hasGraph = count > 0;
  const started = samples[0]?.timestamp_ms ?? 0;
  const ended = latest?.timestamp_ms ?? started;
  const first = started === ended ? started - 1000 : started;
  const last = started === ended ? ended + 1000 : ended;
  const time = last - first < 120_000 ? secondsTime : last - first < 86_400_000 ? minuteTime : historyDate;
  const ticks = last - first < 8_000 ? [first, last] : [first, Math.round((first + last) / 2), last];

  return <Card title={title} titleId={id} compact>
    <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
      <span className="text-3xl font-semibold tracking-tight text-slate-950 tabular-nums">
        {typeof value === "number" ? format(value) : "—"}
      </span>
      {(unit || series.length > 1) && <span className="text-xs text-slate-600">
        {[unit, series.length > 1 ? series[0].label : undefined].filter(Boolean).join(" ")}
      </span>}
      {capacity != null && <span className="text-xs text-slate-600">of {formatBytes(capacity)}</span>}
      {series.slice(1).map(({ key, label, color }) => {
        const value = summarize(key);
        return <span key={key} className="flex items-center gap-1.5 text-xs text-slate-700">
          <span aria-hidden="true" className="w-2.5 border-t-2 border-dashed" style={{ borderColor: color }} />
          {typeof value === "number" ? format(value) : "—"} {label.toLowerCase()}
        </span>;
      })}
    </div>
    <p className="mt-1 text-xs leading-relaxed text-slate-600">{summaryLabel} · {description}</p>

    <div className="mt-2 h-36 min-w-0">
      {!hasGraph
        ? <p className="flex h-full items-center justify-center rounded-lg border border-dashed border-slate-200 px-3 text-center text-xs text-slate-600">{empty}</p>
        : <ResponsiveContainer width="100%" height="100%" minWidth={0}>
          <AreaChart data={samples} accessibilityLayer title={title} margin={{ left: 0, right: 8, top: 4, bottom: 0 }}>
            <CartesianGrid vertical={false} stroke="#e2e8f0" />
            <XAxis dataKey="timestamp_ms" type="number" domain={[first, last]} ticks={ticks}
              padding={{ left: 4, right: 15 }} tickFormatter={value => time.format(value)} tickLine={false} axisLine={false}
              tick={{ fill: "#475569", fontSize: 10 }} tickMargin={5} height={23} minTickGap={9} />
            <YAxis width={historical ? 46 : 36} tickCount={4} allowDecimals={!discrete} domain={[0, maximum ?? (max => Math.max(1, max))]}
              tickFormatter={formatAxis} tick={{ fill: "#475569", fontSize: 10 }} tickLine={false} axisLine={false} />
            <Tooltip labelFormatter={value => (historical ? historyTime : secondsTime).format(Number(value))}
              formatter={(value, name) => [format(Number(value)) + (unit === "%" ? "%" : unit ? " " + unit : ""), name]}
              contentStyle={{ fontSize: 12, borderRadius: 8, borderColor: "#e2e8f0" }} />
            {series.map(({ key, label, color }, index) => <Area key={key} dataKey={key} name={label} type={step ? "stepAfter" : "linear"}
              stroke={color} strokeWidth={2} fill={color} fillOpacity={index === 0 ? 0.12 : 0} dot={count === 1 ? { r: 3 } : false} connectNulls={false}
              strokeDasharray={index === 0 ? undefined : "4 3"} isAnimationActive={false} />)}
          </AreaChart>
        </ResponsiveContainer>}
    </div>
  </Card>;
}

function TimeRange<T extends number | "all">({ minutes, setMinutes, options }: {
  minutes: T; setMinutes: (range: T) => void; options: readonly T[];
}) {
  return <div role="group" aria-label="Chart time range"
    className="inline-flex h-8 shrink-0 items-stretch gap-0.5 rounded-lg border border-slate-300 bg-white p-0.5 shadow-xs">
    {options.map(range => <button key={range} type="button" aria-pressed={minutes === range}
      className="cursor-pointer rounded-md px-2.5 text-xs font-semibold whitespace-nowrap text-slate-800 hover:bg-slate-50 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent aria-pressed:bg-blue-50 aria-pressed:text-accent"
      onClick={() => setMinutes(range)}>
      {range === "all" ? "All" : range + "m"}
    </button>)}
  </div>;
}

function checkpointTime(at: number | null | undefined) {
  return at == null ? "—" : new Date(at * 1000).toLocaleString();
}

function MetricTiles({ stats }: { stats: readonly (readonly [string, string])[] }) {
  return <dl className="grid gap-3 sm:grid-cols-2 lg:grid-flow-col lg:auto-cols-fr lg:grid-cols-none">
    {stats.map(([label, value]) => <div key={label} className="rounded-lg bg-slate-50 p-3 ring-1 ring-inset ring-slate-200">
      <dt className="text-xs text-slate-600">{label}</dt>
      <dd className="mt-1 text-sm font-semibold tabular-nums">{value}</dd>
    </div>)}
  </dl>;
}

function GatewayOverview({ latest }: { latest?: Sample }) {
  const gateway = latest?.gateway;
  return <Card title="Gateway stats" titleId="gateway-stats-title">
    <MetricTiles stats={[
      ["Checkpoint cache", latest ? formatBytes(latest.pending_checkpoint_bytes) : "—"],
      ["Process CPU", gateway?.cpu_percent != null ? rate.format(gateway.cpu_percent) + "%" : "—"],
      ["Resident memory", gateway?.resident_memory_bytes != null ? formatBytes(gateway.resident_memory_bytes) : "—"],
      ["Admitted requests", latest && gateway ? `${wholeNumber.format(latest.live_requests)} / ${wholeNumber.format(gateway.admission_limit)}` : "—"],
    ]} />
  </Card>;
}

function Checkpointing({ samples, minutes }: { samples: Sample[]; minutes: number }) {
  const latest = samples.at(-1);
  const totals = samples.reduce((total, sample) => ({
    batches: total.batches + sample.confirmed_checkpoint_batches,
    bytes: total.bytes + sample.confirmed_checkpoint_bytes,
  }), { batches: 0, bytes: 0 });
  const handoff = latest?.gpu_checkpoint_handoff;
  const stats = [
    [`Confirmed in last ${minutes}m`, latest ? `${wholeNumber.format(totals.batches)} batches · ${formatBytes(totals.bytes)}` : "—"],
    ["Worker buffer", latest?.worker_checkpoint_buffer_bytes === undefined ? "—" : formatBytes(latest.worker_checkpoint_buffer_bytes)],
    ["Peak per active attempt", latest?.worker_checkpoint_peak_bytes === undefined ? "—" : formatBytes(latest.worker_checkpoint_peak_bytes)],
    ["Last confirmation", checkpointTime(latest?.checkpoint_confirmed_at)],
    ["Last checkpoint failure", checkpointTime(latest?.checkpoint_failed_at)],
  ] as const;
  return <Card title="Checkpointing" titleId="checkpointing-title">
    <MetricTiles stats={stats} />
    {handoff && <p className={"mt-3 " + muted}>
      GPU cache handoff for <a className="font-medium text-accent hover:underline" href={`/workers/${handoff.worker_id}`}>{handoff.worker_id.slice(0, 8)}</a>
      {" · "}{handoff.saved ? "Snapshot saved" : "No snapshot saved"}{" · "}{checkpointTime(handoff.at)}
    </p>}
  </Card>;
}

export default function LiveOverview({ summary, state }: { summary: ReactNode; state: ReactNode }) {
  const { visible, latencyWindow, error, minutes, setMinutes } = useRange();
  const workerSamples: ChartPoint[] = [];
  let previous: Sample | undefined;
  for (const sample of visible) {
    if (previous?.worker_id && sample.worker_id && previous.worker_id !== sample.worker_id) {
      workerSamples.push({ timestamp_ms: (previous.timestamp_ms + sample.timestamp_ms) / 2 });
    }
    workerSamples.push(sample);
    previous = sample;
  }
  return <>
    <section aria-labelledby="live-overview" className="space-y-4">
      <Card title="Live overview" titleId="live-overview" titleAside={state}>
        {summary}
      </Card>
      <div className="flex justify-end">
        <TimeRange minutes={minutes} setMinutes={setMinutes} options={ranges} />
      </div>
      {error && <Notice tone="warning">{error}{visible.length > 0 && " Showing the last available samples."}</Notice>}
      <div className="grid items-stretch gap-3 sm:grid-cols-2 lg:grid-cols-3">
        <MetricChart title="Prefill throughput" unit="tokens/s" description="All prompt tokens, including cache hits."
          samples={workerSamples} series={[prefill]} format={rate.format} formatAxis={compact.format} empty="Waiting for total prompt telemetry…" />
        <MetricChart title="Uncached input" unit="tokens/s" description="Prompt tokens computed on the worker."
          samples={workerSamples} series={[uncached]} format={rate.format} formatAxis={compact.format} empty="Waiting for uncached input telemetry…" />
        <MetricChart title="Output throughput" unit="tokens/s" description="Output tokens generated by the worker."
          samples={workerSamples} series={[throughput]} format={rate.format} formatAxis={compact.format} empty="Waiting for worker output telemetry…" />
        <MetricChart title="Time to first model token" unit="ms" description="Each point covers the preceding minute."
          samples={visible} series={latency} format={wholeNumber.format} formatAxis={compact.format}
          summaryLabel="Window percentiles" summary={{
            first_model_token_p50_ms: latencyWindow?.p50_ms,
            first_model_token_p95_ms: latencyWindow?.p95_ms,
            first_model_token_p99_ms: latencyWindow?.p99_ms,
          }} empty="Waiting for first model tokens…" step />
        <MetricChart title="Requests" description="All admitted requests, split by dispatch status."
          samples={visible} series={requests} format={rate.format}
          formatAxis={wholeNumber.format} discrete step />
        <MetricChart title="KV cache utilization" unit="%" description="Share of vLLM KV cache blocks in use."
          samples={workerSamples} series={[kvCache]} format={rate.format} formatAxis={percentAxis}
          maximum={100} empty="Waiting for vLLM KV cache telemetry…" step />
      </div>
    </section>
    <Checkpointing samples={visible} minutes={minutes} />
    <GatewayOverview latest={visible.at(-1)} />
  </>;
}

const workerRanges = [...ranges, "all"] as const;

export function WorkerResourcesCharts({ workerId, active }: { workerId: string; active: boolean }) {
  const [pickedRange, setRange] = useState<(typeof workerRanges)[number]>();
  const minutes = pickedRange ?? (active ? 5 : "all");
  const [result, setResult] = useState<{ worker: string; minutes: typeof minutes; history?: ResourceHistory; error: string }>();

  useEffect(() => {
    const controller = new AbortController();
    const range = minutes === "all" ? "" : "&minutes=" + minutes;
    let pending = false;
    async function refresh() {
      if (pending) return;
      pending = true;
      try {
        const response = await apiFetch("/api/workers/" + encodeURIComponent(workerId) + "/resources?summary=true" + range,
          { signal: controller.signal });
        if (!response.ok) throw new Error("Could not load worker telemetry (HTTP " + response.status + ").");
        const history: ResourceHistory = await response.json();
        if (!controller.signal.aborted) setResult({ worker: workerId, minutes, history, error: "" });
      } catch (error) {
        if (!controller.signal.aborted) setResult(previous => ({
          worker: workerId, minutes, error: errorMessage(error),
          history: previous?.worker === workerId && previous.minutes === minutes ? previous.history : undefined,
        }));
      } finally {
        pending = false;
      }
    }
    void refresh();
    const interval = active ? window.setInterval(refresh, 5_000) : undefined;
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [workerId, active, minutes]);

  const current = result?.worker === workerId && result.minutes === minutes ? result : undefined;
  const samples = current?.history?.samples ?? [];
  const means = current?.history?.means;
  const latest = samples.at(-1);
  const span = (latest?.timestamp_ms ?? 0) - (samples[0]?.timestamp_ms ?? 0);
  const gap = Math.max(12_000, span / 200);
  const hardware: ChartPoint[] = [];
  for (const sample of samples) {
    const previous = hardware.at(-1);
    if (previous && sample.timestamp_ms - previous.timestamp_ms > gap) {
      hardware.push({ timestamp_ms: Math.round((sample.timestamp_ms + previous.timestamp_ms) / 2) });
    }
    hardware.push(sample);
  }

  const memoryAxis = (key: "ram_total_bytes" | "vram_total_bytes") => {
    const unit = byteUnit(hardware.reduce((max, point) => Math.max(max, point[key] ?? 0), 0));
    return (value: number) => formatBytes(value, unit, " ");
  };
  const empty = !current ? "Loading worker telemetry…" :
    current.error && !samples.length ? "Worker telemetry could not be loaded." :
    samples.length ? "No samples for this metric." : active ? "Waiting for worker telemetry…" : "No telemetry was saved for this worker.";
  return <section aria-labelledby="worker-resources" className="space-y-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h2 id="worker-resources" className="text-lg font-semibold tracking-tight text-slate-950">Worker resources</h2>
        {latest && <p className="text-xs text-slate-600">Last sample {historyTime.format(latest.timestamp_ms)}</p>}
      </div>
      <TimeRange minutes={minutes} setMinutes={setRange} options={workerRanges} />
    </div>
    {current?.error && <Notice tone="warning">{current.error}{samples.length > 0 && " Showing the last available samples."}</Notice>}
    <div className="grid items-stretch gap-3 sm:grid-cols-2">
      <MetricChart title="CPU utilization" unit="%" description="Busy CPU time across the worker VM."
        samples={hardware} series={[cpu]} format={rate.format} formatAxis={percentAxis} summary={means} maximum={100} empty={empty} historical />
      <MetricChart title="GPU utilization" unit="%" description="Time the GPU spends executing work."
        samples={hardware} series={[gpu]} format={rate.format} formatAxis={percentAxis} summary={means} maximum={100} empty={empty} historical />
      <MetricChart title="RAM usage" description="Memory in use on the worker VM."
        samples={hardware} series={[ram]} format={formatBytes} formatAxis={memoryAxis("ram_total_bytes")}
        summary={means} capacity={latest?.ram_total_bytes} empty={empty} historical />
      <MetricChart title="VRAM usage" description="Device memory used by the GPU."
        samples={hardware} series={[vram]} format={formatBytes} formatAxis={memoryAxis("vram_total_bytes")}
        summary={means} capacity={latest?.vram_total_bytes} empty={empty} historical />
    </div>
  </section>;
}
