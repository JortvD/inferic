import { useEffect, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { useStatus } from "./dashboard";
import { NebiusSetup } from "./nebius";
import { Actions, Button, Card, Field, Input, link, muted, Notice } from "./ui";

const gpuNames: Record<string, string> = {
  "gpu-b200-sxm": "B200",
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
          <Button disabled={working || !status.artifact_ready} onClick={() => void act("/api/worker/pause", { paused: !status.paused })}>
            {status.paused ? "Allow launches" : "Drain and pause"}
          </Button>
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
        <p className={muted}>New workers favor the highest score per dollar among eligible offers. Equal value favors the higher score. Every GPU starts at 1.</p>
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
    <PlacementSettings configured={status.configured} />
  </>;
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
