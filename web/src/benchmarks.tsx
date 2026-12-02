import { navigate } from "./navigation";
import { useEffect, useMemo, useState } from "react";
import { CartesianGrid, Line, LineChart, ReferenceArea, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { apiFetch, errorMessage, post } from "./api";
import { elapsed, formatPrice } from "./format";
import { Actions, Badge, Button, Card, DataTable, Facts, Field, link, muted, Notice, PageHeading, Select } from "./ui";

type Mode = "simple" | "deep";
type Group = "solo" | "concurrent" | "long_context";
type Fields = Record<string, unknown>;
type Offer = { gpu: string; region: string; preset: string; count: number; gpu_hour_microusd: number };
type Gpu = { name?: string; vram_mib?: number; device_uuid?: string; pci_device_id?: string; pci_bus_id?: string; compute_capability?: string; driver_version?: string; mig_mode?: string };
type Hardware = {
  gpus?: Gpu[]; gpu_count?: number; model?: string; model_revision?: string; context_limit?: number;
  host_vcpus?: number; host_ram_bytes?: number; cuda_driver_max_version?: string;
};
type Coverage = { planned?: string[]; attempted?: string[]; confirmed?: string[]; skipped?: Record<string, string> };
interface Run {
  id: string; worker_id: string; instance_id: string | null; mode: Mode; status: string; reason: string | null;
  started_ms: number; ended_ms: number | null; offer: Offer | null; hardware: Hardware | null;
  coverage: Coverage | null; last_ack: number; rejected: number;
}
interface Listing { runs: Run[]; next_before: number | null; eligible: boolean; eligibility_reason: string | null; offer: Offer | null }
interface GroupScore { group: Group; fixtures: number; requests: number; first_useful: number; throughput: number; stream_gap: number; score: number }
interface Scenario {
  fixture: string; scenario: string; group: Group; concurrency: number; achieved_concurrency: number; correct: boolean;
  scoreable: boolean; first_useful_ms: number | null; decode_tokens_per_sec: number | null; p95_gap_ms: number | null;
}
interface Candidate {
  id: string; phase: string; outcome: string | null; reason: string | null; requested: Fields | null; effective: Fields | null;
  tokenizer: Fields | null; startup_ms: number | null; eligible: boolean; accepted_draft_tokens: number | null;
  requests: number; first_useful_ms: number | null; throughput_tokens_per_sec: number | null; p95_gap_ms: number | null;
  score: { groups: GroupScore[]; balanced: number | null; correct: boolean; passes_threshold: boolean };
  scenarios: Scenario[]; submitted_scenarios: number;
}
interface Summary {
  run: Run;
  through_cursor: number;
  completeness: { restoration_verified: boolean; unacknowledged_tail_may_be_lost: boolean; dropped_diagnostic_samples: number; diagnostic_gap_markers: number };
  ranking: { results: { candidates: Candidate[]; recommendation: {
    balanced: string; reason: string; final: boolean; best_first_useful: string | null; highest_throughput: string | null; best_long_context: string | null;
  } } };
}
interface Evidence {
  cursor: number; sequence?: number; utc_ms: number; offset_ms: number; candidate?: string; phase: string; kind: string; data: Fields;
}
interface EvidencePage { events: Evidence[]; next_cursor: number | null }

const names: Record<string, string> = {
  baseline: "Baseline", decode_compiled: "Compiled decode", mixed_fastokens: "Short mixed + fastokens",
  mtp_adaptive: "Adaptive MTP", combined: "Combined profile", solo: "Solo interactive",
  long_context: "Long context", confirm: "Confirmation", screen: "Screening",
};
const label = (s: string) => names[s] ?? s.replaceAll("_", " ").replace(/^mtp\b/, "MTP").replace(/^./, c => c.toUpperCase());
const active = (run: Run) => run.status === "running" || run.status === "cancelling";
const decimal = (n: number | null | undefined, suffix = "") => n == null ? "—" : `${n.toLocaleString(undefined, { maximumFractionDigits: 1 })}${suffix}`;
const duration = (n: number | null | undefined) => n == null ? "—" : n < 1000 ? decimal(n, " ms") : elapsed(n);
const relative = (n: number | null) => n == null ? "—" : `${n > 1 ? "+" : ""}${((n - 1) * 100).toFixed(1)}%`;
const date = (n: number) => new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(n);
const readable = (value: unknown) => typeof value === "string" ? value : value == null ? "—" : JSON.stringify(value);
const number = (value: unknown) => typeof value === "number" && Number.isFinite(value) ? value : null;

function usePolling<T>(path: string, delay = 3000) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    let timer: number | undefined;
    async function refresh() {
      try {
        const response = await apiFetch(path, { cache: "no-store", signal: controller.signal });
        if (!response.ok) throw new Error(`Could not load data (HTTP ${response.status}).`);
        const value = await response.json() as T;
        if (!controller.signal.aborted) {
          setData(value);
          setError("");
        }
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      }
      if (!controller.signal.aborted) timer = window.setTimeout(refresh, delay);
    }
    void refresh();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [path, delay]);
  return { data, error };
}

function RunBadge({ run }: { run: Run }) {
  return <Badge tone={active(run) ? "active" : run.status === "completed" ? "success" : run.status === "failed" ? "error" : "warning"}>
    {label(run.status)}
  </Badge>;
}

function Cancel({ run, onError }: { run: Run; onError: (message: string) => void }) {
  const [sending, setSending] = useState(false);
  if (!active(run)) return null;
  return <Button disabled={sending || run.status === "cancelling"} onClick={async () => {
    setSending(true);
    try { await post(`/api/benchmarks/${run.id}/cancel`, {}); }
    catch (error) { onError(errorMessage(error)); setSending(false); }
  }}>{sending || run.status === "cancelling" ? "Cancelling…" : "Cancel benchmark"}</Button>;
}

export function Benchmarks() {
  const [mode, setMode] = useState<Mode>("simple");
  const [pages, setPages] = useState<number[]>(() => {
    const before = Number(new URLSearchParams(window.location.search).get("before"));
    return Number.isSafeInteger(before) && before > 0 ? [before] : [];
  });
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  const before = pages.at(-1);
  const listing = usePolling<Listing>(`/api/benchmarks${before == null ? "" : "?before=" + before}`);
  const data = listing.data;
  const minutes = mode === "simple" ? 30 : 120;
  const cost = data?.offer ? data.offer.count * data.offer.gpu_hour_microusd * minutes / 60 : null;
  return <>
    <PageHeading title="Benchmarks" description="Compare inference profiles using the same GPU and pinned Qwen model." />
    <Card title="Start a benchmark" titleId="start-benchmark">
      <div className="grid gap-5 sm:grid-cols-[1fr_auto] sm:items-end">
        <div className="space-y-3">
          <p className={muted}>A benchmark reserves the current idle worker and restarts its engine, clearing the warm prefix cache. New Responses requests receive a retryable 503 until restoration completes.</p>
          <div className="flex flex-wrap items-end gap-4">
            <Field label="Workload"><Select value={mode} onChange={event => setMode(event.target.value as Mode)}>
              <option value="simple">Simple · about 30 min</option><option value="deep">Deep · about 120 min</option>
            </Select></Field>
            <div className="text-sm"><p className="text-slate-600">Estimated GPU cost</p>
              <p className="mt-1 font-semibold">{cost == null ? "Quote unavailable" : `About ${formatPrice(cost)}`}</p></div>
            <p className="text-sm text-slate-600">{data?.offer ? `${data.offer.gpu} · ${data.offer.region}` : ""}</p>
          </div>
        </div>
        <Button variant="primary" disabled={starting || !data?.eligible} onClick={async () => {
          setStarting(true); setError("");
          try {
            const response = await post("/api/benchmarks", { mode });
            const run = await response.json() as { id: string };
            navigate(`/settings/benchmarks/${run.id}`);
          } catch (error) { setError(errorMessage(error)); setStarting(false); }
        }}>{starting ? "Reserving worker…" : "Start benchmark"}</Button>
      </div>
      <p className="mt-4 text-sm text-slate-600" role="status">{data?.eligible ? "The current worker is eligible." : data?.eligibility_reason ?? "Checking worker eligibility…"}</p>
    </Card>
    {(error || listing.error) && <Notice tone="error">{error || listing.error}</Notice>}
    <Card title="Benchmark runs" titleId="benchmark-runs">
      {data?.runs.length ? <DataTable label="Benchmark runs" columns={["Run", "Observed GPU", "Region", "Model", "Elapsed", "Coverage", "Status", "Actions"]}>
        {data.runs.map(run => {
          const gpu = run.hardware?.gpus?.[0];
          return <tr key={run.id}>
            <td><a href={`/settings/benchmarks/${run.id}`} className={link}>{label(run.mode)}</a>
              <div className="whitespace-nowrap text-xs text-slate-500">{date(run.started_ms)}</div></td>
            <td className="whitespace-nowrap">{gpu?.name ?? "Awaiting observation"}
              <div className="text-xs text-slate-500">{decimal(gpu?.vram_mib == null ? null : gpu.vram_mib / 1024, " GiB")}</div></td>
            <td>{run.offer?.region ?? "—"}</td><td>{run.hardware?.model ?? "—"}</td>
            <td>{elapsed((run.ended_ms ?? Date.now()) - run.started_ms)}</td>
            <td>{run.coverage?.attempted?.length ?? 0} attempted<br />{run.coverage?.confirmed?.length ?? 0} confirmed</td>
            <td><RunBadge run={run} /></td><td><Cancel run={run} onError={setError} /></td>
          </tr>;
        })}
      </DataTable> : <p className={muted}>{data ? "No benchmark runs yet." : "Loading benchmarks…"}</p>}
      {(pages.length > 0 || data?.next_before != null) && <div className="mt-4"><Actions>
        <Button disabled={pages.length === 0} onClick={() => setPages(old => old.slice(0, -1))}>Newer</Button>
        <Button disabled={data?.next_before == null} onClick={() => data?.next_before != null && setPages(old => [...old, data.next_before!])}>Older</Button>
      </Actions></div>}
    </Card>
  </>;
}

function useEvidence(id: string, through: number) {
  const [events, setEvents] = useState<Evidence[]>([]);
  const [error, setError] = useState("");
  const cursor = events.at(-1)?.cursor ?? 0;
  useEffect(() => {
    if (through <= cursor) return;
    const controller = new AbortController();
    async function more() {
      try {
        const path = `/api/benchmarks/${id}/events?after=${cursor}&limit=500`;
        const response = await apiFetch(path, { signal: controller.signal, cache: "no-store" });
        if (!response.ok) throw new Error(`Could not load evidence (HTTP ${response.status}).`);
        const page = await response.json() as EvidencePage;
        if (controller.signal.aborted) return;
        setEvents(old => [...old, ...page.events.filter(event => event.cursor > (old.at(-1)?.cursor ?? 0))]);
        setError("");
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      }
    }
    void more();
    return () => controller.abort();
  }, [id, through, cursor]);
  return { events, error };
}

function HardwareCard({ run }: { run: Run }) {
  const hw = run.hardware;
  const gpu = hw?.gpus?.[0];
  return <Card title="Observed hardware" titleId="observed-hardware" action={<RunBadge run={run} />}>
    <h3 className="mb-4 text-2xl font-semibold tracking-tight">{gpu?.name ?? "Awaiting worker hardware report"}</h3>
    <div className="grid gap-5 md:grid-cols-2">
      <Facts rows={[
        ["GPU count", hw?.gpu_count ?? "—"], ["VRAM per GPU", decimal(gpu?.vram_mib == null ? null : gpu.vram_mib / 1024, " GiB")],
        ["Device UUID", gpu?.device_uuid ?? "—"], ["PCI device / bus", `${gpu?.pci_device_id ?? "—"} / ${gpu?.pci_bus_id ?? "—"}`],
        ["Compute capability / MIG", `${gpu?.compute_capability ?? "—"} / ${gpu?.mig_mode ?? "—"}`],
        ["Driver / CUDA (driver maximum)", `${gpu?.driver_version ?? "—"} / ${hw?.cuda_driver_max_version ?? "—"}`],
        ["vCPU / host RAM", `${hw?.host_vcpus ?? "—"} / ${decimal(hw?.host_ram_bytes == null ? null : hw.host_ram_bytes / 2 ** 30, " GiB")}`],
      ]} />
      <Facts rows={[
        ["Worker ID", run.worker_id], ["Provider instance", run.instance_id ?? "—"],
        ["Advertised offer", run.offer ? `${run.offer.gpu} · ${run.offer.preset} · ${run.offer.region}` : "—"],
        ["Quoted GPU price", run.offer ? `${formatPrice(run.offer.gpu_hour_microusd)}/GPU hour` : "—"],
        ["Model / revision", hw?.model ? `${hw.model} · ${hw.model_revision ?? "—"}` : "—"],
        ["Context limit", decimal(hw?.context_limit, " tokens")],
        ["Elapsed", elapsed(Math.max(0, (run.ended_ms ?? Date.now()) - run.started_ms))],
      ]} />
    </div>
  </Card>;
}

type ChartPoint = { time: number; gpu: number | null; vram: number | null; power: number | null; sm: number | null; memory: number | null; cpu: number | null; engineCpu: number | null; running: number | null; waiting: number | null; inFlight: number | null };
const emptyPoint = (time: number): ChartPoint => ({ time, gpu: null, vram: null, power: null, sm: null, memory: null, cpu: null, engineCpu: null, running: null, waiting: null, inFlight: null });
const charts = [
  { title: "GPU usage and host CPU", fields: [["gpu", "GPU %", "#2563eb"], ["cpu", "Host CPU %", "#0f766e"]] },
  { title: "VRAM and worker power", fields: [["vram", "VRAM GiB", "#7c3aed"], ["power", "Power W", "#c2410c"]] },
  { title: "GPU clocks and engine CPU", fields: [["sm", "SM MHz", "#2563eb"], ["memory", "Memory MHz", "#9333ea"], ["engineCpu", "Engine CPU %", "#0f766e"]] },
  { title: "Requests", fields: [["running", "Engine running", "#2563eb"], ["waiting", "Engine waiting", "#c2410c"], ["inFlight", "Harness in flight", "#0f766e"]] },
] as const;

function Timeline({ events, end, range, select, candidate }: {
  events: Evidence[]; end: number; range: number | null; select: (ms: number) => void; candidate: string | undefined;
}) {
  const points = useMemo(() => {
    const buckets = new Map<number, ChartPoint>();
    const size = Math.max(1000, Math.ceil(end / 700 / 1000) * 1000);
    for (const event of events) {
      if (event.kind !== "resource" && event.kind !== "metrics") continue;
      const time = Math.floor(event.offset_ms / size) * size;
      const point = buckets.get(time) ?? emptyPoint(time);
      if (event.kind === "resource") {
        const gpu = (event.data.gpu ?? {}) as Fields;
        point.gpu = number(gpu.gpu_percent);
        const vram = number(gpu.vram_used_mib);
        point.vram = vram == null ? null : vram / 1024;
        point.power = number(gpu.power_w);
        point.sm = number(gpu.sm_clock_mhz);
        point.memory = number(gpu.memory_clock_mhz);
        point.cpu = number(event.data.host_cpu_percent);
        point.engineCpu = number(event.data.engine_cpu_percent);
        point.inFlight = number(event.data.in_flight);
      } else {
        const counts = (event.data.counters ?? {}) as Fields;
        point.running = number(counts.num_requests_running);
        point.waiting = number(counts.num_requests_waiting);
      }
      buckets.set(time, point);
    }
    return [...buckets.values()].sort((a, b) => a.time - b.time);
  }, [events, end]);
  const candidatePoints = candidate ? events.filter(event => event.candidate === candidate) : [];
  const selection: [number, number] | null = range == null
    ? candidatePoints.length ? [candidatePoints[0].offset_ms, candidatePoints.at(-1)!.offset_ms] : null
    : [Math.max(0, range - 15_000), Math.min(end, range + 15_000)];
  return <Card title="Machine and engine usage" titleId="benchmark-timeline">
    <p className={muted}>All charts share the worker’s elapsed timeline. Select a point to inspect the surrounding 30 seconds of requests and logs.</p>
    {points.length === 0 ? <p className={"mt-4 " + muted}>Waiting for samples.</p> : <div className="mt-5 grid gap-4 lg:grid-cols-2">
      {charts.map(chart => <div key={chart.title} className="min-w-0 rounded-lg border border-slate-100 p-2">
        <h3 className="px-2 text-sm font-semibold">{chart.title}</h3>
        <p className="flex flex-wrap gap-3 px-2 text-xs">{chart.fields.map(([, name, color]) =>
          <span key={name} style={{ color }}>{name}</span>)}</p>
        <div className="h-40"><ResponsiveContainer width="100%" height="100%">
          <LineChart data={points} margin={{ top: 12, right: 4, bottom: 0, left: 0 }} onClick={state => {
            const point = Number(state.activeLabel);
            if (state.activeLabel != null && Number.isFinite(point)) select(point);
          }}>
            <CartesianGrid vertical={false} stroke="#e2e8f0" />
            <XAxis type="number" dataKey="time" domain={[0, end]} allowDataOverflow tickFormatter={n => `${Math.round(n / 60000)}m`} tick={{ fontSize: 11 }} />
            <YAxis yAxisId="left" width={39} tick={{ fontSize: 11 }} domain={[0, "auto"]} />
            <YAxis yAxisId="right" orientation="right" width={44} tick={{ fontSize: 11 }} domain={[0, "auto"]} />
            <Tooltip labelFormatter={n => elapsed(Number(n))} formatter={(value, name) => [decimal(Number(value)), name]} />
            {selection && <ReferenceArea x1={selection[0]} x2={selection[1]} yAxisId="left" fill="#60a5fa" fillOpacity={0.18} />}
            {chart.fields.map(([key, name, color]) => <Line key={key} dataKey={key} name={name} stroke={color}
              yAxisId={key === "power" || key === "engineCpu" ? "right" : "left"} dot={false} connectNulls={false} isAnimationActive={false} />)}
          </LineChart>
        </ResponsiveContainer></div>
      </div>)}
    </div>}
  </Card>;
}

export function BenchmarkDetail({ id }: { id: string }) {
  const [workload, setWorkload] = useState("");
  const [concurrency, setConcurrency] = useState("");
  const filters = new URLSearchParams();
  if (workload) filters.set("group", workload);
  if (concurrency) filters.set("concurrency", concurrency);
  const filtered = filters.size > 0;
  const summary = usePolling<Summary>(`/api/benchmarks/${id}?${filters}`);
  const { events, error: feedError } = useEvidence(id, summary.data?.through_cursor ?? 0);
  const [error, setError] = useState("");
  const [selected, setSelected] = useState<{ id: string; phase: string } | null>(null);
  const [range, setRange] = useState<number | null>(null);
  const [sort, setSort] = useState<"score" | "latency" | "throughput" | "gap">("score");
  const [limit, setLimit] = useState(20);
  const [logLimit, setLogLimit] = useState(30);
  const [show, setShow] = useState<string | null>(null);
  const document = summary.data;
  if (!document || document.run.id !== id) return <><PageHeading title="Benchmark" />
    {summary.error ? <Notice tone="error">{summary.error}</Notice> : <p className={muted}>Loading benchmark…</p>}
  </>;
  const { run, completeness } = document;
  const { candidates, recommendation } = document.ranking.results;
  const current = candidates.find(candidate => candidate.id === selected?.id && candidate.phase === selected?.phase);
  const sortNumber = (candidate: Candidate) => sort === "score" ? -(candidate.score.balanced ?? -Infinity) :
    sort === "throughput" ? -(candidate.throughput_tokens_per_sec ?? -Infinity) :
      (sort === "latency" ? candidate.first_useful_ms : candidate.p95_gap_ms) ?? Infinity;
  const sorted = [...candidates].sort((a, b) => sortNumber(a) - sortNumber(b) || a.phase.localeCompare(b.phase) || a.id.localeCompare(b.id));
  const choose = (candidate: { id: string; phase: string } | null) => {
    setSelected(candidate); setRange(null); setLimit(20); setLogLimit(30); setShow(null);
  };
  const matches = (event: Evidence) => (!selected || (selected.id === event.candidate && selected.phase === event.phase))
    && (range === null || Math.abs(range - event.offset_ms) <= 15_000);
  const phaseEvents = events.filter(event => event.kind === "terminal" || event.kind === "transition" &&
    ["intentional_restart", "active_baseline", "failed", "unsupported", "restored", "weights_verified"].includes(String(event.data.state)));
  const requests = events.filter(event => event.kind === "request" && matches(event) &&
    (!filtered || sorted.some(candidate => candidate.scenarios.some(s => s.scenario === event.data.scenario)))).reverse();
  const logs = events.filter(event => ["log", "dropped", "rejection"].includes(event.kind) && matches(event)).reverse();
  const selectedSamples = events.filter(event => event.kind === "resource" && matches(event));
  const peak = (field: (event: Evidence) => number | null) => {
    const values = selectedSamples.map(field).filter((n): n is number => n != null);
    return values.length ? Math.max(...values) : null;
  };
  const gpuField = (event: Evidence, field: string) => number((event.data.gpu as Fields | null | undefined)?.[field]);
  const end = Math.max(60_000, events.at(-1)?.offset_ms ?? 0);
  return <>
    <a href="/settings?tab=benchmarks" className={link}>← Benchmark runs</a>
    <PageHeading title={`${label(run.mode)} benchmark`} description={`Started ${date(run.started_ms)} · Worker-local measurements`}
      action={<Cancel run={run} onError={setError} />} />
    {(error || summary.error || feedError) && <Notice tone="error">{error || summary.error || feedError}</Notice>}
    {run.reason && <Notice tone={run.status === "failed" ? "error" : "warning"}>{run.reason}</Notice>}
    <HardwareCard run={run} />
    <Card title="Results and evidence" titleId="benchmark-results" action={<Actions>
      {([["json", "Summary JSON"], ["csv", "Comparison CSV"], ["evidence", "Evidence JSONL.gz"]] as const).map(([format, name]) =>
        <a key={format} className={"text-sm " + link} href={`/api/benchmarks/${id}/export?format=${format}`}>{name}</a>)}
    </Actions>}>
      <div className="grid gap-2 sm:grid-cols-4">
        {([
          ["Balanced", recommendation.final ? recommendation.balanced === "baseline" ? "Baseline retained" : label(recommendation.balanced) : "Provisional"],
          ["Best first useful output", recommendation.best_first_useful ? label(recommendation.best_first_useful) : "—"],
          ["Highest throughput", recommendation.highest_throughput ? label(recommendation.highest_throughput) : "—"],
          ["Best long context", recommendation.best_long_context ? label(recommendation.best_long_context) : "—"],
        ] as const).map(([name, value]) => <div key={name} className="rounded-lg border border-slate-200 bg-slate-50 p-3">
          <p className="text-xs text-slate-600">{name}</p><p className="mt-1 text-sm font-semibold">{value}</p>
        </div>)}
      </div>
      <p className={"mt-3 " + muted}>{recommendation.reason}</p>
      <p className={"mt-2 " + muted}>{run.coverage?.planned?.length ?? 0} planned · {run.coverage?.attempted?.length ?? 0} attempts ·
        {" "}{Object.keys(run.coverage?.skipped ?? {}).length} skipped · {run.coverage?.confirmed?.length ?? 0} confirmed · {run.rejected} rejected Responses requests</p>
      <p className={muted}>Last committed worker sequence {run.last_ack}. {completeness.restoration_verified && "Restoration verified. "}
        {completeness.unacknowledged_tail_may_be_lost && "The unacknowledged worker tail may be missing. "}
        {completeness.diagnostic_gap_markers > 0 && `${completeness.diagnostic_gap_markers} diagnostic gap markers. `}
        {completeness.dropped_diagnostic_samples > 0 && `${completeness.dropped_diagnostic_samples} diagnostic samples dropped.`}</p>
    </Card>
    <Card title="Phase timeline" titleId="benchmark-phases">
      {phaseEvents.length ? <ol className="grid gap-1.5 sm:grid-cols-2">
        {phaseEvents.map(event => <li key={event.cursor} className="flex min-w-0 items-baseline gap-2 text-sm">
          <span className="min-w-16 text-xs text-slate-600 tabular-nums">{elapsed(event.offset_ms)}</span>
          <button type="button" className="min-w-0 truncate text-left text-accent hover:underline" onClick={() => {
            choose(event.candidate ? { id: event.candidate, phase: event.phase } : null);
            setRange(event.offset_ms);
          }}>{event.candidate ? label(event.candidate) + " · " : ""}{label(String(event.data.state ?? event.data.status ?? event.kind))}</button>
        </li>)}
      </ol> : <p className={muted}>Waiting for the worker’s first phase update.</p>}
    </Card>
    <Timeline events={events} end={end} range={range} select={time => { choose(null); setRange(time); }} candidate={selected?.id} />
    <Card title="Candidate comparison" titleId="benchmark-comparison" action={selected || range !== null ? <Button compact onClick={() => choose(null)}>Clear selection</Button> : undefined}>
      <div className="mb-4 flex flex-wrap items-end gap-3">
        <Field label="Workload"><Select value={workload} onChange={e => setWorkload(e.target.value)}><option value="">All workloads</option>
          {["solo", "concurrent", "long_context"].map(group => <option key={group} value={group}>{label(group)}</option>)}</Select></Field>
        <Field label="Concurrency"><Select value={concurrency} onChange={e => setConcurrency(e.target.value)}><option value="">All concurrencies</option>
          {[1, 2, 4].map(n => <option key={n} value={n}>{n}</option>)}</Select></Field>
        <Field label="Sort by"><Select value={sort} onChange={e => setSort(e.target.value as typeof sort)}>
          <option value="score">Balanced score</option><option value="latency">First useful output</option><option value="throughput">Throughput</option><option value="gap">p95 stream gap</option>
        </Select></Field>
      </div>
      <DataTable label="Candidate comparison" columns={["Candidate", "Phase", "Outcome", "Requests", "First useful", "Decode rate", "p95 gap", "Balanced Δ"]}>
        {sorted.map(candidate => <tr key={candidate.phase + candidate.id} className={current === candidate ? "bg-blue-50" : ""}>
          <td><button type="button" className={link} aria-pressed={current === candidate} onClick={() => choose({ id: candidate.id, phase: candidate.phase })}>{label(candidate.id)}</button></td>
          <td>{label(candidate.phase)}{candidate.phase === "screen" && <div className="text-xs text-slate-500">Provisional</div>}</td>
          <td>{candidate.eligible ? "Eligible" : label(candidate.outcome ?? "collecting")}</td>
          <td>{candidate.requests}</td><td>{duration(candidate.first_useful_ms)}</td>
          <td>{decimal(candidate.throughput_tokens_per_sec, " tok/s")}</td><td>{duration(candidate.p95_gap_ms)}</td>
          <td>{relative(candidate.score.balanced)}</td>
        </tr>)}
      </DataTable>
      {current && <div className="mt-4 space-y-4">
        {current.reason && <Notice tone="warning">{current.reason}</Notice>}
        <Facts rows={[
          ["Startup", duration(current.startup_ms)], ["Correctness", current.score.correct ? "Passed matched fixtures" : "Incomplete or failed"],
          ["Accepted draft tokens", decimal(current.accepted_draft_tokens)], ["Peak sampled VRAM", decimal(peak(e => gpuField(e, "vram_used_mib")), " MiB")],
          ["Peak sampled GPU utilization", decimal(peak(e => gpuField(e, "gpu_percent")), "%")],
          ["Peak sampled power", decimal(peak(e => gpuField(e, "power_w")), " W")],
        ]} />
        {!!current.score.groups.length && <DataTable label="Baseline-relative performance" columns={["Workload", "Fixtures", "Requests", "First useful Δ", "Throughput Δ", "p95 gap Δ", "Score Δ"]}>
          {current.score.groups.map(g => <tr key={g.group}>
            <td>{label(g.group)}</td><td>{g.fixtures}</td><td>{g.requests}</td>
            <td>{relative(g.first_useful)}</td><td>{relative(g.throughput)}</td><td>{relative(g.stream_gap)}</td><td>{relative(g.score)}</td>
          </tr>)}
        </DataTable>}
        {!!current.scenarios.length && <DataTable label="Scenario results" columns={["Fixture", "Concurrency", "Correct", "First useful", "Decode rate", "p95 gap"]}>
          {current.scenarios.map(s => <tr key={s.scenario}><td>{label(s.fixture)}</td><td>{s.achieved_concurrency}/{s.concurrency}</td>
            <td>{s.correct ? "Passed" : "Failed"}</td><td>{duration(s.first_useful_ms)}</td><td>{decimal(s.decode_tokens_per_sec, " tok/s")}</td><td>{duration(s.p95_gap_ms)}</td></tr>)}
        </DataTable>}
        <div className="grid gap-3 sm:grid-cols-2">
          {[["Requested profile", current.requested], ["Effective profile", current.effective], ["Tokenizer verification", current.tokenizer]].map(([key, value]) => value && <details key={String(key)} className="rounded-lg border border-slate-200 p-3">
            <summary className="cursor-pointer text-sm font-medium">{String(key)}</summary>
            <pre className="mt-2 max-h-72 overflow-auto text-xs">{JSON.stringify(value, null, 2)}</pre>
          </details>)}
        </div>
      </div>}
    </Card>
    <Card title="Request traces" titleId="benchmark-traces" action={range !== null ? <Button compact onClick={() => setRange(null)}>Clear time filter</Button> : undefined}>
      {requests.length ? <DataTable label="Request traces" columns={["Offset", "Fixture", "First useful", "Output", "Cached", "Status", "Trace"]}>
        {requests.slice(0, limit).map(event => {
          const sample = event.data.sample as Fields;
          return <tr key={event.cursor}><td>{elapsed(number(sample.start_ms) ?? event.offset_ms)}</td><td>{label(readable(event.data.fixture))}{event.data.cache_warmup ? " · warmup" : ""}</td>
            <td>{duration(number(sample.first_useful_ms))}</td><td>{decimal(number(sample.output_tokens))}</td><td>{decimal(number(sample.cached_tokens))}</td>
            <td>{sample.correct === true ? "Passed" : label(readable(sample.status))}</td>
            <td><button type="button" className={link} onClick={() => setShow(previous => previous === String(event.cursor) ? null : String(event.cursor))} aria-expanded={show === String(event.cursor)}>Details</button></td></tr>;
        })}
      </DataTable> : <p className={muted}>No requests match this selection.</p>}
      {show && <pre className="mt-4 max-h-72 overflow-auto rounded-lg bg-slate-50 p-3 text-xs">{JSON.stringify(requests.find(event => String(event.cursor) === show)?.data, null, 2)}</pre>}
      {requests.length > limit && <Button className="mt-3" onClick={() => setLimit(n => n + 20)}>More requests</Button>}
    </Card>
    <Card title="Worker and engine logs" titleId="benchmark-logs">
      {logs.length ? <ul className="max-h-96 space-y-2 overflow-y-auto font-mono text-xs">
        {logs.slice(0, logLimit).map(event => <li key={event.cursor} className="grid gap-1 rounded bg-slate-50 p-2 sm:grid-cols-[5.5rem_7rem_1fr]">
          <span>{elapsed(event.offset_ms)}</span><span>{readable(event.data.source ?? event.kind)}</span>
          <span className="[overflow-wrap:anywhere]">{event.candidate && `[${label(event.candidate)}] `}{readable(event.data.excerpt ?? event.data.graph ?? event.data)}</span>
        </li>)}
      </ul> : <p className={muted}>No logs match this selection.</p>}
      {logs.length > logLimit && <Button className="mt-3" onClick={() => setLogLimit(n => n + 30)}>More logs</Button>}
    </Card>
  </>;
}
