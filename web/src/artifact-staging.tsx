import { useState } from "react";
import { Badge, Button, muted, Notice } from "./ui";

const phases = [
  ["prepare_bucket", "Prepare Object Storage", "Create or reuse the private bucket and check for a staged release."],
  ["start_vm", "Start the staging VM", "Wait for a temporary CPU VM to connect through your public gateway URL."],
  ["prepare_runtime", "Prepare vLLM", "Pull, patch, and package the pinned inference runtime."],
  ["download_model", "Download and verify the model", "Fetch Qwen3.8-27B-FP8 and check the model shards."],
  ["upload_artifacts", "Copy artifacts to Object Storage", "Upload the model and vLLM archive, reusing objects already in the bucket."],
  ["verify_release", "Verify the release", "Publish and read back the manifest the GPU workers will use."],
  ["release_vm", "Release the staging VM", "Delete the temporary VM and its boot disk."],
] as const;

interface Transfer {
  bytes: number;
  total_bytes: number;
  files: number;
  total_files: number;
}

export interface StagingStatus {
  step: typeof phases[number][0] | "ready";
  transfer: Transfer | null;
  started_at: number;
  updated_at: number;
  failure: string | null;
}

const gib = (bytes: number) => (bytes / 2 ** 30).toFixed(2) + " GiB";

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
  const index = phases.findIndex(([step]) => step === staging?.step);
  const transfer = staging?.transfer;
  const failure = staging?.failure ?? (!busy ? detail : null);
  return <div className="space-y-3">
    <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
      <p className={muted} role="status">{failure
        ? index < 0 ? "Artifact staging stopped." : "Staging stopped during “" + phases[index][1] + "”."
        : index < 0 ? "Waiting for the gateway to prepare the bucket." : phases[index][1]}</p>
      {staging && <p className="text-xs text-slate-600 tabular-nums">Updated {new Date(staging.updated_at * 1000).toLocaleTimeString()}</p>}
    </div>
    {failure && <StagingFailure key={failure} failure={failure} />}
    <ol className="divide-y divide-slate-200 overflow-hidden rounded-lg border border-slate-200">
      {phases.map(([step, title, description], position) => {
        const current = position === index;
        const done = position < index;
        return <li key={step} aria-current={current ? "step" : undefined}
          className={"space-y-2 px-3.5 py-2.5 text-sm " + (current ? (failure ? "bg-rose-50/50" : "bg-blue-50/70") : "")}>
          <div className="flex items-baseline justify-between gap-3">
            <strong className="font-medium">{title}</strong>
            <Badge tone={done ? "success" : current ? failure ? "error" : "active" : "neutral"}>
              {done ? "Done" : current ? failure ? "Failed" : "In progress" : "Waiting"}
            </Badge>
          </div>
          {current && <p className="text-xs text-slate-700">{description}</p>}
          {current && transfer && transfer.total_bytes > 0 && <div>
            <progress className="h-2 w-full accent-accent" aria-label={title} value={transfer.bytes} max={transfer.total_bytes} />
            <div className="flex flex-wrap justify-between gap-x-3 gap-y-1 text-xs text-slate-700 tabular-nums">
              <span>{gib(transfer.bytes)} of {gib(transfer.total_bytes)}</span>
              <span>{transfer.files} of {transfer.total_files} files</span>
            </div>
          </div>}
        </li>;
      })}
    </ol>
  </div>;
}

