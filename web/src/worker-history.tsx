import { useEffect, useState } from "react";
import { elapsed, formatPrice } from "./format";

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
          const message = response.status === 404 ? "Spot worker not found." : `Could not load spot worker history (HTTP ${response.status}).`;
          throw new Error(message);
        }
        const result: T = await response.json();
        if (!controller.signal.aborted) {
          setData(result);
          setError("");
        }
      } catch (error) {
        if (!controller.signal.aborted) setError(error instanceof Error ? error.message : String(error));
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

function WorkerStatus({ worker }: { worker: Worker }) {
  const tone = worker.state === "ready" ? "online" : worker.state === "failed" ? "failed" : "";
  return <span className={`status ${tone}`}>{labels[worker.state] ?? worker.state}</span>;
}

export function SpotWorkerHistory({ preview = false }: { preview?: boolean }) {
  const before = preview ? null : new URLSearchParams(window.location.search).get("before");
  const { data, error } = useWorkerHistory<WorkerPage>(before ? `/api/workers?before=${encodeURIComponent(before)}` : "/api/workers");
  const rows = preview ? data?.workers.slice(0, 5) : data?.workers;
  return <section className={preview ? "panel" : undefined} aria-labelledby="worker-history-title">
    <div className="history-heading">
      {preview ? <h2 id="worker-history-title">Recent spot workers</h2> : <h1 id="worker-history-title">Spot workers</h1>}
      {preview && <a href="/workers">View all workers</a>}
    </div>
    {error && <p className="error" role="alert">{error}</p>}
    {!data && !error && <p className="muted">Loading spot workers…</p>}
    {rows?.length === 0 && <p className="muted">Worker history appears when Inferic attempts a spot launch.</p>}
    {!!rows?.length && <div className={preview ? "table-wrap" : "panel table-wrap"}>
      <table>
        <thead><tr><th>Worker</th><th>Region</th><th>Status</th><th>Launch quote</th><th>Started</th></tr></thead>
        <tbody>{rows.map(worker => <tr key={worker.id}>
          <td><a className="worker-link" href={`/workers/${worker.id}`}>{worker.offer.gpu || worker.offer.platform}
            <code>{worker.id.slice(0, 8)}</code>
          </a></td>
          <td>{worker.offer.region}</td>
          <td><WorkerStatus worker={worker} /></td>
          <td>{formatPrice(worker.offer.gpu_hour_microusd)} / hr</td>
          <td>{timestamp(worker.started_at)}</td>
        </tr>)}</tbody>
      </table>
    </div>}
    {!preview && (before || data?.next_before) && <nav className="history-navigation" aria-label="Worker history pages">
      {before && <a href="/workers">Latest workers</a>}
      {data?.next_before && <a href={`/workers?before=${data.next_before}`}>Older workers</a>}
    </nav>}
  </section>;
}

export function SpotWorkerDetails({ id }: { id: string }) {
  const { data, error } = useWorkerHistory<WorkerDetail>(`/api/workers/${encodeURIComponent(id)}`);
  const worker = data?.worker;
  return <main>
    <a className="back-link" href="/workers">← All spot workers</a>
    {error && <p className="error" role="alert">{error}</p>}
    {!worker && !error && <p className="muted">Loading worker…</p>}
    {worker && data && <>
      <div className="section-title">
        <div><h1>{worker.offer.gpu || worker.offer.platform}</h1>
          <p className="muted">{worker.offer.region} · <code>{worker.id.slice(0, 8)}</code></p></div>
        <WorkerStatus worker={worker} />
      </div>
      <div className="overview">
        <section className="panel">
          <h2>Placement</h2>
          <dl>
            <div><dt>Worker ID</dt><dd><code>{worker.id}</code></dd></div>
            <div><dt>Nebius instance</dt><dd><code>{worker.instance_id ?? "—"}</code></dd></div>
            <div><dt>Project</dt><dd><code>{worker.offer.project_id}</code></dd></div>
            <div><dt>Preset</dt><dd>{worker.offer.preset}</dd></div>
            <div><dt>Launch quote</dt><dd>{formatPrice(worker.offer.gpu_hour_microusd)} / GPU-hour</dd></div>
            <div><dt>Model</dt><dd>{worker.model}</dd></div>
            <div><dt>Model revision</dt><dd><code>{worker.revision}</code></dd></div>
          </dl>
        </section>
        <section className="panel">
          <h2>Lifecycle</h2>
          <dl>
            <div><dt>Launch requested</dt><dd>{timestamp(worker.started_at)}</dd></div>
            <div><dt>Time to ready</dt><dd>{worker.ready_ms === null ? "—" : elapsed(worker.ready_ms)}</dd></div>
            <div><dt>Resources released</dt><dd>{timestamp(worker.ended_at)}</dd></div>
            {worker.outcome && <div><dt>Outcome</dt><dd>{worker.outcome}</dd></div>}
          </dl>
        </section>
      </div>
      <section className="panel">
        <h2>Worker log</h2>
        {data.entries.length === 0 ? <p className="muted">Worker events will appear here.</p> : <ol className="worker-log">
          {data.entries.map((entry, index) => <li key={index}>
            <time dateTime={new Date(entry.at * 1000).toISOString()}>{timestamp(entry.at)}</time>
            <span className={`log-level ${entry.level}`}>{entry.level}</span>
            <div className="log-message">
              <span>{entry.message}</span>
              {(entry.elapsed_ms !== null || entry.bytes !== null) && <span className="field-hint">
                {[
                  entry.elapsed_ms === null ? null : elapsed(entry.elapsed_ms),
                  entry.bytes === null ? null : `${(entry.bytes / 2 ** 30).toFixed(2)} GiB`,
                ].filter(Boolean).join(" · ")}
              </span>}
            </div>
          </li>)}
        </ol>}
      </section>
    </>}
  </main>;
}
