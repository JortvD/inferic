import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { apiFetch, errorMessage } from "./api";
import { formatPrice } from "./format";
import { CostPeriod, CostSummary, useCosts } from "./costs";
import type { StagingStatus } from "./artifact-staging";
import { RecentRequests } from "./recent-requests";
import { Badge, Button, Card, DataTable, link, muted, Notice, Page } from "./ui";

const LiveOverview = lazy(() => import("./live-overview"));
interface Placement {
  region: string;
  gpu: string;
  gpu_hour_microusd: number;
}

interface Offer extends Placement {
  provider: string;
  platform: string;
  preset: string | null;
  project?: string | null;
  readiness?: { basis_points: number; samples: number } | null;
  vram_gb_per_gpu: number | null;
  exclusion?: keyof typeof exclusionLabels | null;
}

const exclusionLabels = {
  unsupported_platform: "Unsupported GPU platform",
  region_excluded: "Region outside allowlist",
  above_hourly_cap: "Above hourly cap",
  no_project: "No project in this region",
  no_eligible_placement: "No eligible preset or subnet found",
} as const;

export interface CapacitySettings {
  active_requests: number;
  total_requests: number;
  worker: {
    max_num_seqs: number;
    max_num_batched_tokens: number;
    kv_cache_gib: number;
  };
}

export interface WarmSchedule {
  enabled: boolean;
  timezone: string;
  weekdays: number[];
  start: string;
  end: string;
}

export interface Status {
  schedule: WarmSchedule;
  schedule_status: { active: boolean; next_change_ms: number | null };
  gateway: string;
  current_worker: CurrentWorker | null;
  worker: {
    state: string;
    detail: string | null;
    retry_at_ms?: number | null;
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
  requests: number;
  idle_seconds: number;
  capacity: CapacitySettings;
  gpu_scores: Record<string, number>;
}


interface CurrentWorker {
  id: string;
  state: string;
  offer: Placement;
}

const labels: Record<string, string> = {
  unconfigured: "Setup required",
  idle: "Scaled to zero",
  looking_for_spot: "Comparing spot offers",
  waiting_for_capacity: "Waiting for spot capacity",
  allocating: "Allocating worker",
  booting: "Starting worker",
  reconnecting: "Reconnecting worker",
  engine_recovering: "Restarting the inference engine",
  waiting_for_vm_stop: "Waiting for previous VM to stop",
  ready: "Worker ready",
  staging: "Preparing Object Storage",
  object_storage_setup_required: "Object Storage setup required",
  cleaning_up: "Releasing worker",
  install_failed: "Setup failed",
  paused: "Paused",
  error: "Needs attention",
};


export function useStatus() {
  const [status, setStatus] = useState<Status | null>(null);
  const [loadError, setLoadError] = useState("");
  const requestId = useRef(0);

  const refresh = useCallback(async (signal?: AbortSignal) => {
    const id = ++requestId.current;
    try {
      const response = await apiFetch("/api/status", { signal });
      if (!response.ok) throw new Error(`Dashboard unavailable (HTTP ${response.status})`);
      const latest: Status = await response.json();
      if (!signal?.aborted && id === requestId.current) {
        setStatus(latest);
        setLoadError("");
      }
    } catch (error) {
      if (!signal?.aborted && id === requestId.current) setLoadError(errorMessage(error));
    }
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    let pending = false;
    async function poll() {
      if (pending) return;
      pending = true;
      await refresh(controller.signal);
      pending = false;
    }
    void poll();
    const interval = window.setInterval(poll, 2_500);
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [refresh]);

  return { status, loadError, refresh };
}

function SpotRetry({ at }: { at: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const tick = () => setNow(Date.now());
    tick();
    const interval = window.setInterval(tick, 250);
    return () => window.clearInterval(interval);
  }, [at]);
  const seconds = Math.ceil((at - now) / 1000);
  return <p className={"mt-1 tabular-nums " + muted}>
    {seconds > 0 ? `Next spot retry in ${seconds}s` : "Retrying spot placement…"}
  </p>;
}

const formatScore = new Intl.NumberFormat(undefined, { maximumFractionDigits: 3 }).format;

export function InferenceUrl({ gateway }: { gateway: string }) {
  const [copyState, setCopyState] = useState<"ready" | "copied" | "error">("ready");
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  async function copy() {
    window.clearTimeout(timer.current);
    try {
      await navigator.clipboard.writeText(gateway);
      setCopyState("copied");
      timer.current = window.setTimeout(() => setCopyState("ready"), 2_000);
    } catch {
      setCopyState("error");
    }
  }
  return <Card title="Inference URL" id="response-gateway" titleId="response-gateway-title">
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg bg-slate-50 px-3.5 py-3 ring-1 ring-inset ring-slate-200">
      <code className="min-w-0 select-all text-slate-900">{gateway}</code>
      <Button onClick={() => void copy()}>{copyState === "copied" ? "Copied" : "Copy URL"}</Button>
    </div>
    <p role="status" className={copyState === "error" ? "mt-2 text-sm text-rose-700" : "sr-only"}>
      {copyState === "error" ? "Could not copy the URL. Select it to copy manually." : copyState === "copied" ? "Inference URL copied." : ""}
    </p>
  </Card>;
}

export function Dashboard({ gateway, admin }: { gateway: string; admin: boolean }) {
  if (!admin) return <Page>
    <InferenceUrl gateway={gateway} />
    <DashboardCosts admin={false} />
  </Page>;
  return <AdminDashboard gateway={gateway} />;
}

function DashboardCosts({ admin }: { admin: boolean }) {
  const [days, setDays] = useState(7);
  const costs = useCosts(days);
  return <>
    <CostSummary data={costs} admin={admin} period={<CostPeriod days={days} choose={setDays} />} />
    <RecentRequests workerLinks={admin} turnCosts={costs.report?.turns} />
  </>;
}

function AdminDashboard({ gateway }: { gateway: string }) {
  const { status, loadError } = useStatus();
  if (!status) return <Page><InferenceUrl gateway={gateway} />
    {loadError ? <Notice tone="error">{loadError}</Notice> : <p className={muted}>Connecting to the gateway…</p>}
  </Page>;

  const { worker, current_worker: current } = status;
  const draining = status.paused && status.requests > 0;
  const placement = current?.offer ?? (["ready", "booting", "allocating"].includes(worker.state) ? worker.placement : null);
  const tone = worker.state === "ready" ? "success"
    : ["install_failed", "error"].includes(worker.state) ? "error"
    : ["unconfigured", "paused"].includes(worker.state) ? "warning"
    : worker.state === "idle" ? "neutral" : "active";
  const offers = worker.offers ?? [];
  const summary = <>
    <dl className="grid gap-3 sm:grid-cols-3">
      {[
        ["Current worker", current ? <a className={link} href={`/workers/${current.id}`}>
          {current.offer.gpu} <span className="font-mono text-xs">{current.id.slice(0, 8)}</span></a> : placement?.gpu ?? "—"],
        ["Region", placement?.region ?? "—"],
        ["Launch quote", placement ? formatPrice(placement.gpu_hour_microusd) + " / GPU hr" : "—"],
      ].map(([label, value], index) => <div key={index} className="min-w-0 rounded-lg bg-slate-50 px-3 py-2 ring-1 ring-inset ring-slate-200">
        <dt className="text-xs text-slate-600">{label}</dt>
        <dd className="mt-1 text-sm font-semibold tabular-nums text-slate-900">{value}</dd>
      </div>)}
    </dl>
    {(!status.artifact_ready || worker.state === "object_storage_setup_required") && <p className="mt-3 text-sm">
      <a className={link} href="/settings?tab=nebius">Open Nebius setup</a>
    </p>}
    {worker.detail && <p className={"mt-3 " + muted}>{worker.detail}</p>}
    {worker.retry_at_ms != null && <SpotRetry at={worker.retry_at_ms} />}
    {status.schedule.enabled && <p className={"mt-1 " + muted}>
      {status.paused ? "Warm schedule paused" : status.schedule_status.active ? "Warm window active" : "Outside warm hours"}
      {!status.paused && status.schedule_status.next_change_ms != null &&
        ` · ${status.schedule_status.active ? "Closes" : "Opens"} ${new Date(status.schedule_status.next_change_ms)
          .toLocaleString(undefined, { timeZone: status.schedule.timezone, weekday: "short", hour: "numeric", minute: "2-digit", timeZoneName: "short" })}`}
    </p>}
  </>;

  return <Page>
    <InferenceUrl gateway={gateway} />
    {loadError && <Notice tone="warning">{loadError} Showing the last available status.</Notice>}
    <Suspense fallback={<p className={muted}>Loading live overview…</p>}>
      <LiveOverview summary={summary} state={<Badge tone={draining ? "active" : tone}>
        {draining ? "Draining requests" : current?.state === "draining" ? "Worker draining" : labels[worker.state] ?? "Connecting"}
      </Badge>} />
    </Suspense>
    <DashboardCosts admin />
    <Card title="Offers" titleId="offers-title" action={worker.offers_updated_at ?
      <span className="text-xs text-slate-600">Updated {new Date(worker.offers_updated_at * 1000).toLocaleTimeString()}</span> : undefined}>
      {offers.length === 0 ? <p className={muted}>{worker.offers_updated_at ? "No spot quotes available." : "Waiting for spot offers."}</p> :
        <DataTable label="Spot offers" columns={["Provider", "GPU", "Region", "Preset", "GPU / hour", "Score", "Score / dollar", "Readiness", "Eligibility"]}>
          {offers.map(offer => <tr key={JSON.stringify(offer)}>
            <td>{offer.provider}</td>
            <td><span className="font-medium">{offer.gpu || offer.platform}</span>
              {offer.vram_gb_per_gpu != null && <span className="mt-0.5 block whitespace-nowrap text-xs text-slate-600">
                {offer.vram_gb_per_gpu} GB VRAM
              </span>}</td>
            <td className="whitespace-nowrap">{offer.region}</td>
            <td>{offer.preset ? <code title={offer.project ?? undefined}>{offer.preset}</code> : "—"}</td>
            <td className="whitespace-nowrap font-medium tabular-nums">{formatPrice(offer.gpu_hour_microusd)}</td>
            <td>{offer.exclusion ? "—" : formatScore(status.gpu_scores[offer.platform] ?? 1)}</td>
            <td>{offer.exclusion ? "—" : formatScore((status.gpu_scores[offer.platform] ?? 1) * 1_000_000 / offer.gpu_hour_microusd)}</td>
            <td className="whitespace-nowrap">{offer.readiness ?
              `${formatScore(offer.readiness.basis_points / 100)}% · ${offer.readiness.samples} launches` : "—"}</td>
            <td>{offer.exclusion ? <Badge tone="neutral">{exclusionLabels[offer.exclusion]}</Badge> : <Badge tone="success">Eligible</Badge>}</td>
          </tr>)}
        </DataTable>}
    </Card>
  </Page>;
}
