import { useEffect, useState } from "react";
import { Badge, Button, muted, Notice } from "./ui";

const phases = [
  ["prepare_bucket", "Prepare Object Storage", "Create or reuse the private bucket."],
  ["check_release", "Check for an existing release", "Read the manifest for the pinned model revision."],
  ["plan_vm", "Select the staging VM", "Choose a CPU preset, image, and network."],
  ["start_vm", "Provision the staging VM", "Submit the temporary CPU VM and disk to Nebius."],
  ["boot_vm", "Boot the staging VM", "Wait for the guest to request the Inferic worker binary."],
  ["connect_worker", "Connect the staging worker", "Wait for the worker to open its control connection."],
  ["prepare_workspace", "Prepare the worker workspace", "Create the local staging directory and initialize the storage client."],
  ["inspect_model", "Inspect the model snapshot", "Read the pinned Hugging Face revision and inventory its files."],
  ["download_model", "Download and verify model files", "Write model files to the temporary disk and check their digests as they finish."],
  ["upload_artifacts", "Copy model files to Object Storage", "Upload the weights, tokenizer, and configuration. Reuse matching files already in the bucket."],
  ["publish_manifest", "Publish the release manifest", "Write the verified file inventory for GPU workers."],
  ["verify_release", "Verify the release", "Read the manifest back from Object Storage."],
  ["release_vm", "Release the staging VM", "Delete the temporary VM and its boot disk."],
] as const;

type Step = typeof phases[number][0];

interface Transfer {
  bytes: number;
  total_bytes: number;
  files: number;
  total_files: number;
  verified_bytes?: number;
  reused_bytes?: number;
  reused_files?: number;
}

interface StagingPhase {
  step: Step;
  transfer: Transfer | null;
  started_at: number;
  finished_at: number | null;
  failed: boolean;
}

export interface StagingStatus {
  step: Step | "prepare_runtime" | "ready";
  transfer: Transfer | null;
  started_at: number;
  updated_at: number;
  failure: string | null;
  phases?: StagingPhase[];
  disk_gib?: number | null;
  cpu_preset?: string | null;
}

const size = (bytes: number) => bytes >= 2 ** 30
  ? `${(bytes / 2 ** 30).toFixed(2)} GiB`
  : `${(bytes / 2 ** 20).toFixed(1)} MiB`;

function duration(seconds: number) {
  const whole = Math.max(0, Math.floor(seconds));
  const minutes = Math.floor(whole / 60);
  return minutes ? `${minutes}m ${whole % 60}s` : `${whole}s`;
}

function ProgressBar({ label, fraction }: { label: string; fraction?: number }) {
  return <div role="progressbar" aria-label={label} aria-valuenow={fraction === undefined ? undefined : Math.floor(fraction * 100)}
    className="relative h-2.5 overflow-hidden rounded-full bg-slate-200">
    {fraction === undefined
      ? <div className="absolute inset-0 bg-blue-200 motion-safe:animate-pulse" />
      : <div className="h-full rounded-full bg-blue-600 motion-safe:transition-[width]" style={{ width: `${fraction * 100}%` }} />}
  </div>;
}

function TransferProgress({ transfer, upload, elapsed }: { transfer: Transfer; upload: boolean; elapsed: number | null }) {
  const fraction = Math.min(1, transfer.bytes / transfer.total_bytes);
  const reused = transfer.reused_bytes ?? 0;
  const verified = transfer.verified_bytes ?? 0;
  const moved = transfer.bytes - reused;
  const rate = elapsed && elapsed > 0 ? moved / elapsed : 0;
  return <div className="space-y-2.5">
    <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs tabular-nums">
      <span className="font-medium text-slate-800">{size(transfer.bytes)} of {size(transfer.total_bytes)} {upload ? "processed" : "downloaded"}</span>
      <span className="font-semibold text-blue-800">{Math.floor(fraction * 100)}%</span>
    </div>
    <ProgressBar label={upload ? "Model bytes processed" : "Model bytes downloaded"} fraction={fraction} />
    <dl className="flex flex-wrap gap-x-5 gap-y-1 text-xs text-slate-700 tabular-nums">
      <div><dt className="inline">Files verified </dt><dd className="inline font-medium">{transfer.files} / {transfer.total_files}</dd></div>
      {!upload && verified > 0 && <div><dt className="inline">Verified </dt><dd className="inline font-medium">{size(verified)}</dd></div>}
      {upload && <div><dt className="inline">Uploaded </dt><dd className="inline font-medium">{size(moved)}</dd></div>}
      {upload && Boolean(transfer.reused_files) && <div><dt className="inline">Reused </dt><dd className="inline font-medium">{size(reused)} · {transfer.reused_files} files</dd></div>}
      {rate > 0 && <div><dt className="inline">Average rate </dt><dd className="inline font-medium">{(rate / 2 ** 20).toFixed(1)} MiB/s</dd></div>}
    </dl>
  </div>;
}

function StagingFailure({ failure }: { failure: string }) {
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState(false);
  return <div className="space-y-2">
    <Notice tone="error"><p className="whitespace-pre-line">{failure}</p></Notice>
    {navigator.clipboard && <Button onClick={async () => {
      try {
        await navigator.clipboard.writeText(failure);
        setCopied(true);
        setError(false);
      } catch {
        setError(true);
      }
    }}>{copied ? "Copied" : "Copy error details"}</Button>}
    {error && <p className={muted} role="status">Could not copy the error details.</p>}
  </div>;
}

export function ArtifactStaging({ staging, busy, detail }: { staging: StagingStatus | null; busy: boolean; detail: string | null }) {
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    if (!busy) return;
    const timer = window.setInterval(() => setNow(Date.now() / 1000), 1000);
    return () => window.clearInterval(timer);
  }, [busy]);
  const ready = staging?.step === "ready";
  const failure = staging?.failure ?? (!busy ? detail : null);
  const history = staging?.phases;
  const completed = history?.filter(phase => phase.finished_at !== null && !phase.failed).length ?? 0;
  const current = phases.find(([step]) => step === staging?.step)?.[1];
  const totalElapsed = staging ? duration((busy ? Math.max(now, staging.updated_at) : staging.updated_at) - staging.started_at) : null;
  const rows = phases.filter(([step]) => step === "prepare_bucket" || history?.some(phase => phase.step === step));
  return <div className="space-y-4">
    <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50 p-4">
      <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
        <p className="font-medium text-slate-900" role="status">{ready ? "Worker setup complete"
          : failure && !busy ? "Object Storage setup stopped"
          : current ?? "Waiting for the gateway to prepare the bucket"}</p>
        {totalElapsed && <p className="text-xs text-slate-700 tabular-nums">{totalElapsed} elapsed</p>}
      </div>
      {staging?.disk_gib && <p className="text-xs text-slate-700">
        Temporary VM · {staging.cpu_preset && <>{staging.cpu_preset} · </>}{staging.disk_gib} GiB boot disk
      </p>}
      {history && rows.length > 0 && <div className="space-y-1.5">
        <div className="text-xs text-slate-700">{completed} of {rows.length} phases complete</div>
        <ProgressBar label="Setup phases complete" fraction={completed / rows.length} />
      </div>}
      {staging && <p className="text-xs text-slate-600 tabular-nums">Last update {new Date(staging.updated_at * 1000).toLocaleTimeString()}</p>}
    </div>
    {failure && <StagingFailure key={failure} failure={failure} />}
    {rows.length > 0 && <ol className="divide-y divide-slate-200 overflow-hidden rounded-xl border border-slate-200">
      {rows.map(([step, title, description]) => {
        const phase = history?.find(entry => entry.step === step);
        const current = step === staging?.step;
        const failed = phase?.failed ?? (current && Boolean(failure) && !busy);
        const done = Boolean(phase && phase.finished_at !== null && !failed);
        const running = current && !failed && !done;
        const skipped = !phase && history?.some(entry => phases.findIndex(([key]) => key === entry.step) > phases.findIndex(([key]) => key === step));
        const transfer = phase?.transfer ?? (current ? staging?.transfer : null);
        const elapsed = phase ? (phase.finished_at ?? Math.max(now, staging?.updated_at ?? 0)) - phase.started_at : null;
        return <li key={step} aria-current={running ? "step" : undefined}
          className={"space-y-2.5 px-4 py-3 text-sm " + (failed ? "bg-rose-50/60" : running ? "bg-blue-50/70" : "")}>
          <div className="flex flex-wrap items-baseline justify-between gap-2">
            <strong className="font-medium">{title}</strong>
            <div className="flex items-center gap-2.5">
              {elapsed !== null && <span className="text-xs text-slate-600 tabular-nums">{duration(elapsed)}</span>}
              <Badge tone={done ? "success" : failed ? "error" : running ? "active" : "neutral"}>
                {done ? "Done" : failed ? "Failed" : running ? "In progress" : skipped ? "Skipped" : failure ? "Pending" : "Waiting"}
              </Badge>
            </div>
          </div>
          {(running || failed) && <p className="text-xs text-slate-700">{description}</p>}
          {transfer && transfer.total_bytes > 0
            ? <TransferProgress transfer={transfer} upload={step === "upload_artifacts"} elapsed={elapsed} />
            : running && <ProgressBar label={title} />}
        </li>;
      })}
    </ol>}
  </div>;
}

