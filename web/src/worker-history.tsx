import { navigate, useLocation } from "./navigation";
import { lazy, Suspense, useEffect, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { elapsed, formatPrice } from "./format";
import { defaultPageSize, Pagination, readPage } from "./pagination";
import { Actions, Badge, Button, Card, DataTable, Facts, Field, Input, link, muted, Notice, Page, PageHeading, Select } from "./ui";

const WorkerResourcesCharts = lazy(() => import("./live-overview").then(module => ({ default: module.WorkerResourcesCharts })));

interface Worker {
  id: string;
  offer: {
    gpu: string;
    platform: string;
    preset: string;
    project_id: string;
    region: string;
    gpu_hour_microusd: number;
  };
  model: string;
  revision: string;
  state: string;
  started_at: number;
  ready_ms: number | null;
  ended_at: number | null;
  instance_id: string | null;
  outcome: string | null;
  spot_preempted: boolean;
}

interface Entry {
  at: number;
  level: string;
  message: string;
  elapsed_ms: number | null;
  bytes: number | null;
}

interface WorkerPage {
  workers: Worker[];
  page: number;
  total: number;
  snapshot: number;
  gpus: { platform: string; name: string }[];
  regions: string[];
  placement_notes?: string[];
  current_worker: Worker | null;
}

interface Transfer {
  bytes: number;
  total_bytes: number;
  files: number;
  total_files: number;
}

type PhaseStatus = "running" | "done" | "failed" | "interrupted" | "skipped";

interface Phase {
  key: string;
  title: string;
  status: PhaseStatus;
  started_at_ms: number;
  elapsed_ms: number;
  detail: string | null;
  transfer: Transfer | null;
}

interface WorkerDetail {
  worker: Worker;
  entries: Entry[];
  phases?: Phase[];
}

const labels: Record<string, string> = {
  allocating: "Allocating",
  booting: "Starting",
  ready: "Ready",
  draining: "Draining",
  releasing: "Releasing",
  released: "Released",
  failed: "Failed",
};

const timeFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

function timestamp(time: number | null) {
  return time === null ? "—" : timeFormat.format(time * 1000);
}

function useWorkerHistory<T>(endpoint: string) {
  const [result, setResult] = useState<{ endpoint: string; data: T }>();
  const [failure, setFailure] = useState<{ endpoint: string; message: string }>();
  useEffect(() => {
    const controller = new AbortController();
    let pending = false;
    async function refresh() {
      if (pending || controller.signal.aborted) return;
      pending = true;
      try {
        const response = await apiFetch(endpoint, { cache: "no-store", signal: controller.signal });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          const fallback = response.status === 404 ? "Worker not found." : `Could not load worker history (HTTP ${response.status}).`;
          throw new Error(body?.error?.message ?? fallback);
        }
        const result: T = await response.json();
        if (!controller.signal.aborted) {
          setResult({ endpoint, data: result });
          setFailure(undefined);
        }
      } catch (error) {
        if (!controller.signal.aborted) setFailure({ endpoint, message: errorMessage(error) });
      } finally {
        pending = false;
      }
    }
    void refresh();
    const interval = window.setInterval(refresh, 3_000);
    return () => {
      controller.abort();
      window.clearInterval(interval);
    };
  }, [endpoint]);
  return {
    data: result?.endpoint === endpoint ? result.data : null,
    latest: result?.data,
    error: failure?.endpoint === endpoint ? failure.message : "",
  };
}

function WorkerStatus({ state }: { state: string }) {
  const tone = state === "ready" ? "success" : state === "failed" ? "error"
    : state === "released" ? "neutral" : "active";
  return <Badge tone={tone}>{labels[state] ?? state}</Badge>;
}

const filterNames = ["status", "gpu", "region", "preempted", "started_from", "started_to"] as const;

function WorkerFilters({ applied, options, apply }: {
  applied: URLSearchParams;
  options?: WorkerPage;
  apply: (filters: URLSearchParams) => void;
}) {
  const [error, setError] = useState("");
  const status = applied.get("status") ?? "";
  const gpu = applied.get("gpu") ?? "";
  const region = applied.get("region") ?? "";
  return <form className="mb-4 space-y-3" onSubmit={event => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const filters = new URLSearchParams();
    for (const name of filterNames) {
      const value = String(form.get(name) ?? "");
      if (value) filters.set(name, value);
    }
    const from = filters.get("started_from");
    const to = filters.get("started_to");
    if (from && to && from > to) {
      setError("The end date must be on or after the start date.");
      return;
    }
    setError("");
    apply(filters);
  }}>
    <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
      <Field label="Status"><Select name="status" defaultValue={status}>
        <option value="">All statuses</option>
        {status && !Object.hasOwn(labels, status) && <option value={status}>{status}</option>}
        {Object.entries(labels).map(([state, label]) => <option key={state} value={state}>{label}</option>)}
      </Select></Field>
      <Field label="GPU"><Select name="gpu" defaultValue={gpu}>
        <option value="">All GPUs</option>
        {gpu && !options?.gpus.some(item => item.platform === gpu) && <option key={gpu} value={gpu}>{gpu}</option>}
        {options?.gpus.map(option => <option key={option.platform} value={option.platform}>{option.name}</option>)}
      </Select></Field>
      <Field label="Region"><Select name="region" defaultValue={region}>
        <option value="">All regions</option>
        {region && !options?.regions.includes(region) && <option key={region} value={region}>{region}</option>}
        {options?.regions.map(value => <option key={value} value={value}>{value}</option>)}
      </Select></Field>
      <Field label="Spot preemption"><Select name="preempted" defaultValue={applied.get("preempted") ?? ""}>
        <option value="">Any</option><option value="true">Yes</option><option value="false">No</option>
      </Select></Field>
      <Field label="Started from (UTC)"><Input type="date" name="started_from" defaultValue={applied.get("started_from") ?? ""} /></Field>
      <Field label="Started to (UTC)"><Input type="date" name="started_to" defaultValue={applied.get("started_to") ?? ""} /></Field>
    </div>
    {error && <Notice tone="error">{error}</Notice>}
    <Actions>
      <Button compact type="submit">Apply filters</Button>
      <Button compact variant="plain" onClick={event => {
        event.currentTarget.form?.reset();
        setError("");
        apply(new URLSearchParams());
      }}>Clear filters</Button>
    </Actions>
  </form>;
}

export function WorkerHistory() {
  const { searchParams } = useLocation();
  const { page: requestedPage, pageSize } = readPage(searchParams);
  const before = searchParams.get("before");
  const pinned = searchParams.has("snapshot");
  const applied = new URLSearchParams();
  for (const name of filterNames) {
    const value = searchParams.get(name);
    if (value) applied.set(name, value);
  }
  const query = new URLSearchParams(applied);
  for (const name of ["before", "snapshot"]) {
    const value = searchParams.get(name);
    if (value) query.set(name, value);
  }
  query.set("page", String(requestedPage));
  query.set("page_size", String(pageSize));
  const { data, latest, error } = useWorkerHistory<WorkerPage>(`/api/workers/history?${query}`);
  const workers = data?.workers;
  const current = latest?.current_worker;
  const [stopping, setStopping] = useState<string | null>(null);
  const [stopError, setStopError] = useState("");

  function go(filters: URLSearchParams, size: number, page = 1, keepBefore = false, snapshot?: number) {
    const params = new URLSearchParams(filters);
    if (keepBefore && before) params.set("before", before);
    if (snapshot != null) params.set("snapshot", String(snapshot));
    if (page !== 1) params.set("page", String(page));
    if (size !== defaultPageSize) params.set("page_size", String(size));
    navigate(params.size ? `/workers?${params}` : "/workers", { scroll: false });
  }

  async function stopWorker(id: string) {
    if (!window.confirm("Stop this worker? Active requests may be interrupted. Pending requests or a warm schedule can start a replacement.")) return;
    setStopping(id);
    setStopError("");
    try {
      await post(`/api/workers/${id}/stop`, {});
    } catch (failure) {
      setStopError(errorMessage(failure));
      setStopping(null);
    }
  }

  const history = <div className="space-y-3">
    {error && <Notice tone="error">{error}</Notice>}
    {!data && !error && <p className={muted}>Loading workers…</p>}
    {workers?.length === 0 && <p className={muted}>{applied.size || before ?
      "No workers match these filters." : "Worker history appears when Inferic attempts a spot launch."}</p>}
    {!!workers?.length && <DataTable label="Worker history" columns={["Worker", "Region", "Status", "Launch quote", "Started"]}>
      {workers.map(worker => <tr key={worker.id}>
        <td className="whitespace-nowrap">
          <a className={link} href={"/workers/" + worker.id}>{worker.offer.gpu || worker.offer.platform}
            <code className="mt-0.5 block font-normal text-slate-600">{worker.id.slice(0, 8)}</code>
          </a>
        </td>
        <td>{worker.offer.region}</td>
        <td>
          <WorkerStatus state={worker.state} />
          {worker.spot_preempted && <p className="mt-1 text-xs text-slate-700">Nebius spot preemption</p>}
          {worker.state === "failed" && worker.outcome && <p
            className="mt-1 max-w-xs truncate text-xs text-slate-700" title={worker.outcome}>
            {worker.outcome}
          </p>}
        </td>
        <td className="whitespace-nowrap">{formatPrice(worker.offer.gpu_hour_microusd)} / hr</td>
        <td className="whitespace-nowrap text-slate-600">{timestamp(worker.started_at)}</td>
      </tr>)}
    </DataTable>}
  </div>;

  return <Page>
    <PageHeading title="Workers" />
    {stopError && <Notice tone="error">{stopError}</Notice>}
    {current && <Card title="Current worker" titleId="current-worker-title" action={<Actions>
      <WorkerStatus state={current.state} />
      {["allocating", "booting", "ready"].includes(current.state) &&
        <Button type="button" compact variant="plain" className="text-rose-700 hover:bg-rose-50"
          disabled={stopping === current.id} onClick={() => void stopWorker(current.id)}>
          {stopping === current.id ? "Stopping…" : "Stop worker"}
        </Button>}
    </Actions>}>
      <Facts rows={[
        ["Worker", <a className={link} href={`/workers/${current.id}`}>{current.id.slice(0, 8)}</a>],
        ["GPU", current.offer.gpu || current.offer.platform],
        ["Region", current.offer.region],
        ["Launch quote", formatPrice(current.offer.gpu_hour_microusd) + " / GPU hr"],
        ["Started", timestamp(current.started_at)],
      ]} />
    </Card>}
    {latest && !current && <Card title="Current worker"><p className={muted}>No inference worker is active.</p></Card>}
    <Card title="Worker history" titleId="worker-history-title">
      <WorkerFilters key={applied.toString()} applied={applied} options={latest} apply={filters => go(filters, pageSize)} />
      {(before || pinned) && <div className="mb-3"><Button compact variant="plain" onClick={() => go(applied, pageSize)}>Latest workers</Button></div>}
      {history}
      <Pagination label="Worker history pages" item="workers" page={data?.page ?? requestedPage} pageSize={pageSize} total={data?.total}
        onPage={page => go(applied, pageSize, page, true, data?.snapshot)}
        onPageSize={size => go(applied, size, 1, true)} />
    </Card>
    {!!latest?.placement_notes?.length && <details className="rounded-xl border border-slate-200 bg-white px-4 py-3.5 shadow-xs sm:px-6">
      <summary className="cursor-pointer text-sm font-semibold text-slate-950">
        Recent placement diagnostics <span className="ml-1 font-normal text-slate-600">({latest.placement_notes.length})</span>
      </summary>
      <ul className="mt-3 divide-y divide-slate-100 text-sm text-slate-700">
        {latest.placement_notes.map((note, index) =>
          <li key={index} className="py-2 first:pt-0 last:pb-0 [overflow-wrap:anywhere]">{note}</li>)}
      </ul>
    </details>}

  </Page>;
}

const phaseStyles = {
  running: { label: "In progress", tone: "active", marker: "border-accent bg-accent ring-4 ring-blue-100", surface: "border-blue-200 bg-blue-50/60" },
  done: { label: "Done", tone: "success", marker: "border-emerald-600 bg-emerald-600", surface: "border-slate-200 bg-white" },
  failed: { label: "Failed", tone: "error", marker: "border-rose-500 bg-rose-500", surface: "border-rose-200 bg-rose-50/45" },
  interrupted: { label: "Interrupted", tone: "warning", marker: "border-amber-500 bg-amber-500", surface: "border-amber-200 bg-amber-50/45" },
  skipped: { label: "Skipped", tone: "neutral", marker: "border-slate-400 bg-white", surface: "border-slate-200 bg-white" },
} as const;

const phaseClock = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  const scale = Math.min(units.length, Math.floor(Math.log(bytes) / Math.log(1024)));
  return `${(bytes / 1024 ** scale).toFixed(scale < 3 ? 1 : 2)} ${units[scale - 1]}`;
}

const exportTransferUnits: Record<string, [string, string]> = {
  "gpu_export/discover": ["blocks", "discovered"],
  "gpu_export/discover/groups": ["cache groups", "detected"],
  "gpu_export/upload": ["discovered blocks", "uploaded"],
  "gpu_export/upload/read": ["discovered blocks", "read"],
  "gpu_export/upload/groups": ["cache groups", "uploaded together"],
  "gpu_export/manifest": ["blocks", "included"],
};

function TransferProgress({ value, title, milliseconds, active, phaseKey }: {
  value: Transfer;
  title: string;
  milliseconds: number;
  active: boolean;
  phaseKey: string;
}) {
  const { bytes, total_bytes: totalBytes, files, total_files: totalFiles } = value;
  const countsOnly = totalBytes === 0 && totalFiles > 0;
  const maximum = countsOnly ? totalFiles : totalBytes;
  const current = countsOnly ? files : bytes;
  const percentage = maximum > 0 ? Math.min(100, Math.floor(100 * current / maximum)) : null;
  const rate = milliseconds >= 1000 && bytes > 0 ? formatBytes(bytes * 1000 / milliseconds) + "/s avg" : null;
  const units = exportTransferUnits[phaseKey];
  const count = totalFiles > 0 ? `${files} of ${totalFiles}` : files.toString();
  const checkpointSummary = units && `${count} ${units[0]} ${units[1]}`;
  return <div className="space-y-2 rounded-lg bg-slate-950/[0.035] px-3 py-2.5">
    <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 text-xs tabular-nums">
      <span className="font-semibold text-slate-800">
        {checkpointSummary ?? (countsOnly ? `${files} of ${totalFiles} ${phaseKey.endsWith("/shards") ? "shards read" : "checks passed"}` :
          formatBytes(bytes) + (totalBytes > 0 ? " of " + formatBytes(totalBytes) : " transferred"))}
      </span>
      {percentage !== null && <span className="font-semibold text-slate-800">{percentage}%</span>}
    </div>
    {(percentage !== null || active) && <progress className="worker-progress block w-full"
      aria-label={title + " progress"} aria-valuetext={percentage === null ? undefined : `${percentage}%`}
      max={maximum || 100} value={percentage === null ? undefined : Math.min(current, maximum)} />}
    {(units ? bytes > 0 : !countsOnly && (totalFiles > 0 || files > 0 || rate)) &&
      <div className="flex flex-wrap justify-between gap-x-3 gap-y-1 text-xs text-slate-600 tabular-nums">
        {units ? <span>{formatBytes(bytes)}</span> :
          totalFiles > 0 ? <span>{files} of {totalFiles} items verified</span> : files > 0 ? <span>{files} items transferred</span> : null}
        {rate && <span>{rate}</span>}
      </div>}
  </div>;
}

function PhaseDetail({ detail }: { detail: string }) {
  const [summary, ...rest] = detail.split("\n");
  if (rest.length === 0) return <p className="text-xs leading-relaxed text-slate-700 [overflow-wrap:anywhere]">{summary}</p>;
  return <div className="space-y-1 text-xs leading-relaxed text-slate-700 [overflow-wrap:anywhere]">
    <p>{summary}</p>
    <details>
      <summary className={link + " cursor-pointer"}>Full details</summary>
      <p className="mt-1 whitespace-pre-wrap">{rest.join("\n")}</p>
    </details>
  </div>;
}

interface PhaseNode {
  phase: Phase;
  children: PhaseNode[];
}

function phaseTree(phases: Phase[]): PhaseNode[] {
  const byKey = new Map(phases.map(phase => [phase.key, phase]));
  const children = new Map<string, Set<string>>();
  function add(key: string) {
    if (!key) return;
    const parent = key.slice(0, Math.max(0, key.lastIndexOf("/")));
    const siblings = children.get(parent) ?? new Set<string>();
    if (siblings.has(key)) return;
    siblings.add(key);
    children.set(parent, siblings);
    if (parent) add(parent);
  }
  for (const phase of phases) add(phase.key);

  function branch(parent: string): PhaseNode[] {
    return [...(children.get(parent) ?? [])].map((key): PhaseNode => {
      const descendants = branch(key);
      const phase = byKey.get(key);
      if (phase) return { phase, children: descendants };
      const start = Math.min(...descendants.map(({ phase }) => phase.started_at_ms));
      const end = Math.max(...descendants.map(({ phase }) => phase.started_at_ms + phase.elapsed_ms));
      const statuses = descendants.map(({ phase }) => phase.status);
      const status = (["running", "failed", "interrupted"] as const).find(status => statuses.includes(status))
        ?? (statuses.every(status => status === "skipped") ? "skipped" : "done");
      const title = key.endsWith("/timing") ? "Measured vLLM timings" :
        key === "gpu_import" ? "Restore GPU checkpoints" :
        key === "request_restore" ? "Recover request checkpoints" : key.slice(key.lastIndexOf("/") + 1).replaceAll("_", " ");
      return {
        phase: { key, title, status, started_at_ms: start, elapsed_ms: end - start, detail: null, transfer: null },
        children: descendants,
      };
    }).sort((a, b) => a.phase.started_at_ms - b.phase.started_at_ms);
  }
  return branch("");
}

function PhaseList({ nodes, label: listLabel }: { nodes: PhaseNode[]; label: string }) {
  return <ol aria-label={listLabel} className="relative space-y-3 before:absolute before:inset-y-4 before:left-[5px] before:w-px before:bg-slate-200">
    {nodes.map(({ phase, children }) => {
      const { label, tone, marker, surface } = phaseStyles[phase.status];
      const live = phase.status === "running";
      const start = new Date(phase.started_at_ms);
      const duration = live ? Math.max(phase.elapsed_ms, Date.now() - phase.started_at_ms) : phase.elapsed_ms;
      return <li key={phase.key} className="relative pl-5 sm:pl-6">
        <span aria-hidden="true" className={`absolute left-0 top-[1.15rem] size-3 rounded-full border ${marker}`} />
        <div className={`space-y-2.5 rounded-lg border px-3 py-3 sm:px-4 ${surface}`}>
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <h3 className="text-sm font-semibold text-slate-950">{phase.title}</h3>
            <Badge tone={tone}>{label}</Badge>
          </div>
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-600 tabular-nums">
            <time dateTime={start.toISOString()}>{phaseClock.format(start)}</time>
            <span>{elapsed(duration)}{live ? " elapsed" : ""}</span>
          </div>
          {phase.detail && <PhaseDetail detail={phase.detail} />}
          {phase.transfer && <TransferProgress value={phase.transfer} title={phase.title}
            milliseconds={phase.elapsed_ms} active={live} phaseKey={phase.key} />}
          {children.length > 0 && <details>
            <summary className={link + " w-fit cursor-pointer text-xs"}
              aria-label={`${phase.title}, ${children.length} subphases`}>
              {children.length} {children.length === 1 ? "subphase" : "subphases"}
            </summary>
            <div className="mt-2"><PhaseList nodes={children} label={`${phase.title} subphases`} /></div>
          </details>}
        </div>
      </li>;
    })}
  </ol>;
}

function WorkerTimeline({ phases }: { phases: Phase[] }) {
  const active = phases.filter(phase => phase.status === "running").length;
  return <Card title="Worker timeline" titleId="worker-timeline-title"
    action={active > 0 ? <Badge tone="active">{active === 1 ? "1 phase active" : active + " phases active"}</Badge> : undefined}>
    {phases.length === 0 ? <p className={muted}>This worker was recorded before phase tracking. Its events are available below.</p> :
      <PhaseList nodes={phaseTree(phases)} label="Worker phases in start order" />}
  </Card>;
}

function WorkerLog({ entries, expanded }: { entries: Entry[]; expanded: boolean }) {
  return <details open={expanded} className="rounded-xl border border-slate-200 bg-white px-4 py-3.5 shadow-xs sm:px-6">
    <summary className="cursor-pointer text-sm font-semibold text-slate-950">
      Event log <span className="ml-1 font-normal text-slate-600">({entries.length})</span>
    </summary>
    <div className="mt-4">
    {entries.length === 0 ? <p className={muted}>Worker events will appear here.</p> :
      <ol className="divide-y divide-slate-100">
        {entries.map((entry, index) => <li key={index}
          className="grid grid-cols-[1fr_auto] items-baseline gap-x-4 gap-y-1 py-3 text-sm first:pt-0 last:pb-0 sm:grid-cols-[max-content_5rem_minmax(0,1fr)]">
          <time className="text-xs text-slate-600 tabular-nums" dateTime={new Date(entry.at * 1000).toISOString()}>{timestamp(entry.at)}</time>
          <Badge tone={entry.level === "error" ? "error" : entry.level === "warning" ? "warning" : "neutral"}>
            <span className="capitalize">{entry.level}</span>
          </Badge>
          <div className="col-span-full grid gap-1 text-slate-800 [overflow-wrap:anywhere] sm:col-span-1">
            <span>{entry.message}</span>
            {(entry.elapsed_ms !== null || entry.bytes !== null) && <span className="text-xs text-slate-600 tabular-nums">
              {[
                entry.elapsed_ms === null ? null : elapsed(entry.elapsed_ms),
                entry.bytes === null ? null : formatBytes(entry.bytes),
              ].filter(Boolean).join(" · ")}
            </span>}
          </div>
        </li>)}
      </ol>}
    </div>
  </details>;
}

export function WorkerDetails({ id }: { id: string }) {
  const { data, error } = useWorkerHistory<WorkerDetail>("/api/workers/" + encodeURIComponent(id));
  const worker = data?.worker;
  return <Page>
    <div className="flex flex-wrap gap-4 text-sm">
      <a href="/workers" className={link}>← All workers</a>
      <a href={`/requests?worker=${encodeURIComponent(id)}`} className={link}>View requests</a>
    </div>
    {error && <Notice tone="error">{error}</Notice>}
    {!worker && !error && <p className={muted}>Loading worker…</p>}
    {worker && data && <>
      <PageHeading title={worker.offer.gpu || worker.offer.platform}
        description={<>{worker.offer.region} · <code>{worker.id.slice(0, 8)}</code></>}
        action={<WorkerStatus state={worker.state} />} />
      {worker.outcome && <WorkerOutcome data={data} />}
      <Suspense fallback={<p className={muted}>Loading worker resources…</p>}>
        <WorkerResourcesCharts workerId={worker.id}
          active={["allocating", "booting", "ready", "draining", "releasing"].includes(worker.state)} />
      </Suspense>
      <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)] lg:gap-5">
        <div className="min-w-0 space-y-4">
          <WorkerTimeline key={worker.id} phases={data.phases ?? []} />
          <WorkerLog entries={data.entries} expanded={!data.phases?.length} />
        </div>
        <aside aria-label="Worker details" className="min-w-0 space-y-4">
          <Card title="Lifecycle">
            <Facts rows={[
              ["Launch requested", timestamp(worker.started_at)],
              ["Time to ready", worker.ready_ms === null ? "—" : elapsed(worker.ready_ms)],
              ["Resources released", timestamp(worker.ended_at)],
            ]} />
          </Card>
          <Card title="Placement">
            <Facts rows={[
              ["Worker ID", <code>{worker.id}</code>],
              ["Nebius instance", <code>{worker.instance_id ?? "—"}</code>],
              ["Project", <code>{worker.offer.project_id}</code>],
              ["Preset", worker.offer.preset],
              ["Launch quote", formatPrice(worker.offer.gpu_hour_microusd) + " / GPU-hour"],
              ["Model", worker.model],
              ["Model revision", <code>{worker.revision}</code>],
            ]} />
          </Card>
        </aside>
      </div>
    </>}
  </Page>;
}

function WorkerOutcome({ data }: { data: WorkerDetail }) {
  const { worker, entries } = data;
  const latest = [...entries].reverse();
  const phases = data.phases ?? [];
  const notice = entries.find(entry => entry.level === "shutdown" || entry.message === "Worker received a shutdown notice");
  const handoff = phases.find(phase => phase.key === "drain");
  const gpu = phases.find(phase => phase.key === "gpu_export");
  const connection = latest.find(entry => entry.level === "connection");
  const shutdown = latest.find(entry => entry.level === "preemption" || entry.level === "provider_shutdown");
  const provider = latest.find(entry => entry.level === "provider");
  const service = latest.find(entry => entry.level === "service");
  const outcomeEntry = latest.find(entry => entry.message === worker.outcome);
  const failed = worker.state === "failed" || outcomeEntry?.level === "error";
  const legacyDisconnect = worker.outcome === "worker connection lost";
  const cause = legacyDisconnect ? "Worker connection lost · cause unknown" : worker.outcome;
  const showHandoff = failed || !!notice || !!handoff || !!gpu;
  const observedAt = outcomeEntry?.at ?? null;
  return <Card title="Worker outcome" titleId="worker-outcome-title"
    action={observedAt !== null ? <time dateTime={new Date(observedAt * 1000).toISOString()}
      className="text-xs tabular-nums text-slate-600">{timestamp(observedAt)}</time> : undefined}>
    <p className={"whitespace-pre-wrap break-words rounded-lg px-3.5 py-3 text-sm font-semibold " +
      (failed ? "bg-rose-50 text-rose-950" : "bg-slate-50 text-slate-900")}>{cause}</p>
    <dl className="mt-3 grid gap-x-6 gap-y-3 sm:grid-cols-2">
      {connection && <OutcomeEvidence label="Gateway connection" message={connection.message} at={connection.at} />}
      {shutdown && <OutcomeEvidence label="Shutdown cause" message={shutdown.message} at={shutdown.at} />}
      {provider && <OutcomeEvidence label="Provider status" message={provider.message} at={provider.at} />}
      {service && <OutcomeEvidence label="Guest service exit" message={service.message} at={service.at} />}
      {showHandoff && <>
        <OutcomeEvidence label="Shutdown signal" message={notice?.message ??
          (handoff ? "Worker reported a shutdown notice" : "No shutdown notice recorded")} at={notice?.at} />
        <OutcomeEvidence label="GPU checkpoint" message={gpu
          ? phaseStyles[gpu.status].label + (gpu.detail ? " · " + gpu.detail.split("\n")[0] : "")
          : "No GPU checkpoint recorded"} />
      </>}
      {legacyDisconnect && !provider && <OutcomeEvidence label="Provider status" message="No provider stop reason was recorded before cleanup" />}
    </dl>
  </Card>;
}

function OutcomeEvidence({ label, message, at }: { label: string; message: string; at?: number }) {
  return <div className="min-w-0 rounded-lg border border-slate-200 px-3.5 py-2.5">
    <dt className="text-xs font-semibold text-slate-900">{label}</dt>
    <dd className="mt-1 break-words text-sm leading-snug text-slate-700">{message}</dd>
    {at !== undefined && <dd className="mt-1.5 text-xs tabular-nums text-slate-600">
      <time dateTime={new Date(at * 1000).toISOString()}>{timestamp(at)}</time>
    </dd>}
  </div>;
}
