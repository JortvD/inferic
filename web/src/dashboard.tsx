import { lazy, Suspense, useEffect, useState } from "react";
import { errorMessage, post } from "./api";
import { formatPrice } from "./format";
import type { StagingStatus } from "./artifact-staging";
import { NebiusSetup } from "./nebius";
import { RecentRequests } from "./recent-requests";
import { Actions, Badge, Button, Card, DataTable, Input, link, muted, Notice, Page, PageHeading } from "./ui";

const LiveOverview = lazy(() => import("./live-overview"));

interface Placement {
  region: string;
  gpu: string;
  gpu_hour_microusd: number;
}

interface Offer extends Placement {
  provider: string;
  platform: string;
  preset: string;
  vram_gb_per_gpu: number;
}

interface Status {
  gateway: string;
  worker: {
    state: string;
    detail: string | null;
    placement: Placement | null;
    offers: Offer[];
    offers_updated_at?: number | null;
    staging: StagingStatus | null;
  };
  artifact_ready: boolean;
  configured: boolean;
  bucket_project: string | null;
  installing: boolean;
  paused: boolean;
  idle_seconds: number;
}

const labels: Record<string, string> = {
  unconfigured: "Setup required",
  idle: "Scaled to zero",
  looking_for_spot: "Comparing spot offers",
  waiting_for_capacity: "Waiting for spot capacity",
  allocating: "Allocating worker",
  booting: "Starting worker",
  reconnecting: "Reconnecting worker",
  waiting_for_vm_stop: "Waiting for previous VM to stop",
  ready: "Worker ready",
  staging: "Staging artifacts",
  object_storage_setup_required: "Object Storage setup required",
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
  const [copying, setCopying] = useState(false);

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
    if (!status || copying) return;
    setCopying(true);
    setActionError("");
    try {
      await navigator.clipboard.writeText(status.gateway);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2_000);
    } catch {
      setActionError("Could not copy the gateway URL.");
    } finally {
      setCopying(false);
    }
  }

  const offers = worker.offers ?? [];

  return <Page>
    <PageHeading title="Inference" description="Qwen3.8-27B-FP8"
      action={<Badge tone={tone}>{labels[worker.state] ?? "Connecting"}</Badge>} />
    {loadError && <Notice tone="error">{loadError}</Notice>}
    <Card title="Response gateway" id="response-gateway" titleId="response-gateway-title"
      action={<Badge tone={status.artifact_ready ? "success" : "neutral"}>
        {status.artifact_ready ? "Model ready" : status.installing ? "Staging model" : "Setup required"}
      </Badge>}>
      <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(15rem,0.65fr)]">
        <div className="min-w-0 rounded-lg border border-slate-200 bg-slate-50 px-3.5 py-3">
          <p className="text-xs font-semibold text-slate-600">Base URL</p>
          <div className="mt-1.5 flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
            <code className="min-w-0 text-slate-900">{status.gateway}</code>
            <Button disabled={copying} onClick={() => void copyGateway()}>{copied ? "Copied" : "Copy URL"}</Button>
          </div>
        </div>
        <div className="min-w-0 rounded-lg border border-slate-200 bg-slate-50 px-3.5 py-3">
          <p className="text-xs font-semibold text-slate-600">API keys</p>
          <a href="/keys" className={link + " mt-2.5 inline-block text-sm"}>Manage API keys</a>
        </div>
      </div>
      <p role="status" className="sr-only">{copied ? "Gateway URL copied" : ""}</p>
    </Card>
    {actionError && <Notice tone="error">{actionError}</Notice>}
    {(!status.artifact_ready || worker.staging) && <NebiusSetup
      busy={status.installing} configured={status.configured} bucketProject={status.bucket_project}
      artifactReady={status.artifact_ready} staging={worker.staging} detail={worker.detail}
      storageSetupRequired={worker.state === "object_storage_setup_required"}
      gateway={status.gateway} refresh={refresh}
    />}
    <Card title="Worker settings">
      <dl className="grid gap-3 sm:grid-cols-3">
        {[
          ["GPU", placement?.gpu ?? "—"],
          ["Region", placement?.region ?? "—"],
          ["Launch quote", placement ? formatPrice(placement.gpu_hour_microusd) + " / hr" : "—"],
        ].map(([label, value]) => <div key={label} className="min-w-0 rounded-lg bg-slate-50 px-3 py-2 ring-1 ring-inset ring-slate-200">
          <dt className="text-xs text-slate-600">{label}</dt>
          <dd className="mt-1 text-sm font-semibold tabular-nums text-slate-900">{value}</dd>
        </div>)}
      </dl>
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
    {worker.detail && worker.detail !== worker.staging?.failure && <Notice tone="warning">{worker.detail}</Notice>}
    <Suspense fallback={<p className={muted}>Loading live overview…</p>}><LiveOverview /></Suspense>
    <Card title="Offers" titleId="offers-title" action={worker.offers_updated_at ?
      <span className="text-xs text-slate-600">Updated {new Date(worker.offers_updated_at * 1000).toLocaleTimeString()}</span> : undefined}>
      {offers.length === 0 ? <p className={muted}>No eligible spot offers are available under the current cap.</p> :
        <DataTable label="Spot offers" columns={["Provider", "GPU", "Region", "Preset", "GPU / hour"]}>
          {offers.map(offer => <tr key={JSON.stringify(offer)}>
            <td>{offer.provider}</td>
            <td><span className="font-medium">{offer.gpu || offer.platform}</span>
              <span className="mt-0.5 block whitespace-nowrap text-xs text-slate-600">{offer.vram_gb_per_gpu} GB VRAM</span></td>
            <td className="whitespace-nowrap">{offer.region}</td>
            <td><code>{offer.preset}</code></td>
            <td className="whitespace-nowrap font-medium tabular-nums">{formatPrice(offer.gpu_hour_microusd)}</td>
          </tr>)}
        </DataTable>}
    </Card>
    <RecentRequests />
  </Page>;
}
