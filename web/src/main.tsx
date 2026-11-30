import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { NebiusSetup, post, type StagingStatus } from "./nebius";
import { SpotWorkerHistory, SpotWorkerDetails } from "./worker-history";
import { elapsed, formatPrice } from "./format";
import "./style.css";

interface Project {
  project: string;
  region: string;
  quote: number | null;
  gpu: string | null;
  diagnostic: string | null;
}

interface Phase {
  phase: string;
  elapsed_ms: number;
  bytes?: number | null;
}

interface Placement {
  project_id: string;
  region: string;
  gpu: string;
  gpu_hour_microusd: number;
}

interface Status {
  gateway: string;
  worker: {
    state: string;
    detail: string | null;
    placement: Placement | null;
    projects: Project[];
    phases: Phase[];
    attempts: string[];
    staging: StagingStatus | null;
  };
  artifact_ready: boolean;
  configured: boolean;
  bucket_project: string | null;
  installing: boolean;
  paused: boolean;
  requests: number;
  idle_seconds: number;
  recent_requests: RequestTiming[];
}

interface RequestTiming {
  id: string;
  started: number;
  first_output_ms: number | null;
  recovery_ms: number | null;
  recoveries: number;
  outcome: string | null;
}

const labels: Record<string, string> = {
  unconfigured: "Setup required",
  idle: "Scaled to zero",
  looking_for_spot: "Comparing spot offers",
  waiting_for_capacity: "Waiting for spot capacity",
  allocating: "Allocating worker",
  booting: "Starting worker",
  ready: "Worker ready",
  staging: "Staging artifacts",
  cleaning_up: "Releasing worker",
  install_failed: "Setup failed",
  paused: "Paused",
  error: "Needs attention",
};

function Dashboard() {
  const [status, setStatus] = useState<Status | null>(null);
  const [loadError, setLoadError] = useState("");
  const [actionError, setActionError] = useState("");
  const [working, setWorking] = useState(false);
  const [copied, setCopied] = useState(false);

  async function refresh() {
    try {
      const response = await fetch("/api/status", { cache: "no-store" });
      if (!response.ok) throw new Error(`Dashboard unavailable (HTTP ${response.status})`);
      setStatus(await response.json());
      setLoadError("");
    } catch (error) {
      setLoadError(error instanceof Error ? error.message : String(error));
    }
  }

  useEffect(() => {
    void refresh();
    const interval = window.setInterval(refresh, 2_500);
    return () => window.clearInterval(interval);
  }, []);

  async function act(path: string, payload: object) {
    setWorking(true);
    setActionError("");
    try {
      await post(path, payload);
      await refresh();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setWorking(false);
    }
  }

  const worker = status?.worker;
  const state = worker?.state || "connecting";
  const activePlacement = worker?.placement && ["ready", "booting", "allocating"].includes(state);
  return <main>
      {loadError && <p className="error" role="alert">{loadError}</p>}
      {!status || !worker ? <p className="muted">Connecting to the gateway…</p> : <>
        <div className="section-title">
          <div><h1>Inference</h1><p className="muted">Qwen3.8-27B-FP8 on Nebius spot</p></div>
          <span className={`status ${state === "ready" ? "online" : ""}`}>{labels[state] ?? "Connecting"}</span>
        </div>
        {(!status.artifact_ready || worker.staging) && <NebiusSetup
          busy={status.installing} configured={status.configured} bucketProject={status.bucket_project}
          artifactReady={status.artifact_ready} staging={worker.staging} detail={worker.detail}
          gateway={status.gateway} refresh={refresh}
        />}
        <div className="overview">
          <section className="panel" id="codex-gateway">
            <h2>Codex gateway</h2>
            <div className="copy-row">
              <code>{status.gateway}</code>
              <button onClick={async () => {
                try {
                  await navigator.clipboard.writeText(status.gateway);
                  setCopied(true);
                  window.setTimeout(() => setCopied(false), 1_500);
                } catch { setActionError("Could not copy the gateway URL."); }
              }}>{copied ? "Copied" : "Copy"}</button>
            </div>
            <dl>
              <div><dt>Requests</dt><dd>{status.requests}</dd></div>
              <div><dt>Model artifacts</dt><dd>{status.artifact_ready ? "Ready in Object Storage" : status.installing ? "Staging" : "Awaiting install"}</dd></div>
            </dl>
          </section>
          <section className="panel">
            <h2>Spot worker</h2>
            <dl>
              <div><dt>GPU</dt><dd>{activePlacement ? worker.placement?.gpu : "—"}</dd></div>
              <div><dt>Region</dt><dd>{activePlacement ? worker.placement?.region : "—"}</dd></div>
              <div><dt>Launch quote</dt><dd>{activePlacement ? `${formatPrice(worker.placement!.gpu_hour_microusd)} / hr` : "—"}</dd></div>
            </dl>
            <div className="controls">
              <form onSubmit={(event) => {
                event.preventDefault();
                const values = new FormData(event.currentTarget);
                void act("/api/worker/settings", { idle_seconds: Number(values.get("idle")) });
              }}>
                <label className="idle-label">Idle timeout
                  <input key={status.idle_seconds} type="number" name="idle" min="30" max="3600" step="1" defaultValue={status.idle_seconds} required />
                  <span>s</span>
                </label>
                <button disabled={working}>Save</button>
              </form>
              <button disabled={working || !status.artifact_ready} onClick={() => void act("/api/worker/pause", { paused: !status.paused })}>
                {status.paused ? "Allow launches" : "Drain and pause"}
              </button>
            </div>
          </section>
        </div>
        {actionError && <p className="error" role="alert">{actionError}</p>}
        {worker.detail && worker.detail !== worker.staging?.failure && <p className="notice" role="status">{worker.detail}</p>}
        <section className="panel">
          <h2>Nebius projects</h2>
          {worker.projects.length === 0 ? <p className="muted">Project quotes appear after connecting Nebius.</p> : <div className="table-wrap">
            <table><thead><tr><th>Region</th><th>Project</th><th>GPU</th><th>GPU / hour</th><th>Placement</th></tr></thead>
              <tbody>{[...worker.projects].sort((a, b) => (a.quote ?? Infinity) - (b.quote ?? Infinity)).map(project =>
                <tr key={project.project}>
                  <td>{project.region}</td><td><code>{project.project}</code></td>
                  <td>{project.gpu ?? "—"}</td><td>{formatPrice(project.quote)}</td><td>{project.diagnostic ?? "Eligible"}</td>
                </tr>)}</tbody>
            </table>
          </div>}
        </section>
        <SpotWorkerHistory preview />
        {worker.phases.length > 0 && <section className="panel">
          <h2>Worker startup</h2>
          <dl>{worker.phases.map((phase, index) => <div key={`${phase.phase}-${index}`}>
            <dt>{phase.phase.replaceAll("_", " ")}</dt>
            <dd>{elapsed(phase.elapsed_ms)}{phase.bytes ? ` · ${(phase.bytes / 2 ** 30).toFixed(1)} GiB` : ""}</dd>
          </div>)}</dl>
        </section>}
        {!!status.recent_requests?.length && <section className="panel">
          <h2>Recent request timings</h2>
          <div className="table-wrap"><table>
            <thead><tr><th>Started</th><th>First output</th><th>Last recovery</th><th>Result</th></tr></thead>
            <tbody>{status.recent_requests.map(request => <tr key={request.id}>
              <td>{new Date(request.started * 1000).toLocaleTimeString()}</td>
              <td>{request.first_output_ms === null ? "—" : elapsed(request.first_output_ms)}</td>
              <td>{request.recovery_ms === null ? "—" : `${elapsed(request.recovery_ms)} · ${request.recoveries} total`}</td>
              <td>{request.outcome ?? "Running"}</td>
            </tr>)}</tbody>
          </table></div>
        </section>}
        {worker.attempts.length > 0 && <details className="panel"><summary>Previous launch attempts</summary>
          <ul>{worker.attempts.map((attempt, index) => <li key={index}>{attempt}</li>)}</ul>
        </details>}
      </>}
  </main>;
}

function App() {
  const pathname = window.location.pathname.replace(/\/$/, "");
  const workerId = /^\/workers\/([^/]+)$/.exec(pathname)?.[1];
  return <>
    <header className="top"><div className="top-inner">
      <a className="wordmark" href="/"><span className="glyph" aria-hidden="true">I</span> Inferic</a>
      <nav className="top-nav" aria-label="Main navigation">
        <a href="/" aria-current={pathname === "" ? "page" : undefined}>Dashboard</a>
        <a href="/workers" aria-current={pathname.startsWith("/workers") ? "page" : undefined}>Spot workers</a>
      </nav>
    </div></header>
    {workerId ? <SpotWorkerDetails id={workerId} /> : pathname === "/workers" ?
      <main><SpotWorkerHistory /></main> : <Dashboard />}
  </>;
}

createRoot(document.getElementById("root")!).render(<App />);
