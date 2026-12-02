import { useEffect, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { useStatus, type CapacitySettings, type HandoffSettings, type SpotPenaltySettings, type WarmSchedule } from "./dashboard";
import { CostRates } from "./costs";
import { NebiusSetup } from "./nebius";
import { Actions, Button, Card, Field, Input, link, muted, Notice } from "./ui";

const gpuNames: Record<string, string> = {
  "gpu-b200-sxm": "B200",
  "gpu-b200-sxm-a": "B200 (A)",
  "gpu-b300-sxm": "B300",
  "gpu-h100-sxm": "H100",
  "gpu-h200-sxm": "H200",
  "gpu-rtx6000": "RTX PRO 6000",
  "gpu-rtx6000-a": "RTX PRO 6000 (A)",
};
interface Placement {
  max_gpu_hour_cents: number;
  allowed_regions: string[];
}

export function InferenceSettings() {
  const { status, loadError, refresh } = useStatus();
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState(false);

  if (!status) return loadError ? <Notice tone="error">{loadError}</Notice> : <p className={muted}>Loading inference settings…</p>;
  const { inference_settings: settings, inference_limits: limits } = status;
  return <Card title="Context and compaction">
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    {error && <Notice tone="error">{error}</Notice>}
    {saved && <Notice tone="success">Inference settings updated.</Notice>}
    <p className={muted}>Leave a field blank to use its automatic value. To change the context window, drain and pause in <a className={link} href="/settings?tab=worker">Worker settings</a>, then allow launches after saving. Copy a new Codex command to use the saved values.</p>
    <form className="mt-4 space-y-3" key={JSON.stringify(settings)} onSubmit={async event => {
      event.preventDefault();
      const values = new FormData(event.currentTarget);
      const tokens = (name: string) => {
        const value = values.get(name);
        return value === "" ? null : Number(value);
      };
      setWorking(true);
      setError("");
      setSaved(false);
      try {
        await post("/api/inference/settings", {
          context_window: tokens("context"),
          auto_compact_token_limit: tokens("compaction"),
        });
        await refresh();
        setSaved(true);
      } catch (problem) {
        setError(errorMessage(problem));
      } finally {
        setWorking(false);
      }
    }}>
      <label className="grid gap-1 text-sm text-slate-700">
        Context window (tokens)
        <Input type="number" name="context" min={4096} max={limits.max_context_window} step={1}
          defaultValue={settings.context_window ?? ""} placeholder={String(limits.context_window)} />
        <span className={muted}>Estimated ceiling with this KV cache budget is {limits.max_context_window.toLocaleString()} tokens.</span>
      </label>
      <label className="grid gap-1 text-sm text-slate-700">
        Codex auto-compaction threshold (tokens)
        <Input type="number" name="compaction" min={1} step={1}
          defaultValue={settings.auto_compact_token_limit ?? ""} placeholder={String(limits.auto_compact_token_limit)} />
      </label>
      <Button type="submit" disabled={working}>Save inference settings</Button>
    </form>
  </Card>;
}

export function WorkerSettings() {
  const { status, loadError, refresh } = useStatus();
  const [actionError, setActionError] = useState("");
  const [saved, setSaved] = useState("");
  const [working, setWorking] = useState(false);

  async function act(path: string, payload: object) {
    setWorking(true);
    setActionError("");
    setSaved("");
    try {
      await post(path, payload);
      await refresh();
      setSaved("Worker settings updated.");
    } catch (error) {
      setActionError(errorMessage(error));
    } finally {
      setWorking(false);
    }
  }

  if (!status) return loadError ? <Notice tone="error">{loadError}</Notice> : <p className={muted}>Loading worker settings…</p>;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    {actionError && <Notice tone="error">{actionError}</Notice>}
    {saved && <Notice tone="success">{saved}</Notice>}
    <Card title="Worker operation">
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
          <form className="flex flex-wrap items-center gap-2" onSubmit={event => {
            event.preventDefault();
            const values = new FormData(event.currentTarget);
            void act("/api/worker/allocation-timeout", { allocation_timeout_seconds: Number(values.get("allocation")) });
          }}>
            <label className="flex items-center gap-2 text-sm text-slate-700">Allocation timeout
              <Input key={status.allocation_timeout_seconds} className="w-18 tabular-nums" type="number" name="allocation"
                min="1" max="540" step="1" defaultValue={status.allocation_timeout_seconds} required />
              <span>s</span>
            </label>
            <Button type="submit" disabled={working}>Save allocation timeout</Button>
          </form>
          <Button disabled={working || !status.artifact_ready} onClick={() => void act("/api/worker/pause", { paused: !status.paused })}>
            {status.paused ? "Allow launches" : "Drain and pause"}
          </Button>
          {!status.paused && <Button disabled={working || !status.artifact_ready}
            onClick={() => void act("/api/worker/pause", { paused: true, resume_on_restart: true })}>
            Drain for restart
          </Button>}
      </Actions>
      <form className="mt-4 space-y-3 border-t border-slate-100 pt-4"
        key={JSON.stringify(status.gpu_scores)}
        onSubmit={event => {
          event.preventDefault();
          const values = new FormData(event.currentTarget);
          const scores = Object.fromEntries([...values].map(([platform, score]) => [platform, Number(score)]));
          void act("/api/worker/gpu-scores", { scores });
        }}>
        <h3 className="text-sm font-semibold text-slate-900">GPU performance scores</h3>
        <p className={muted}>The Gateway tries the highest score per dollar first. Equal value favors the higher score. Every GPU starts at 1.</p>
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
          {Object.entries(status.gpu_scores).map(([platform, score]) =>
            <label className="grid gap-1 text-sm text-slate-700" key={platform}>
              {gpuNames[platform] ?? platform}
              <Input type="number" name={platform} min="0.001" max="1000000" step="0.001"
                defaultValue={score} required />
            </label>
          )}
        </div>
        <Button type="submit" disabled={working}>Save GPU scores</Button>
      </form>
    </Card>
    <HandoffForm settings={status.handoff} working={working} save={settings => void act("/api/worker/handoff", settings)} />
    <WarmScheduleForm schedule={status.schedule} working={working} save={settings => void act("/api/worker/schedule", settings)} />
    <CapacityForm capacity={status.capacity} working={working} save={settings => void act("/api/worker/capacity", settings)} />
    <PlacementSettings configured={status.configured} />
    <SpotPenaltyForm settings={status.spot_penalty} working={working} save={settings => void act("/api/worker/spot-penalty", settings)} />
    <CostRates />
  </>;
}

function HandoffForm({ settings, working, save }: {
  settings: HandoffSettings;
  working: boolean;
  save: (settings: HandoffSettings) => void;
}) {
  return <Card title="Shutdown handoff">
    <form className="space-y-4" key={JSON.stringify(settings)} onSubmit={event => {
      event.preventDefault();
      const fields = new FormData(event.currentTarget);
      save({
        drain_seconds: Number(fields.get("drain_seconds")),
        export_seconds: Number(fields.get("export_seconds")),
        upload_concurrency: Number(fields.get("upload_concurrency")),
        staging_cache_gib: Number(fields.get("staging_cache_gib")),
      });
    }}>
      <p className={muted}>Applies to newly launched workers. Drain and export can use up to 55 seconds combined.</p>
      <div className="grid gap-3 sm:grid-cols-2">
        <label className="grid gap-1 text-sm text-slate-700">Drain before export (seconds)
          <Input name="drain_seconds" type="number" min={0} max={54} defaultValue={settings.drain_seconds} required />
        </label>
        <label className="grid gap-1 text-sm text-slate-700">GPU export window (seconds)
          <Input name="export_seconds" type="number" min={1} max={55} defaultValue={settings.export_seconds} required />
        </label>
        <label className="grid gap-1 text-sm text-slate-700">Concurrent checkpoint uploads
          <Input name="upload_concurrency" type="number" min={1} max={64} defaultValue={settings.upload_concurrency} required />
        </label>
        <label className="grid gap-1 text-sm text-slate-700">GPU checkpoint staging cache (GiB)
          <Input name="staging_cache_gib" type="number" min={2} max={16} defaultValue={settings.staging_cache_gib} required />
        </label>
      </div>
      <Button type="submit" disabled={working}>Save handoff settings</Button>
    </form>
  </Card>;
}

function SpotPenaltyForm({ settings, working, save }: {
  settings: SpotPenaltySettings;
  working: boolean;
  save: (settings: SpotPenaltySettings) => void;
}) {
  return <Card title="Spot offer penalties">
    <form className="space-y-4" key={JSON.stringify(settings)} onSubmit={event => {
      event.preventDefault();
      const fields = new FormData(event.currentTarget);
      save({ percent: Number(fields.get("percent")), hours: Number(fields.get("hours")) });
    }}>
      <p className={muted}>Each failed or preempted worker lowers its offer’s base score by this percentage. Penalties add up and expire individually.</p>
      <div className="grid gap-4 sm:grid-cols-2">
        <Field label="Penalty per worker (%)" hint="Use 0 to disable the penalty.">
          <Input name="percent" type="number" min="0" max="100" step="1" defaultValue={settings.percent} required />
        </Field>
        <Field label="Penalty duration (hours)">
          <Input name="hours" type="number" min="1" step="1" defaultValue={settings.hours} required />
        </Field>
      </div>
      <Button type="submit" disabled={working}>Save spot penalty</Button>
    </form>
  </Card>;
}

function WarmScheduleForm({ schedule, working, save }: {
  schedule: WarmSchedule;
  working: boolean;
  save: (schedule: WarmSchedule) => void;
}) {
  const weekdays = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
  return <Card title="Warm schedule">
    <form className="space-y-4" key={JSON.stringify(schedule)} onSubmit={event => {
      event.preventDefault();
      const values = new FormData(event.currentTarget);
      save({
        enabled: values.has("enabled"),
        timezone: String(values.get("timezone")).trim(),
        weekdays: values.getAll("day").map(Number),
        start: String(values.get("start")),
        end: String(values.get("end")),
      });
    }}>
      <label className="flex items-center gap-2 text-sm"><input type="checkbox" name="enabled"
        defaultChecked={schedule.enabled} /> Keep one spot worker warm on a schedule</label>
      <div className="grid gap-3 sm:grid-cols-3">
        <Field label="Timezone"><Input name="timezone" defaultValue={schedule.timezone} required /></Field>
        <Field label="Start"><Input type="time" name="start" defaultValue={schedule.start} required /></Field>
        <Field label="End"><Input type="time" name="end" defaultValue={schedule.end} required /></Field>
      </div>
      <fieldset className="flex flex-wrap gap-3">
        <legend className="mb-1 text-sm font-medium">Days</legend>
        {weekdays.map((day, i) => <label className="flex items-center gap-1.5 text-sm" key={day}>
          <input type="checkbox" name="day" value={i + 1} defaultChecked={schedule.weekdays.includes(i + 1)} />{day}
        </label>)}
      </fieldset>
      <Button type="submit" disabled={working}>Save warm schedule</Button>
    </form>
  </Card>;
}

function CapacityForm({ capacity, working, save }: {
  capacity: CapacitySettings;
  working: boolean;
  save: (settings: CapacitySettings) => void;
}) {
  const limits = [
    { label: "Active requests", name: "active_requests", value: capacity.active_requests, min: 1, max: 512 },
    { label: "Total admitted requests", name: "total_requests", value: capacity.total_requests, min: 1, max: 1024 },
    { label: "Worker sequence slots", name: "max_num_seqs", value: capacity.worker.max_num_seqs, min: 1, max: 512 },
    { label: "Tokens per worker batch", name: "max_num_batched_tokens", value: capacity.worker.max_num_batched_tokens, min: 1024, max: 65536 },
    { label: "Worker KV cache (GiB)", name: "kv_cache_gib", value: capacity.worker.kv_cache_gib, min: 0, max: 512 },
  ];
  return <Card title="Request capacity">
    <p className={muted}>The admission limit includes active and queued requests. Gateway limits update when saved. Worker limits apply on the next launch.</p>
    <form key={JSON.stringify(capacity)} className="mt-4 space-y-4" onSubmit={event => {
      event.preventDefault();
      const values = new FormData(event.currentTarget);
      const number = (name: string) => Number(values.get(name));
      save({
        active_requests: number("active_requests"),
        total_requests: number("total_requests"),
        worker: {
          max_num_seqs: number("max_num_seqs"),
          max_num_batched_tokens: number("max_num_batched_tokens"),
          kv_cache_gib: number("kv_cache_gib"),
        },
      });
    }}>
      <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
        {limits.map(({ label, name, value, min, max }) => <Field key={name} label={label}
          hint={name === "kv_cache_gib" ? "Use 0 to size the cache for the GPU." : undefined}>
          <Input name={name} type="number" defaultValue={value} min={min} max={max} step="1" required />
        </Field>)}
      </div>
      <Button type="submit" disabled={working}>Save capacity limits</Button>
    </form>
  </Card>;
}

function PlacementSettings({ configured }: { configured: boolean }) {
  const [settings, setSettings] = useState<Placement | null>(null);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);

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

  return <Card title="Spot placement">
    {error && <Notice tone="error">{error}</Notice>}
    {saved && <Notice tone="success">Placement limits saved for new launches.</Notice>}
    {!configured ? <p className={muted}><a className={link} href="/settings?tab=nebius">Connect Nebius</a> to set placement limits.</p>
      : settings ? <form className="mt-3 space-y-4" onSubmit={async event => {
        event.preventDefault();
        const fields = new FormData(event.currentTarget);
        const regions = String(fields.get("regions")).split(/[\s,]+/).filter(Boolean);
        setBusy(true);
        setSaved(false);
        setError("");
        try {
          await post("/api/worker/placement", {
            max_gpu_hour_cents: Math.round(Number(fields.get("price")) * 100),
            allowed_regions: regions,
          });
          setSaved(true);
        } catch (error) {
          setError(errorMessage(error));
        } finally {
          setBusy(false);
        }
      }}>
        <div className="grid gap-4 sm:grid-cols-2">
          <Field label="Maximum price (USD per GPU hour)">
            <Input required type="number" name="price" min="0.01" max="42949672.95" step="0.01"
              defaultValue={(settings.max_gpu_hour_cents / 100).toFixed(2)} />
          </Field>
          <Field label="Allowed regions" hint="Separate region codes with commas. Use eu-* to match region codes beginning with eu-. Leave blank to allow all regions.">
            <Input name="regions" defaultValue={settings.allowed_regions.join(", ")} />
          </Field>
        </div>
        <Button type="submit" disabled={busy}>Save placement limits</Button>
      </form> : !error && <p className={muted}>Loading placement limits…</p>}
  </Card>;
}

export function NebiusSettings() {
  const { status, loadError, refresh } = useStatus();
  if (!status) return loadError ? <Notice tone="error">{loadError}</Notice> : <p className={muted}>Loading Nebius settings…</p>;
  const { worker } = status;
  return <>
    {loadError && <Notice tone="warning">{loadError}</Notice>}
    {(!status.artifact_ready || worker.staging) && <NebiusSetup
      busy={status.installing} configured={status.configured} bucketProject={status.bucket_project}
      artifactReady={status.artifact_ready} staging={worker.staging} detail={worker.detail}
      storageSetupRequired={worker.state === "object_storage_setup_required"}
      gateway={status.gateway} refresh={refresh}
    />}
    {status.artifact_ready && !worker.staging && <Notice tone="success">Nebius and Object Storage are ready.</Notice>}
  </>;
}
