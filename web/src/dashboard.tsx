import { lazy, Suspense, useEffect, useState } from "react";
import { errorMessage, post } from "./api";
import { elapsed, formatPrice } from "./format";
import type { StagingStatus } from "./artifact-staging";
import { NebiusSetup } from "./nebius";
import { WorkerHistory } from "./worker-history";
import { Actions, Badge, Button, Card, DataTable, Facts, Input, muted, Notice, Page, PageHeading } from "./ui";

const LiveOverview = lazy(() => import("./live-overview"));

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

export function Dashboard() {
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
      setLoadError(errorMessage(error));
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
      setActionError(errorMessage(error));
    } finally {
      setWorking(false);
    }
  }

  if (!status) return <Page>
    {loadError ? <Notice tone="error">{loadError}</Notice> : <p className={muted}>Connecting to the gateway…</p>}
  </Page>;

  const { worker } = status;
  const placement = ["ready", "booting", "allocating"].includes(worker.state) ? worker.placement : null;
  const tone = worker.state === "ready" ? "success"
    : ["install_failed", "error"].includes(worker.state) ? "error"
    : ["unconfigured", "paused"].includes(worker.state) ? "warning"
    : worker.state === "idle" ? "neutral" : "active";

  async function copyGateway() {
    if (!status) return;
    try {
      await navigator.clipboard.writeText(status.gateway);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1_500);
    } catch {
      setActionError("Could not copy the gateway URL.");
    }
  }

  return <Page>
    <PageHeading title="Inference" description="Qwen3.8-27B-FP8 on Nebius spot"
      action={<Badge tone={tone}>{labels[worker.state] ?? "Connecting"}</Badge>} />
    {loadError && <Notice tone="error">{loadError}</Notice>}
    {(!status.artifact_ready || worker.staging) && <NebiusSetup
      busy={status.installing} configured={status.configured} bucketProject={status.bucket_project}
      artifactReady={status.artifact_ready} staging={worker.staging} detail={worker.detail}
      gateway={status.gateway} refresh={refresh}
    />}
    <Suspense fallback={<p className={muted}>Loading live overview…</p>}><LiveOverview /></Suspense>
    <div className="grid gap-4 lg:grid-cols-2">
      <Card title="Codex gateway" id="codex-gateway">
        <div className="mb-4 flex items-center justify-between gap-2 rounded-lg border border-slate-200 bg-slate-50 p-1.5 pl-3">
          <code className="min-w-0 text-slate-800">{status.gateway}</code>
          <Button onClick={() => void copyGateway()}>{copied ? "Copied" : "Copy"}</Button>
        </div>
        <Facts rows={[
          ["Model artifacts", status.artifact_ready ? "Ready in Object Storage" : status.installing ? "Staging" : "Awaiting install"],
        ]} />
      </Card>
      <Card title="Worker">
        <Facts rows={[
          ["GPU", placement?.gpu ?? "—"],
          ["Region", placement?.region ?? "—"],
          ["Launch quote", placement ? formatPrice(placement.gpu_hour_microusd) + " / hr" : "—"],
        ]} />
        <div className="mt-4 border-t border-slate-100 pt-4">
          <Actions>
            <form className="flex flex-wrap items-center gap-2" onSubmit={event => {
              event.preventDefault();
              const values = new FormData(event.currentTarget);
              void act("/api/worker/settings", { idle_seconds: Number(values.get("idle")) });
            }}>
              <label className="flex items-center gap-2 text-sm text-slate-700">Idle timeout
                <Input key={status.idle_seconds} className="w-18 tabular-nums" type="number" name="idle"
                  min="30" max="3600" step="1" defaultValue={status.idle_seconds} required />
                <span>s</span>
              </label>
              <Button type="submit" disabled={working}>Save</Button>
            </form>
            <Button disabled={working || !status.artifact_ready} onClick={() => void act("/api/worker/pause", { paused: !status.paused })}>
              {status.paused ? "Allow launches" : "Drain and pause"}
            </Button>
          </Actions>
        </div>
      </Card>
    </div>
    {actionError && <Notice tone="error">{actionError}</Notice>}
    {worker.detail && worker.detail !== worker.staging?.failure && <Notice tone="warning">{worker.detail}</Notice>}
    <Card title="Nebius projects">
      {worker.projects.length === 0 ? <p className={muted}>Project quotes appear after connecting Nebius.</p> :
        <DataTable label="Nebius project quotes" columns={["Region", "Project", "GPU", "GPU / hour", "Placement"]}>
          {[...worker.projects].sort((a, b) => (a.quote ?? Infinity) - (b.quote ?? Infinity)).map(project =>
            <tr key={project.project}>
              <td>{project.region}</td><td><code>{project.project}</code></td>
              <td>{project.gpu ?? "—"}</td><td>{formatPrice(project.quote)}</td><td>{project.diagnostic ?? "Eligible"}</td>
            </tr>)}
        </DataTable>}
    </Card>
    <WorkerHistory preview />
    {worker.phases.length > 0 && <Card title="Worker startup">
      <Facts rows={worker.phases.map(phase => [
        phase.phase.replaceAll("_", " "),
        elapsed(phase.elapsed_ms) + (phase.bytes ? " · " + (phase.bytes / 2 ** 30).toFixed(1) + " GiB" : ""),
      ])} />
    </Card>}
    {!!status.recent_requests?.length && <Card title="Recent request timings">
      <DataTable label="Recent request timings" columns={["Started", "First output", "Last recovery", "Result"]}>
        {status.recent_requests.map(request => <tr key={request.id}>
          <td>{new Date(request.started * 1000).toLocaleTimeString()}</td>
          <td>{request.first_output_ms === null ? "—" : elapsed(request.first_output_ms)}</td>
          <td>{request.recovery_ms === null ? "—" : elapsed(request.recovery_ms) + " · " + request.recoveries + " total"}</td>
          <td>{request.outcome ?? "Running"}</td>
        </tr>)}
      </DataTable>
    </Card>}
    {worker.attempts.length > 0 && <details className="rounded-xl border border-slate-200 bg-white p-4 text-sm shadow-xs sm:p-6">
      <summary className="cursor-pointer font-semibold">Previous launch attempts</summary>
      <ul className="mt-3 list-disc space-y-1.5 pl-5 text-slate-700 [overflow-wrap:anywhere]">
        {worker.attempts.map((attempt, index) => <li key={index}>{attempt}</li>)}
      </ul>
    </details>}
  </Page>;
}
