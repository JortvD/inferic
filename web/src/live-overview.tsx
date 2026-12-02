import { useEffect, useId, useState, type ReactNode } from "react";
import { Area, AreaChart, CartesianGrid, ReferenceLine, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { apiFetch, errorMessage } from "./api";
import type { Status } from "./dashboard";
import { formatPrice } from "./format";
import { Card, link, muted, Notice } from "./ui";

interface WorkerResources {
  cpu_percent: number | null;
  gpu_percent: number | null;
  ram_used_bytes: number | null;
  ram_total_bytes: number | null;
  vram_used_bytes: number | null;
  vram_total_bytes: number | null;
}

interface EngineResources {
  running: number | null;
  waiting: number | null;
  max_num_seqs: number | null;
  kv_capacity_tokens: number | null;
}

type EngineCounters = Record<"preemptions" | "drafts" | "draft_tokens" | "accepted_tokens" |
  "finish_stop" | "finish_length" | "finish_abort", number | null>;

interface Sample {
  timestamp_ms: number;
  output_tokens_per_second: number | null;
  prefill_tokens_per_second: number | null;
  live_requests: number;
  queued_requests: number;
  oldest_queued_ms: number | null;
  idle_deadline_ms: number | null;
  first_useful_output_p50_ms: number | null;
  first_useful_output_p95_ms: number | null;
  decode_p10: number | null;
  decode_p50: number | null;
  first_model_token_p95_ms: number | null;
  checkpoint_lag_ms: number | null;
  output_cost_per_million_usd: number | null;
  kv_cache_percent: number | null;
  prefix_cache_hit_percent: number | null;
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
  worker: (WorkerResources & { engine?: EngineResources }) | null;
}

type ChartPoint = { timestamp_ms: number } &
  Partial<Pick<Sample, "output_tokens_per_second" | "prefill_tokens_per_second" | "live_requests" |
    "queued_requests" | "first_useful_output_p50_ms" | "first_useful_output_p95_ms" | "first_model_token_p95_ms" |
    "decode_p10" | "decode_p50" | "kv_cache_percent" | "checkpoint_lag_ms" | "output_cost_per_million_usd" |
    "prefix_cache_hit_percent"> & WorkerResources>;
type ResourcePoint = { timestamp_ms: number } & WorkerResources;
type Series = { key: Exclude<keyof ChartPoint, "timestamp_ms">; label: string; color: string };
type ChartSummary = Partial<Record<Series["key"], number | null>>;

interface LatencyWindow {
  p50_ms: number | null;
  p95_ms: number | null;
}
interface LiveHistory {
  samples: Sample[];
  latency: LatencyWindow;
  useful_output?: LatencyWindow;
  timing?: {
    decode_p10: number | null;
    decode_p50: number | null;
    queue_p95_ms: number | null;
    prefill_p95_ms: number | null;
  };
  checkpoint?: {
    batches: number;
    upload_ms: number;
    credit_wait_ms: number;
    retries: number;
    peak_buffer_bytes: number;
  };
  engine?: EngineCounters;
  stream_reconnects?: number;
  totals?: {
    completed: number;
    failed: number;
    incomplete: number;
    active_keys: number;
    recovered_24h: number;
    spot_interruptions_24h: number;
    worker_spend_microusd: number | null;
  } | null;
}
interface ResourceHistory {
  samples: ResourcePoint[];
  means: Pick<WorkerResources, "cpu_percent" | "gpu_percent" | "ram_used_bytes" | "vram_used_bytes">;
}

const throughput: Series = { key: "output_tokens_per_second", label: "Output", color: "#274ecc" };
const prefill: Series = { key: "prefill_tokens_per_second", label: "Uncached input", color: "#4338ca" };
const hitRate: Series = { key: "prefix_cache_hit_percent", label: "Cache hits", color: "#0f766e" };
const requests = [
  { key: "live_requests", label: "In flight", color: "#6d28d9" },
  { key: "queued_requests", label: "Queued", color: "#b45309" },
] as const satisfies readonly Series[];
const latency = [
  { key: "first_useful_output_p50_ms", label: "p50", color: "#a21caf" },
  { key: "first_useful_output_p95_ms", label: "p95", color: "#7e22ce" },
  { key: "first_model_token_p95_ms", label: "First model token p95", color: "#0369a1" },
] as const satisfies readonly Series[];
const decode = [
  { key: "decode_p50", label: "p50", color: "#274ecc" },
  { key: "decode_p10", label: "p10", color: "#b45309" },
] as const satisfies readonly Series[];
const kvCache: Series = { key: "kv_cache_percent", label: "KV cache", color: "#0f766e" };
const checkpointLag: Series = { key: "checkpoint_lag_ms", label: "Checkpoint lag", color: "#b45309" };
const outputCost: Series = { key: "output_cost_per_million_usd", label: "GPU cost", color: "#087552" };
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
const dollars = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 2 });
const secondsFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const seconds = (ms: number) => secondsFormat.format(ms / 1000);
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
  return { history: current?.history, error: current?.error, minutes, setMinutes };
}

function MetricChart({ title, unit, description, samples, series, format, formatAxis, summary, summaryLabel = "Window mean", maximum, reference, capacity, empty = "Collecting samples…", discrete = false, step = false, historical = false }: {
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
  reference?: number;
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
  const counts = series.map(({ key }) => samples.filter(sample => typeof sample[key] === "number").length);
  const hasGraph = counts.some(count => count > 0);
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
          {typeof value === "number" ? format(value) : "—"} {label}
        </span>;
      })}
    </div>
    <p className="mt-1 text-xs leading-relaxed text-slate-600">{summaryLabel} · {description}</p>

    <div className={historical ? "mt-2 h-36 min-w-0" : "mt-auto h-38 min-w-0 pt-2"}>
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
            {reference != null && <ReferenceLine y={reference} stroke="#b45309" strokeDasharray="4 3" />}
            {series.map(({ key, label, color }, index) => <Area key={key} dataKey={key} name={label} type={step ? "stepAfter" : "linear"}
              stroke={color} strokeWidth={2} fill={color} fillOpacity={index === 0 ? 0.12 : 0} dot={counts[index] === 1 ? { r: 3 } : false} connectNulls={false}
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

function relativeTime(at: number | null | undefined, now: number) {
  if (at == null) return "—";
  return <time dateTime={new Date(at * 1000).toISOString()} title={new Date(at * 1000).toLocaleString()}>
    {duration(now - at * 1000)} ago
  </time>;
}

function duration(ms: number) {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  if (seconds < 60) return seconds + " s";
  if (seconds < 3600) return Math.floor(seconds / 60) + " min";
  return Math.floor(seconds / 3600) + " hr " + Math.floor(seconds % 3600 / 60) + " min";
}

function count(value: number | null | undefined) {
  return value == null ? "—" : wholeNumber.format(value);
}

function percentage(value: number | null | undefined) {
  return value == null ? "—" : percentAxis(value);
}

function usedMemory(used?: number | null, total?: number | null) {
  if (used == null) return "—";
  if (total == null) return formatBytes(used);
  const unit = byteUnit(total);
  return rate.format(used / 1024 ** unit) + " / " + formatBytes(total, unit);
}

function MetricTiles({ stats }: { stats: readonly (readonly [string, ReactNode])[] }) {
  return <dl className="grid gap-2 min-[375px]:grid-cols-2 lg:grid-cols-3">
    {stats.map(([label, value]) => <div key={label} className="min-w-0 rounded-lg bg-slate-50 px-3 py-2.5 ring-1 ring-inset ring-slate-200">
      <dt className="text-xs text-slate-600">{label}</dt>
      <dd className="mt-1 text-sm font-medium leading-snug tabular-nums text-slate-950">{value}</dd>
    </div>)}
  </dl>;
}

function WorkerOverview({ status, latest, totals, state, details, now }: {
  status: Status; latest?: Sample; totals?: LiveHistory["totals"]; state: ReactNode; details: ReactNode; now: number;
}) {
  const current = status.current_worker;
  const placement = current?.offer ?? (["ready", "booting", "allocating"].includes(status.worker.state)
    ? status.worker.placement : null);
  const sameWorker = current != null && latest?.worker_id === current.id;
  const resources = sameWorker ? latest?.worker : null;
  const spend = sameWorker ? totals?.worker_spend_microusd : null;
  const readyFor = current?.ready_ms != null && status.worker.state === "ready"
    ? duration(now - (current.started_at * 1000 + current.ready_ms)) + " ready" : "—";
  const untilIdle = sameWorker && !status.paused && status.requests === 0 && !status.schedule_status.active &&
    status.worker.state === "ready" && latest?.idle_deadline_ms != null
    ? Math.max(0, Math.ceil((latest.idle_deadline_ms - now) / 1000)) : null;
  return <Card title="Worker" titleId="live-worker-title" titleAside={state}>
    <MetricTiles stats={[
      ["GPU and region", placement ? <>
        {placement.gpu} · {placement.region}
        {current && <> · <a className={link} href={`/workers/${current.id}`}>{current.id.slice(0, 8)}</a></>}
      </> : "—"],
      ["Uptime and idle shutdown", untilIdle == null ? readyFor :
        `${readyFor} · stops in ${Math.floor(untilIdle / 60)}:${String(untilIdle % 60).padStart(2, "0")} if idle`],
      ["Estimated worker spend", placement ? <>
        {spend != null && <>{dollars.format(spend / 1_000_000)} at </>}{formatPrice(placement.gpu_hour_microusd)} / GPU-hr
      </> : "—"],
      ["GPU utilization and VRAM", resources ? `${percentage(resources.gpu_percent)} util · ${usedMemory(resources.vram_used_bytes, resources.vram_total_bytes)}` : "—"],
      ["Host CPU and RAM", resources ? `${percentage(resources.cpu_percent)} CPU · ${usedMemory(resources.ram_used_bytes, resources.ram_total_bytes)} RAM` : "—"],
      ["Spot interruptions (24h)", <>
        {count(totals?.spot_interruptions_24h)}
        {status.current_worker_penalty_percent != null && <> · {percentage(status.current_worker_penalty_percent)} offer penalty</>}
      </>],
    ]} />
    {details}
  </Card>;
}

function EngineOverview({ engine, counters, timing, minutes }: {
  engine?: EngineResources; counters?: EngineCounters; timing?: LiveHistory["timing"]; minutes: number;
}) {
  const accepted = counters?.accepted_tokens;
  const drafted = counters?.draft_tokens;
  const steps = counters?.drafts;
  const acceptance = accepted != null && drafted ? accepted / drafted * 100 : null;
  const tokensPerStep = accepted != null && steps ? 1 + accepted / steps : null;
  const millis = (value: number | null | undefined) => value == null ? "—" : rate.format(value) + " ms";
  return <Card title="vLLM" titleId="live-engine-title" action={<span className="text-xs text-slate-600">Last {minutes}m</span>}>
    <MetricTiles stats={[
      ["MTP acceptance", tokensPerStep == null ? percentage(acceptance) :
        `${percentage(acceptance)} · ${rate.format(tokensPerStep)} tokens/step`],
      ["Engine batch", engine?.running != null || engine?.waiting != null
        ? `${count(engine?.running)} running · ${count(engine?.waiting)} waiting · max ${count(engine?.max_num_seqs)}` : "—"],
      ["KV capacity", engine?.kv_capacity_tokens != null ? count(engine.kv_capacity_tokens) + " tokens" : "—"],
      ["Engine preemptions", count(counters?.preemptions)],
      ["Queue / prefill p95", `${millis(timing?.queue_p95_ms)} / ${millis(timing?.prefill_p95_ms)}`],
      ["Finish reasons", counters?.finish_stop == null && counters?.finish_length == null && counters?.finish_abort == null
        ? "—" : `${count(counters.finish_stop)} stop · ${count(counters.finish_length)} length · ${count(counters.finish_abort)} abort`],
    ]} />
  </Card>;
}

function Checkpointing({ history, minutes, now }: { history?: LiveHistory; minutes: number; now: number }) {
  const latest = history?.samples.at(-1);
  const checkpoint = history?.checkpoint;
  const totals = history?.samples.reduce((total, sample) => ({
    batches: total.batches + sample.confirmed_checkpoint_batches,
    bytes: total.bytes + sample.confirmed_checkpoint_bytes,
    peak: Math.max(total.peak, sample.worker_checkpoint_peak_bytes ?? 0),
  }), { batches: 0, bytes: 0, peak: checkpoint?.peak_buffer_bytes ?? 0 });
  const recovered = history?.totals?.recovered_24h;
  const handoff = latest?.gpu_checkpoint_handoff;
  return <Card title="Checkpointing" titleId="checkpointing-title" action={<span className="text-xs text-slate-600">Last {minutes}m</span>}>
    <MetricTiles stats={[
      ["Buffered", latest && totals ? `Worker ${latest.worker_checkpoint_buffer_bytes == null ? "—" : formatBytes(latest.worker_checkpoint_buffer_bytes)} (peak ${formatBytes(totals.peak)}) · gateway ${formatBytes(latest.pending_checkpoint_bytes)}` : "—"],
      ["Inference stalled by checkpointing", checkpoint ? count(checkpoint.credit_wait_ms) + " ms" : "—"],
      ["Upload", checkpoint ? `${checkpoint.batches ? rate.format(checkpoint.upload_ms / checkpoint.batches) + " ms average" : "—"} · ${count(checkpoint.retries)} retries` : "—"],
      ["Confirmed", totals ? `${count(totals.batches)} batches · ${formatBytes(totals.bytes)}` : "—"],
      ["Last confirmed / last failure", latest ? <>
        {relativeTime(latest.checkpoint_confirmed_at, now)} · {latest.checkpoint_failed_at == null ? "None" : relativeTime(latest.checkpoint_failed_at, now)}
      </> : "—"],
      ["Recovered requests (24h)", recovered == null ? "—" : <a className={link} href="/requests?recovered=true">{count(recovered)}</a>],
    ]} />
    {handoff && <p className={"mt-3 " + muted}>
      GPU cache handoff for <a className={link} href={`/workers/${handoff.worker_id}`}>{handoff.worker_id.slice(0, 8)}</a>
      {" · "}{handoff.saved ? "Snapshot saved" : "No snapshot saved"}{" · "}{relativeTime(handoff.at, now)}
    </p>}
  </Card>;
}

function GatewayOverview({ history, minutes }: { history?: LiveHistory; minutes: number }) {
  const latest = history?.samples.at(-1);
  const gateway = latest?.gateway;
  const totals = history?.totals;
  return <Card title="Gateway" titleId="gateway-stats-title" action={<span className="text-xs text-slate-600">Last {minutes}m</span>}>
    <MetricTiles stats={[
      ["Admitted", latest && gateway ? `${count(latest.live_requests)} / ${count(gateway.admission_limit)}` : "—"],
      ["Oldest queued request", latest?.oldest_queued_ms != null ? duration(latest.oldest_queued_ms) : "—"],
      ["Outcomes", totals ? `${count(totals.completed)} completed · ${count(totals.failed)} failed · ${count(totals.incomplete)} incomplete` : "—"],
      ["Active keys", count(totals?.active_keys)],
      ["Stream reconnects", count(history?.stream_reconnects)],
      ["Process", gateway ? `${percentage(gateway.cpu_percent)} CPU · ${gateway.resident_memory_bytes == null ? "—" : formatBytes(gateway.resident_memory_bytes)}` : "—"],
    ]} />
  </Card>;
}

const chartRow = "grid items-stretch gap-3 md:grid-cols-3 [&>section]:flex [&>section]:flex-col";

export default function LiveOverview({ status, details, state }: { status: Status; details: ReactNode; state: ReactNode }) {
  const { history, error, minutes, setMinutes } = useRange();
  const visible = history?.samples ?? [];
  const latest = visible.at(-1);
  const now = latest?.timestamp_ms ?? Date.now();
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
    <WorkerOverview status={status} latest={latest} totals={history?.totals} now={now} details={details} state={state} />
    <section aria-labelledby="live-overview" className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <h2 id="live-overview" className="text-lg font-semibold tracking-tight text-slate-950">Live overview</h2>
        <TimeRange minutes={minutes} setMinutes={setMinutes} options={ranges} />
      </div>
      {error && <Notice tone="warning">{error}{visible.length > 0 && " Showing the last available samples."}</Notice>}
      <section aria-labelledby="live-user-title" className="space-y-2">
        <h3 id="live-user-title" className="text-sm font-semibold text-slate-700">User experience</h3>
        <div className={chartRow}>
          <MetricChart title="Time to first useful output" unit="s" description="Each point covers the preceding minute."
            samples={visible} series={latency} format={seconds} formatAxis={seconds} summaryLabel="Window percentiles" summary={{
              first_useful_output_p50_ms: history?.useful_output?.p50_ms,
              first_useful_output_p95_ms: history?.useful_output?.p95_ms,
              first_model_token_p95_ms: history?.latency.p95_ms,
            }} empty="Waiting for request timing…" step />
          <MetricChart title="Per-request decode speed" unit="tokens/s" description="Per-request timings recorded over the preceding minute."
            samples={visible} series={decode} format={rate.format} formatAxis={compact.format} summaryLabel="Window percentiles" summary={{
              decode_p50: history?.timing?.decode_p50,
              decode_p10: history?.timing?.decode_p10,
            }} empty="Waiting for decode timings…" step />
          <MetricChart title="Requests" description="Queued requests are included in in-flight requests."
            samples={visible} series={requests} format={rate.format} formatAxis={wholeNumber.format} discrete step />
        </div>
      </section>
      <section aria-labelledby="live-gpu-title" className="space-y-2">
        <h3 id="live-gpu-title" className="text-sm font-semibold text-slate-700">GPU work</h3>
        <div className={chartRow}>
          <MetricChart title="Output throughput" unit="tokens/s" description="Output tokens generated by the worker."
            samples={workerSamples} series={[throughput]} format={rate.format} formatAxis={compact.format} empty="Waiting for worker output telemetry…" />
          <MetricChart title="Prefill compute" unit="tokens/s" description="Uncached prompt tokens computed on the worker."
            samples={workerSamples} series={[prefill]} format={rate.format} formatAxis={compact.format} empty="Waiting for uncached input telemetry…" />
          <MetricChart title="Prefix cache hit rate" unit="%" description="Share of prompt tokens reused from local or external cache."
            samples={workerSamples} series={[hitRate]} format={rate.format} formatAxis={percentAxis} maximum={100}
            empty="Waiting for prompt cache telemetry…" step />
        </div>
      </section>
      <section aria-labelledby="live-risk-title" className="space-y-2">
        <h3 id="live-risk-title" className="text-sm font-semibold text-slate-700">Risk and cost</h3>
        <div className={chartRow}>
          <MetricChart title="KV cache usage" unit="%" description="Share of KV blocks in use. Dashed line marks 90%."
            samples={workerSamples} series={[kvCache]} format={rate.format} formatAxis={percentAxis}
            maximum={100} reference={90} empty="Waiting for vLLM KV cache telemetry…" step />
          <MetricChart title="Unsaved progress" unit="s" description="Batch age plus upload time, averaged over the preceding minute."
            samples={visible} series={[checkpointLag]} format={seconds} formatAxis={seconds}
            empty="Waiting for checkpoint batches…" step />
          <MetricChart title="Cost per 1M output tokens" description="GPU only, partial estimate. Includes GPU idle time."
            samples={visible} series={[outputCost]} format={dollars.format} formatAxis={dollars.format}
            summaryLabel="Rolling 5 minutes" summary={{ output_cost_per_million_usd: latest?.output_cost_per_million_usd }}
            empty="Waiting for output tokens and GPU spend…" />
        </div>
      </section>
    </section>
    <EngineOverview engine={latest?.worker_id === status.current_worker?.id ? latest?.worker?.engine : undefined}
      counters={history?.engine} timing={history?.timing} minutes={minutes} />
    <Checkpointing history={history} minutes={minutes} now={now} />
    <GatewayOverview history={history} minutes={minutes} />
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
