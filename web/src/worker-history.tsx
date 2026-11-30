import { useEffect, useState } from "react";
import { errorMessage } from "./api";
import { elapsed, formatPrice } from "./format";
import { Badge, Card, DataTable, Facts, link, muted, Notice, Page, PageHeading } from "./ui";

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
  next_before: number | null;
}

interface WorkerDetail {
  worker: Worker;
  entries: Entry[];
}

const labels: Record<string, string> = {
  allocating: "Allocating",
  booting: "Starting",
  ready: "Ready",
  releasing: "Releasing",
  released: "Released",
  failed: "Failed",
};

const timeFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

function timestamp(time: number | null) {
  return time === null ? "—" : timeFormat.format(time * 1000);
}

function useWorkerHistory<T>(endpoint: string) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    let pending = false;
    async function refresh() {
      if (pending || controller.signal.aborted) return;
      pending = true;
      try {
        const response = await fetch(endpoint, { cache: "no-store", signal: controller.signal });
        if (!response.ok) {
          const message = response.status === 404 ? "Worker not found." : `Could not load worker history (HTTP ${response.status}).`;
          throw new Error(message);
        }
        const result: T = await response.json();
        if (!controller.signal.aborted) {
          setData(result);
          setError("");
        }
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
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
  return { data, error };
}

function WorkerStatus({ state }: { state: string }) {
  const tone = state === "ready" ? "success" : state === "failed" ? "error"
    : state === "released" ? "neutral" : "active";
  return <Badge tone={tone}>{labels[state] ?? state}</Badge>;
}

export function WorkerHistory({ preview = false }: { preview?: boolean }) {
  const before = preview ? null : new URLSearchParams(window.location.search).get("before");
  const endpoint = before ? "/api/workers?before=" + encodeURIComponent(before) : "/api/workers";
  const { data, error } = useWorkerHistory<WorkerPage>(endpoint);
  const workers = preview ? data?.workers.slice(0, 5) : data?.workers;
  const history = <div className="space-y-3">
    {error && <Notice tone="error">{error}</Notice>}
    {!data && !error && <p className={muted}>Loading workers…</p>}
    {workers?.length === 0 && <p className={muted}>Worker history appears when Inferic attempts a spot launch.</p>}
    {!!workers?.length && <DataTable label="Worker history" columns={["Worker", "Region", "Status", "Launch quote", "Started"]}>
      {workers.map(worker => <tr key={worker.id}>
        <td className="whitespace-nowrap">
          <a className={link} href={"/workers/" + worker.id}>{worker.offer.gpu || worker.offer.platform}
            <code className="mt-0.5 block font-normal text-slate-600">{worker.id.slice(0, 8)}</code>
          </a>
        </td>
        <td>{worker.offer.region}</td>
        <td><WorkerStatus state={worker.state} /></td>
        <td className="whitespace-nowrap">{formatPrice(worker.offer.gpu_hour_microusd)} / hr</td>
        <td className="whitespace-nowrap text-slate-600">{timestamp(worker.started_at)}</td>
      </tr>)}
    </DataTable>}
  </div>;

  if (preview) return <Card title="Recent workers" titleId="worker-history-title"
    action={<a href="/workers" className={link + " text-sm"}>View all workers</a>}>
    {history}
  </Card>;

  return <Page>
    <PageHeading title="Workers" />
    <Card>{history}</Card>
    {(before || data?.next_before) && <nav className="flex flex-wrap items-center gap-5 text-sm" aria-label="Worker history pages">
      {before && <a className={link} href="/workers">Latest workers</a>}
      {data?.next_before && <a className={link} href={"/workers?before=" + data.next_before}>Older workers</a>}
    </nav>}
  </Page>;
}

function WorkerLog({ entries }: { entries: Entry[] }) {
  return <Card title="Worker log">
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
                entry.bytes === null ? null : (entry.bytes / 2 ** 30).toFixed(2) + " GiB",
              ].filter(Boolean).join(" · ")}
            </span>}
          </div>
        </li>)}
      </ol>}
  </Card>;
}

export function WorkerDetails({ id }: { id: string }) {
  const { data, error } = useWorkerHistory<WorkerDetail>("/api/workers/" + encodeURIComponent(id));
  const worker = data?.worker;
  return <Page>
    <a href="/workers" className={link + " inline-block text-sm"}>← All workers</a>
    {error && <Notice tone="error">{error}</Notice>}
    {!worker && !error && <p className={muted}>Loading worker…</p>}
    {worker && data && <>
      <PageHeading title={worker.offer.gpu || worker.offer.platform}
        description={<>{worker.offer.region} · <code>{worker.id.slice(0, 8)}</code></>}
        action={<WorkerStatus state={worker.state} />} />
      <div className="grid items-start gap-4 lg:grid-cols-2">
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
        <Card title="Lifecycle">
          <Facts rows={[
            ["Launch requested", timestamp(worker.started_at)],
            ["Time to ready", worker.ready_ms === null ? "—" : elapsed(worker.ready_ms)],
            ["Resources released", timestamp(worker.ended_at)],
            ...(worker.outcome ? [["Outcome", worker.outcome] as const] : []),
          ]} />
        </Card>
      </div>
      <WorkerLog entries={data.entries} />
    </>}
  </Page>;
}
