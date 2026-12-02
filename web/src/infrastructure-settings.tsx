import { useEffect, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { useStatus, type CapacitySettings, type HandoffSettings, type SpotPenaltySettings, type Status, type WarmSchedule } from "./dashboard";
import { NebiusSetup } from "./nebius";
import { SettingsForm } from "./settings-form";
import { Actions, Badge, Button, Card, Facts, Field, Input, link, muted, Notice } from "./ui";

const gpuNames: Record<string, string> = {
  "gpu-b200-sxm": "B200",
  "gpu-b200-sxm-a": "B200 (A)",
  "gpu-b300-sxm": "B300",
  "gpu-h100-sxm": "H100",
  "gpu-h200-sxm": "H200",
  "gpu-rtx6000": "RTX PRO 6000",
  "gpu-rtx6000-a": "RTX PRO 6000 (A)",
};
const fields = "grid gap-4 sm:grid-cols-2";
const weekdays = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
type Refresh = () => Promise<void>;

interface Placement {
  max_gpu_hour_cents: number;
  allowed_regions: string[];
}

function Loading({ error }: { error: string }) {
  return error ? <Notice tone="error">{error}</Notice> : <p className={muted}>Loading settings…</p>;
}

export function InferenceSettings() {
  const { status, loadError, refresh } = useStatus();
  if (!status) return <Loading error={loadError} />;
  const { inference_settings: settings, inference_limits: limits } = status;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    <SettingsForm id="context" title="Context and compaction" endpoint="/api/inference/settings"
      version={JSON.stringify(settings)} refresh={refresh}
      description={<>Leave a field blank to use its automatic value. To change the context window, drain and pause in <a className={link} href="/settings?tab=worker#worker-launches">Worker</a>, then allow launches after saving. Copy a new Codex command to use the saved values.</>}
      payload={values => ({
        context_window: values.get("context") === "" ? null : Number(values.get("context")),
        auto_compact_token_limit: values.get("compaction") === "" ? null : Number(values.get("compaction")),
      })}>
      <div className={fields}>
        <Field label="Context window (tokens)" hint={`Estimated ceiling: ${limits.max_context_window.toLocaleString()} tokens with the current KV cache budget.`}>
          <Input type="number" name="context" min={4096} max={limits.max_context_window} step={1}
            defaultValue={settings.context_window ?? ""} placeholder={String(limits.context_window)} />
        </Field>
        <Field label="Codex auto-compaction threshold (tokens)">
          <Input type="number" name="compaction" min={1} step={1}
            defaultValue={settings.auto_compact_token_limit ?? ""} placeholder={String(limits.auto_compact_token_limit)} />
        </Field>
      </div>
    </SettingsForm>
    <CapacityForm capacity={status.capacity} refresh={refresh} />
  </>;
}

export function WorkerSettings() {
  const { status, loadError, refresh } = useStatus();
  if (!status) return <Loading error={loadError} />;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    <WorkerLaunches status={status} refresh={refresh} />
    <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
      <SettingsForm id="idle-timeout" title="Idle timeout" endpoint="/api/worker/settings"
        version={String(status.idle_seconds)} refresh={refresh}
        description="How long a ready worker stays online without requests."
        payload={values => ({ idle_seconds: Number(values.get("idle")) })}>
        <Field label="Idle timeout (seconds)">
          <Input type="number" name="idle" min={30} max={3600} step={1} defaultValue={status.idle_seconds} required />
        </Field>
      </SettingsForm>
      <SettingsForm id="allocation-timeout" title="Allocation timeout" endpoint="/api/worker/allocation-timeout"
        version={String(status.allocation_timeout_seconds)} refresh={refresh}
        description="How long a spot GPU allocation can take."
        payload={values => ({ allocation_timeout_seconds: Number(values.get("allocation")) })}>
        <Field label="Allocation timeout (seconds)">
          <Input type="number" name="allocation" min={1} max={540} step={1} defaultValue={status.allocation_timeout_seconds} required />
        </Field>
      </SettingsForm>
    </div>
    <WarmScheduleForm schedule={status.schedule} refresh={refresh} />
    <HandoffForm settings={status.handoff} refresh={refresh} />
  </>;
}

function WorkerLaunches({ status, refresh }: { status: Status; refresh: Refresh }) {
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  async function changeLaunches(paused: boolean, restart = false) {
    setWorking(true);
    setError("");
    setMessage("");
    try {
      await post("/api/worker/pause", restart ? { paused, resume_on_restart: true } : { paused });
      await refresh();
      setMessage(paused ? "Pause requested." : "Worker launches allowed.");
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setWorking(false);
    }
  }

  return <Card id="worker-launches" title="Worker launches" titleId="worker-launches-title" titleAside={
    <Badge tone={status.paused ? "warning" : "neutral"}>{status.paused ? "Paused" : "Launches allowed"}</Badge>}>
    <div className="space-y-4">
      <p className={muted}>{status.paused ?
        "Allow launches to accept new inference requests again." :
        "Drain admitted requests before stopping the worker. Use Drain for restart to allow launches automatically after the gateway restarts."}</p>
      {!status.artifact_ready && <p className={muted}><a className={link} href="/settings?tab=nebius">Finish Nebius setup</a> to manage worker launches.</p>}
      {error && <Notice tone="error">{error}</Notice>}
      {message && <Notice tone="success">{message}</Notice>}
      <Actions>
        <Button variant={status.paused ? "primary" : "secondary"} disabled={working || !status.artifact_ready}
          onClick={() => void changeLaunches(!status.paused)}>
          {status.paused ? "Allow launches" : "Drain and pause"}
        </Button>
        {!status.paused && <Button disabled={working || !status.artifact_ready}
          onClick={() => void changeLaunches(true, true)}>Drain for restart</Button>}
        {working && <span className={muted} role="status">Updating launches…</span>}
      </Actions>
    </div>
  </Card>;
}

function HandoffForm({ settings, refresh }: { settings: HandoffSettings; refresh: Refresh }) {
  return <SettingsForm id="shutdown-handoff" title="Shutdown handoff" endpoint="/api/worker/handoff"
    version={JSON.stringify(settings)} refresh={refresh}
    description="Applies to newly launched workers. Drain and export can use up to 55 seconds combined."
    payload={values => ({
      drain_seconds: Number(values.get("drain_seconds")),
      export_seconds: Number(values.get("export_seconds")),
      upload_concurrency: Number(values.get("upload_concurrency")),
      staging_cache_gib: Number(values.get("staging_cache_gib")),
    })}>
    <div className={fields}>
      <Field label="Drain before export (seconds)">
        <Input name="drain_seconds" type="number" min={0} max={54} defaultValue={settings.drain_seconds} required />
      </Field>
      <Field label="GPU export window (seconds)">
        <Input name="export_seconds" type="number" min={1} max={55} defaultValue={settings.export_seconds} required />
      </Field>
      <Field label="Concurrent checkpoint uploads">
        <Input name="upload_concurrency" type="number" min={1} max={64} defaultValue={settings.upload_concurrency} required />
      </Field>
      <Field label="GPU checkpoint staging cache (GiB)">
        <Input name="staging_cache_gib" type="number" min={2} max={16} defaultValue={settings.staging_cache_gib} required />
      </Field>
    </div>
  </SettingsForm>;
}

function WarmScheduleForm({ schedule, refresh }: { schedule: WarmSchedule; refresh: Refresh }) {
  return <SettingsForm id="warm-schedule" title="Warm schedule" endpoint="/api/worker/schedule"
    version={JSON.stringify(schedule)} refresh={refresh}
    payload={values => ({
      enabled: values.has("enabled"),
      timezone: String(values.get("timezone")).trim(),
      weekdays: values.getAll("day").map(Number),
      start: String(values.get("start")),
      end: String(values.get("end")),
    })}>
    <label className="flex items-center gap-2 text-sm font-medium">
      <input className="size-4 accent-accent" type="checkbox" name="enabled" defaultChecked={schedule.enabled} />
      Keep one spot worker warm on a schedule
    </label>
    <div className="grid gap-4 sm:grid-cols-3">
      <Field label="Timezone"><Input name="timezone" defaultValue={schedule.timezone} required /></Field>
      <Field label="Start"><Input type="time" name="start" defaultValue={schedule.start} required /></Field>
      <Field label="End"><Input type="time" name="end" defaultValue={schedule.end} required /></Field>
    </div>
    <fieldset className="flex flex-wrap gap-2">
      <legend className="mb-2 text-sm font-medium">Days</legend>
      {weekdays.map((day, i) => <label className="flex items-center gap-2 rounded-lg border border-slate-200 px-2.5 py-1.5 text-sm" key={day}>
        <input className="accent-accent" type="checkbox" name="day" value={i + 1} defaultChecked={schedule.weekdays.includes(i + 1)} />{day}
      </label>)}
    </fieldset>
  </SettingsForm>;
}

function CapacityForm({ capacity, refresh }: { capacity: CapacitySettings; refresh: Refresh }) {
  return <SettingsForm id="request-capacity" title="Request capacity" endpoint="/api/worker/capacity"
    version={JSON.stringify(capacity)} refresh={refresh} payload={values => ({
      active_requests: Number(values.get("active_requests")),
      total_requests: Number(values.get("total_requests")),
      worker: {
        max_num_seqs: Number(values.get("max_num_seqs")),
        max_num_batched_tokens: Number(values.get("max_num_batched_tokens")),
        kv_cache_gib: Number(values.get("kv_cache_gib")),
      },
    })}>
    <fieldset className="space-y-3">
      <legend className="text-sm font-semibold">Gateway admission</legend>
      <p className={muted}>Takes effect when saved. Total admitted requests includes active and queued requests.</p>
      <div className={fields}>
        <Field label="Active requests">
          <Input name="active_requests" type="number" min={1} max={512} defaultValue={capacity.active_requests} required />
        </Field>
        <Field label="Total admitted requests">
          <Input name="total_requests" type="number" min={1} max={1024} defaultValue={capacity.total_requests} required />
        </Field>
      </div>
    </fieldset>
    <fieldset className="space-y-3">
      <legend className="text-sm font-semibold">Worker engine</legend>
      <p className={muted}>Takes effect on the next launch. If the KV cache change alters the context window, <a className={link} href="/settings?tab=worker#worker-launches">drain and pause the worker</a> before saving.</p>
      <div className={fields}>
        <Field label="Worker sequence slots">
          <Input name="max_num_seqs" type="number" min={1} max={512} defaultValue={capacity.worker.max_num_seqs} required />
        </Field>
        <Field label="Tokens per worker batch">
          <Input name="max_num_batched_tokens" type="number" min={1024} max={65536} defaultValue={capacity.worker.max_num_batched_tokens} required />
        </Field>
        <Field label="Worker KV cache (GiB)" hint="Use 0 to size the cache for the GPU.">
          <Input name="kv_cache_gib" type="number" min={0} max={512} defaultValue={capacity.worker.kv_cache_gib} required />
        </Field>
      </div>
    </fieldset>
  </SettingsForm>;
}

export function GpuPlacementSettings() {
  const { status, loadError, refresh } = useStatus();
  if (!status) return <Loading error={loadError} />;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    <PlacementSettings key={String(status.configured)} configured={status.configured} />
    <SettingsForm id="gpu-scores" title="GPU performance scores" endpoint="/api/worker/gpu-scores"
      version={JSON.stringify(status.gpu_scores)} refresh={refresh}
      description="Inferic tries the highest score per dollar first. Equal value favors the higher score. Every GPU starts at 1."
      payload={values => ({
        scores: Object.fromEntries([...values].map(([platform, score]) => [platform, Number(score)])),
      })}>
      <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
        {Object.entries(status.gpu_scores).map(([platform, score]) =>
          <Field key={platform} label={gpuNames[platform] ?? platform}>
            <Input type="number" name={platform} min="0.001" max="1000000" step="0.001" defaultValue={score} required />
          </Field>)}
      </div>
    </SettingsForm>
    <SpotPenaltyForm settings={status.spot_penalty} refresh={refresh} />
  </>;
}

function PlacementSettings({ configured }: { configured: boolean }) {
  const [settings, setSettings] = useState<Placement | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!configured) return;
    const controller = new AbortController();
    void (async () => {
      try {
        const response = await apiFetch("/api/worker/placement", { signal: controller.signal });
        if (!response.ok) throw new Error("Could not load placement settings.");
        const settings = await response.json() as Placement | null;
        if (!controller.signal.aborted) setSettings(settings);
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      }
    })();
    return () => controller.abort();
  }, [configured]);

  if (!configured || !settings) return <Card id="spot-placement" title="Spot placement" titleId="spot-placement-title">
    {!configured ? <p className={muted}><a className={link} href="/settings?tab=nebius">Connect Nebius</a> to set placement limits.</p>
      : <Loading error={error} />}
  </Card>;

  return <SettingsForm id="spot-placement" title="Spot placement" endpoint="/api/worker/placement"
    description="Only offers within these limits are eligible for new launches."
    payload={values => ({
      max_gpu_hour_cents: Math.round(Number(values.get("price")) * 100),
      allowed_regions: String(values.get("regions")).split(/[\s,]+/).filter(Boolean),
    })}>
    <div className={fields}>
      <Field label="Maximum price (USD per GPU-hour)">
        <Input required type="number" name="price" min="0.01" max="42949672.95" step="0.01"
          defaultValue={(settings.max_gpu_hour_cents / 100).toFixed(2)} />
      </Field>
      <Field label="Allowed regions" hint="Separate region codes with commas. Use eu-* to match region codes beginning with eu-. Leave blank to allow all regions.">
        <Input name="regions" defaultValue={settings.allowed_regions.join(", ")} />
      </Field>
    </div>
  </SettingsForm>;
}

function SpotPenaltyForm({ settings, refresh }: { settings: SpotPenaltySettings; refresh: Refresh }) {
  return <SettingsForm id="offer-penalties" title="Spot offer penalties" endpoint="/api/worker/spot-penalty"
    version={JSON.stringify(settings)} refresh={refresh}
    description="Each failed or preempted worker lowers its offer’s base score. Penalties add up and expire individually."
    payload={values => ({ percent: Number(values.get("percent")), hours: Number(values.get("hours")) })}>
    <div className={fields}>
      <Field label="Penalty per worker (%)" hint="Use 0 to disable the penalty.">
        <Input name="percent" type="number" min="0" max="100" step="1" defaultValue={settings.percent} required />
      </Field>
      <Field label="Penalty duration (hours)">
        <Input name="hours" type="number" min="1" step="1" defaultValue={settings.hours} required />
      </Field>
    </div>
  </SettingsForm>;
}

export function NebiusSettings() {
  const { status, loadError, refresh } = useStatus();
  if (!status) return <Loading error={loadError} />;
  const { worker } = status;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    {(!status.artifact_ready || worker.staging) && <NebiusSetup
      busy={status.installing} configured={status.configured} bucketProject={status.bucket_project}
      artifactReady={status.artifact_ready} staging={worker.staging} detail={worker.detail}
      storageSetupRequired={worker.state === "object_storage_setup_required"}
      gateway={status.gateway} refresh={refresh}
    />}
    {status.artifact_ready && !worker.staging && <Card title="Cloud connection" titleId="cloud-connection-title"
      titleAside={<Badge tone="success">Ready</Badge>}>
      <Facts rows={[
        ["Nebius", "Connected"],
        ["Object Storage", status.bucket_project ? <code>{status.bucket_project}</code> : "Ready"],
      ]} />
    </Card>}
  </>;
}
