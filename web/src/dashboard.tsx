import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { apiFetch, errorMessage, post } from "./api";
import { codexCommand, type InferenceLimits } from "./codex-command";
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
  penalty_percent: number;
  vram_gb_per_gpu: number | null;
  exclusion?: keyof typeof exclusionLabels | null;
}

const exclusionLabels = {
  unsupported_platform: ["Unsupported", "Unsupported GPU platform"],
  region_excluded: ["Region blocked", "Region outside the allowlist"],
  above_hourly_cap: ["Over cap", "Spot price is above the hourly cap"],
  no_project: ["No project", "No enabled project in this region"],
  no_eligible_placement: ["No placement", "No eligible single-GPU preset or usable subnet"],
  no_compatible_image: ["No image", "No compatible AMD64 CUDA 13 image found"],
  image_check_unavailable: ["Image check failed", "Nebius could not confirm a compatible image"],
} as const;

const offerNames: Record<string, string> = {
  "gpu-b200-sxm": "B200 NVLink",
  "gpu-b200-sxm-a": "B200 NVLink",
  "gpu-b300-sxm": "B300",
  "gpu-h100-sxm": "H100",
  "gpu-h200-sxm": "H200",
  "gpu-rtx6000": "RTX PRO 6000",
  "gpu-rtx6000-a": "RTX PRO 6000",
};

function OfferNote({ label, children }: { label: string; children: React.ReactNode }) {
  const [position, setPosition] = useState<{ left: number; top: number }>();
  useEffect(() => {
    if (!position) return;
    const dismiss = () => setPosition(undefined);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    return () => {
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [position]);
  return <span tabIndex={0} title={label} className="inline-block rounded-sm focus-visible:outline-2 focus-visible:outline-accent"
    onFocus={event => {
      const rect = event.currentTarget.getBoundingClientRect();
      setPosition({ left: Math.max(8, Math.min(rect.right, window.innerWidth - 8)), top: rect.top });
    }} onBlur={() => setPosition(undefined)} onKeyDown={event => {
      if (event.key === "Escape") setPosition(undefined);
    }}>
    {children}<span className="sr-only"> · {label}</span>
    {position && createPortal(<span aria-hidden="true"
      className="pointer-events-none fixed z-50 max-w-56 -translate-x-full -translate-y-full rounded bg-slate-950 px-2 py-1 text-xs text-white shadow-sm"
      style={position}>{label}</span>, document.body)}
  </span>;
}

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

export interface SpotPenaltySettings {
  percent: number;
  hours: number;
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
  allocation_timeout_seconds: number;
  inference_settings: { context_window: number | null; auto_compact_token_limit: number | null };
  inference_limits: InferenceLimits;
  capacity: CapacitySettings;
  gpu_scores: Record<string, number>;
  spot_penalty: SpotPenaltySettings;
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

const copyTextStyle = "min-w-0 font-mono text-xs leading-5 text-slate-900";

function CopyBox({ label, copied, busy, onCopy, children }: {
  label: string;
  copied?: boolean;
  busy?: boolean;
  onCopy: () => void;
  children: ReactNode;
}) {
  return <div className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-2 rounded-lg bg-slate-50 p-2 ring-1 ring-inset ring-slate-200 sm:gap-3 sm:px-3">
    {children}
    <Button compact className="w-16" aria-label={label} aria-busy={busy} disabled={busy} onClick={onCopy}>
      {copied ? "Copied" : "Copy"}
    </Button>
  </div>;
}

function CodexQuickStart({ gateway }: { gateway: string }) {
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [manual, setManual] = useState("");
  const manualInput = useRef<HTMLTextAreaElement>(null);
  const preview = ["INFERIC_API_KEY=<key> \\", "  codex -m inferic …"].join("\n");

  useEffect(() => {
    if (manual) {
      manualInput.current?.focus();
      manualInput.current?.select();
    }
  }, [manual]);

  async function copy() {
    setWorking(true);
    setError("");
    setMessage("");
    const command = manual ? Promise.resolve(manual) : post("/api/keys/codex", {}).then(async response => {
      const { key, inference } = await response.json();
      if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
      if (!Number.isSafeInteger(inference?.context_window)
        || !Number.isSafeInteger(inference?.auto_compact_token_limit)) {
        throw new Error("The gateway returned invalid inference settings.");
      }
      return codexCommand(gateway, key, inference);
    });
    try {
      if (navigator.clipboard?.write && typeof ClipboardItem !== "undefined") {
        // Keep the clipboard write in the click gesture while the gateway generates the key.
        const text = command.then(value => new Blob([value], { type: "text/plain" }));
        void text.catch(() => {});
        await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      } else {
        const value = await command;
        await navigator.clipboard.writeText(value);
      }
      setManual("");
      setMessage("Codex command copied.");
    } catch {
      try {
        setManual(await command);
        setError("Automatic copy failed. Copy the selected command manually.");
      } catch (problem) {
        setError(errorMessage(problem));
      }
    } finally {
      setWorking(false);
    }
  }

  return <div className="space-y-2">
    <CopyBox label="Copy Codex command" copied={!!message} busy={working} onCopy={() => void copy()}>
      {manual ? <textarea ref={manualInput} aria-label="Codex command" readOnly value={manual}
        rows={manual.split("\n").length} wrap="off"
        onFocus={event => event.currentTarget.select()} spellCheck={false} autoComplete="off"
        className={copyTextStyle + " w-full resize-none overflow-x-auto rounded-sm bg-transparent"} />
        : <pre aria-label="Codex command preview"
          className={copyTextStyle + " whitespace-pre-wrap py-1.5 [overflow-wrap:anywhere]"}>{preview}</pre>}
    </CopyBox>
    {manual && <Button compact variant="plain" onClick={() => { setManual(""); setError(""); }}>Hide command</Button>}
    <p className="text-xs text-slate-600">Copy generates a key for the full command. It expires after 30 days or 24 hours of inactivity.</p>
    <p role="status" className={error ? "text-sm text-rose-700" : "sr-only"}>{error || message}</p>
  </div>;
}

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
  return <Card id="response-gateway" compact>
    <div className="space-y-2">
      <CopyBox label="Copy inference URL" copied={copyState === "copied"} onCopy={() => void copy()}>
        <code className={copyTextStyle + " select-all py-1.5 [overflow-wrap:anywhere]"}>{gateway}</code>
      </CopyBox>
      <p role="status" className={copyState === "error" ? "text-sm text-rose-700" : "sr-only"}>
        {copyState === "error" ? "Could not copy the URL. Select it to copy manually." : copyState === "copied" ? "Inference URL copied." : ""}
      </p>
      <CodexQuickStart gateway={gateway} />
    </div>
  </Card>;
}

export function Dashboard({ gateway, admin, hideIneligible, setHideIneligible }: {
  gateway: string; admin: boolean; hideIneligible: boolean; setHideIneligible: (hidden: boolean) => void;
}) {
  if (!admin) return <Page>
    <InferenceUrl gateway={gateway} />
    <DashboardCosts admin={false} />
  </Page>;
  return <AdminDashboard gateway={gateway} hideIneligible={hideIneligible} setHideIneligible={setHideIneligible} />;
}

function DashboardCosts({ admin }: { admin: boolean }) {
  const [days, setDays] = useState(7);
  const costs = useCosts(days);
  return <>
    <CostSummary data={costs} admin={admin} period={<CostPeriod days={days} choose={setDays} />} />
    <RecentRequests turnCosts={costs.report?.turns} />
  </>;
}

function AdminDashboard({ gateway, hideIneligible, setHideIneligible }: {
  gateway: string; hideIneligible: boolean; setHideIneligible: (hidden: boolean) => void;
}) {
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
  const visibleOffers = hideIneligible ? offers.filter(offer => !offer.exclusion) : offers;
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
    {status.paused && <p className="mt-3 text-sm">
      <a className={link} href="/settings?tab=worker">Manage the pause in Worker settings</a>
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
    <Card title="Offers" titleId="offers-title" action={<div className="flex items-center gap-1 sm:gap-3">
      {worker.offers_updated_at && <time
        className="whitespace-nowrap text-xs tabular-nums text-slate-600"
        dateTime={new Date(worker.offers_updated_at * 1000).toISOString()}
        title={new Date(worker.offers_updated_at * 1000).toLocaleString()}>
        Updated {new Date(worker.offers_updated_at * 1000).toLocaleTimeString(undefined, {
          hour: "2-digit", minute: "2-digit", hourCycle: "h23",
        })}
      </time>}
      <Button compact aria-pressed={hideIneligible} onClick={() => setHideIneligible(!hideIneligible)}>
        {hideIneligible ? "Show ineligible" : "Hide ineligible"}
      </Button>
    </div>}>
      {visibleOffers.length === 0 ? <p className={muted}>{offers.length ? "No eligible offers." :
        worker.offers_updated_at ? "No spot quotes available." : "Waiting for spot offers."}</p> :
        <DataTable label="Spot offers" columns={["Order", "Provider", "GPU", "Region", "Preset", "GPU / hour", "Score", "Score / $", "Eligibility"]} compact>
          {visibleOffers.map((offer, index) => {
            const name = offerNames[offer.platform] ?? (offer.gpu || offer.platform).replace(/^Preemptible\s+/i, "").replace(/^NVIDIA®?\s+/i, "");
            const eligibility = offer.exclusion && exclusionLabels[offer.exclusion];
            const score = (status.gpu_scores[offer.platform] ?? 1) * (100 - offer.penalty_percent) / 100;
            return <tr key={[offer.provider, offer.region, offer.project, offer.platform, offer.preset].join("/")}>
              <td className="text-slate-600">{offer.exclusion ? "—" : index + 1}</td>
              <td>{offer.provider}</td>
              <td className="whitespace-nowrap"><span className="font-medium" title={offer.gpu || offer.platform}>{name}</span>
                {offer.vram_gb_per_gpu != null && <span className="block text-xs text-slate-600">{offer.vram_gb_per_gpu} GB</span>}
              </td>
              <td className="whitespace-nowrap">{offer.region}</td>
              <td>{offer.preset ? <code className="block max-w-36 truncate" title={[offer.preset, offer.project].filter(Boolean).join(" · ")}>{offer.preset}</code> : "—"}</td>
              <td className="whitespace-nowrap font-medium">{formatPrice(offer.gpu_hour_microusd)}</td>
              <td>{offer.exclusion ? "—" : formatScore(score)}</td>
              <td>{offer.exclusion ? "—" : formatScore(score * 1_000_000 / offer.gpu_hour_microusd)}</td>
              <td className="whitespace-nowrap">{eligibility ? <OfferNote label={eligibility[1]}><Badge tone="neutral">{eligibility[0]}</Badge></OfferNote> :
                <Badge tone="success">Eligible</Badge>}</td>
            </tr>;
          })}
        </DataTable>}
    </Card>
  </Page>;
}
