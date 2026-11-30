import { useState, type FormEvent } from "react";

const steps = [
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
  step: typeof steps[number][0] | "ready";
  transfer: Transfer | null;
  started_at: number;
  updated_at: number;
  failure: string | null;
}

interface Discovery {
  anchor_project: string;
  projects: { id: string; name: string; region: string }[];
}

export async function post(path: string, payload: object) {
  const response = await fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Request failed (HTTP ${response.status})`);
  }
  return response;
}

function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function NebiusSetup({ busy, configured, bucketProject, refresh }: {
  busy: boolean;
  configured: boolean;
  bucketProject: string | null;
  refresh: () => Promise<void>;
}) {
  const [file, setFile] = useState<File | null>(null);
  const [anchor, setAnchor] = useState("");
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [bucket, setBucket] = useState("");
  const [working, setWorking] = useState(false);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");

  async function connect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!file) return;
    setWorking(true);
    setError("");
    try {
      const response = await post("/api/install/projects", {
        credentials: await file.text(),
        anchor_project: anchor.trim(),
      });
      const result: Discovery = await response.json();
      setDiscovery(result);
      setBucket(bucketProject ?? result.anchor_project);
    } catch (error) {
      setError(message(error));
    } finally {
      setWorking(false);
    }
  }

  async function install(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!discovery || !file) return;
    const values = new FormData(event.currentTarget);
    setWorking(true);
    setError("");
    try {
      await post("/api/install", {
        credentials: await file.text(),
        anchor_project: discovery.anchor_project,
        bucket_project: bucket,
        s3_access_key: String(values.get("access")).trim(),
        s3_secret_key: String(values.get("secret")).trim(),
        max_gpu_hour_cents: Math.round(Number(values.get("cap")) * 100),
      });
      setDiscovery(null);
      setFile(null);
      setEditing(false);
      await refresh();
    } catch (error) {
      setError(message(error));
    } finally {
      setWorking(false);
    }
  }

  async function retry() {
    setWorking(true);
    setError("");
    try {
      await post("/api/install/retry", {});
      await refresh();
    } catch (error) {
      setError(message(error));
    } finally {
      setWorking(false);
    }
  }

  if (busy && !working) return null;

  return <section className="panel setup" aria-labelledby="setup-title">
    <h2 id="setup-title">{configured && !editing ? "Continue Nebius setup" : "Set up Nebius"}</h2>
    {configured && !editing ? <>
      <p className="muted">Retry with your saved settings, or update the credentials if a permission or key changed.</p>
      <div className="setup-actions">
        <button className="primary" onClick={() => void retry()} disabled={working}>Retry artifact staging</button>
        <button onClick={() => { setEditing(true); setError(""); }} disabled={working}>Change credentials</button>
      </div>
    </> : discovery ? <form onSubmit={install}>
      <p className="muted">Found {discovery.projects.length} {discovery.projects.length === 1 ? "project" : "projects"}. Inferic compares eligible spot GPUs across your accessible projects and uses the project below for storage.</p>
      <fieldset disabled={working}>
        <legend>Choose storage and a GPU price limit</legend>
        <label className="wide">
          Object Storage project
          <select value={bucket} onChange={event => setBucket(event.target.value)} required>
            {discovery.projects.map(project => <option key={project.id} value={project.id}>
              {project.name || project.id} · {project.region}
            </option>)}
          </select>
          <span className="field-hint">Inferic creates a private bucket and runs the temporary staging VM in this project.</span>
        </label>
        <label>
          Object Storage access key ID
          <input name="access" autoComplete="off" required />
          <span className="field-hint">Use the AWS-compatible key ID.</span>
        </label>
        <label>
          Object Storage secret access key
          <input name="secret" type="password" autoComplete="new-password" required />
        </label>
        <label>
          Maximum spot price (USD per GPU-hour)
          <input name="cap" type="number" min="0.01" max="100" step="0.01" placeholder="0.50" required />
          <span className="field-hint">Applies to GPU rental. Object Storage and the temporary CPU VM are billed separately.</span>
        </label>
        <div className="wide setup-actions">
          <button type="submit" className="primary">{working ? "Starting setup…" : "Install and stage artifacts"}</button>
          <button type="button" onClick={() => { setDiscovery(null); setError(""); }}>Back to service account</button>
          <a href="https://docs.nebius.com/object-storage/quickstart" target="_blank" rel="noreferrer">Get Object Storage keys</a>
        </div>
      </fieldset>
    </form> : <form onSubmit={connect}>
      <p className="muted">Connect a service account to find your Nebius projects. This step checks access without creating resources.</p>
      <fieldset disabled={working}>
        <legend>Connect your service account</legend>
        <label className="wide">
          Service-account credentials JSON
          <input type="file" accept=".json,application/json" onChange={event => setFile(event.target.files?.[0] ?? null)} required={!file} />
          {file && <span className="field-hint">Selected file — {file.name}</span>}
        </label>
        <details className="wide">
          <summary>Enter a project ID manually</summary>
          <label className="override-field">
            Discovery project ID
            <input value={anchor} onChange={event => setAnchor(event.target.value)} placeholder="project-…" />
            <span className="field-hint">Use any project the service account can read. The account also needs tenant-level permission to list projects.</span>
          </label>
        </details>
        <div className="wide setup-actions">
          <button type="submit" className="primary">{working ? "Finding projects…" : "Find my projects"}</button>
          <a href="https://docs.nebius.com/iam/service-accounts/authorized-keys" target="_blank" rel="noreferrer">Get a credentials file</a>
        </div>
      </fieldset>
    </form>}
    {error && <p className="error" role="alert">{error}</p>}
  </section>;
}

const gib = (bytes: number) => `${(bytes / 2 ** 30).toFixed(2)} GiB`;

export function ArtifactStaging({ staging, busy }: { staging: StagingStatus | null; busy: boolean }) {
  if (!staging && !busy) return null;
  const complete = staging?.step === "ready";
  const index = complete ? steps.length : steps.findIndex(([step]) => step === staging?.step);
  const transfer = staging?.transfer;
  const failure = staging?.failure;
  return <section className="panel staging" aria-labelledby="staging-title">
    <h2 id="staging-title">Artifact staging</h2>
    <p className="muted" role="status">{complete
      ? "The model and vLLM runtime are ready in Object Storage."
      : !staging
        ? "Checking Nebius access before preparing the bucket."
        : failure
          ? `Staging stopped during “${steps[index]?.[1] ?? "setup"}”.`
          : steps[index]?.[1]}</p>
    {staging && <p className="field-hint">Updated {new Date(staging.updated_at * 1000).toLocaleTimeString()}</p>}
    {failure && <p className="error" role="alert">{failure}</p>}
    {!complete && <ol className="staging-steps">
      {steps.map(([step, title, description], i) => {
        const current = i === index;
        return <li key={step} className={current ? "current" : ""} aria-current={current ? "step" : undefined}>
          <div className="staging-row"><strong>{title}</strong>
            <span>{i < index ? "Done" : current ? failure ? "Failed" : "In progress" : "Waiting"}</span>
          </div>
          {current && <p className="field-hint">{description}</p>}
          {current && transfer && transfer.total_bytes > 0 && <div className="transfer">
            <progress aria-label={title} value={transfer.bytes} max={transfer.total_bytes} />
            <div className="staging-row field-hint">
              <span>{gib(transfer.bytes)} of {gib(transfer.total_bytes)}</span>
              <span>{transfer.files} of {transfer.total_files} files</span>
            </div>
          </div>}
        </li>;
      })}
    </ol>}
  </section>;
}
