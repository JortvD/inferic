import { useEffect, useRef, useState, type FormEvent } from "react";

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
  service_account_id: string;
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

const setupSteps = [
  "Service account",
  "Connect credentials",
  "Object Storage",
  "Review and start",
  "Stage artifacts",
];

function NebiusLink({ path, children }: { path: string; children: string }) {
  return <a href={path} target="_blank" rel="noreferrer">{children}</a>;
}

function pem(buffer: ArrayBuffer, label: string) {
  const base64 = btoa(String.fromCharCode(...new Uint8Array(buffer)));
  return [
    '-----BEGIN ' + label + '-----',
    ...base64.match(/.{1,64}/g) ?? [],
    '-----END ' + label + '-----',
    '',
  ].join("\n");
}

function downloadPublicKey(contents: string) {
  const url = URL.createObjectURL(new Blob([contents], { type: "application/x-pem-file" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = "inferic-public.pem";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
}

export function NebiusSetup({ busy, configured, bucketProject, artifactReady, staging, detail, gateway, refresh }: {
  busy: boolean;
  configured: boolean;
  bucketProject: string | null;
  artifactReady: boolean;
  staging: StagingStatus | null;
  detail: string | null;
  gateway: string;
  refresh: () => Promise<void>;
}) {
  const [step, setStep] = useState(0);
  const [file, setFile] = useState<File | null>(null);
  const [accountId, setAccountId] = useState("");
  const [publicKeyId, setPublicKeyId] = useState("");
  const [keyPair, setKeyPair] = useState<CryptoKeyPair | null>(null);
  const [useFile, setUseFile] = useState(false);
  const [credentials, setCredentials] = useState("");
  const [anchor, setAnchor] = useState("");
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [bucket, setBucket] = useState("");
  const [access, setAccess] = useState("");
  const [secret, setSecret] = useState("");
  const [cap, setCap] = useState("");
  const [working, setWorking] = useState(false);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");
  const [checking, setChecking] = useState(false);
  const [gatewayCheck, setGatewayCheck] = useState<{ codex: string | null; worker: string | null } | null>(null);
  const [checkError, setCheckError] = useState("");

  const active = artifactReady || (!editing && (configured || step === 4 || (busy && !working))) ? 4 : step;
  const previousStep = useRef(active);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (previousStep.current !== active) heading.current?.focus();
    previousStep.current = active;
  }, [active]);

  function goTo(next: number) {
    setError("");
    setStep(next);
  }

  async function generatePublicKey() {
    setWorking(true);
    setError("");
    try {
      const pair = keyPair ?? await window.crypto.subtle.generateKey(
        { name: "RSASSA-PKCS1-v1_5", modulusLength: 4096, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
        true,
        ["sign", "verify"],
      );
      const publicKey = await window.crypto.subtle.exportKey("spki", pair.publicKey);
      setKeyPair(pair);
      downloadPublicKey(pem(publicKey, "PUBLIC KEY"));
    } catch {
      setError("Could not generate the key. Open Inferic on localhost or over HTTPS and try again.");
    } finally {
      setWorking(false);
    }
  }

  function clearCredentials() {
    setCredentials("");
    setFile(null);
    setKeyPair(null);
    setPublicKeyId("");
    setAccess("");
    setSecret("");
  }

  async function connect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setWorking(true);
    setError("");
    try {
      let input: string;
      if (useFile && file) {
        input = await file.text();
      } else if (!useFile && keyPair) {
        const privateKey = await window.crypto.subtle.exportKey("pkcs8", keyPair.privateKey);
        input = JSON.stringify({
          "subject-credentials": {
            type: "JWT",
            alg: "RS256",
            "private-key": pem(privateKey, "PRIVATE KEY"),
            kid: publicKeyId.trim(),
            iss: accountId.trim(),
            sub: accountId.trim(),
          },
        });
      } else {
        return;
      }
      const response = await post("/api/install/projects", {
        credentials: input,
        anchor_project: anchor.trim(),
      });
      const result: Discovery = await response.json();
      setDiscovery(result);
      setCredentials(input);
      if (discovery?.service_account_id !== result.service_account_id) {
        setAccess("");
        setSecret("");
      }
      const preferred = bucket || result.anchor_project;
      setBucket(bucketProject ?? (result.projects.some(project => project.id === preferred) ? preferred : result.projects[0]?.id ?? ""));
      goTo(2);
    } catch (error) {
      setError(message(error));
    } finally {
      setWorking(false);
    }
  }

  async function install(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!discovery || !credentials) return;
    setWorking(true);
    setError("");
    try {
      await post("/api/install", {
        credentials,
        anchor_project: discovery.anchor_project,
        bucket_project: bucket,
        s3_access_key: access.trim(),
        s3_secret_key: secret.trim(),
        max_gpu_hour_cents: Math.round(Number(cap) * 100),
      });
      clearCredentials();
      setEditing(false);
      goTo(4);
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

  async function checkGateway() {
    setChecking(true);
    setGatewayCheck(null);
    setCheckError("");
    try {
      const response = await post("/api/install/check-gateway", {});
      setGatewayCheck(await response.json());
    } catch (error) {
      setCheckError(message(error));
    } finally {
      setChecking(false);
    }
  }

  const storageProject = discovery?.projects.find(project => project.id === bucket);
  const projectLabel = storageProject ? [(storageProject.name || storageProject.id), storageProject.region].join(" · ") : bucket;
  const stagingFailed = !busy && configured && !artifactReady;
  const verified = gatewayCheck && !gatewayCheck.codex && !gatewayCheck.worker;

  return <section className="panel setup" aria-labelledby="setup-title">
    <h2 id="setup-title">Set up Nebius</h2>
    <ol className="setup-progress" aria-label="Nebius setup steps">
      {setupSteps.map((label, i) => <li key={label} aria-current={i === active && !artifactReady ? "step" : undefined}
        className={i < active || artifactReady ? "complete" : undefined}>
        <span className="step-number" aria-hidden="true">{i + 1}</span><span>{label}</span>
      </li>)}
    </ol>
    <h3 tabIndex={-1} ref={heading}>{artifactReady ? "Nebius is ready" : setupSteps[active]}</h3>

    {active === 0 && <>
      <p>Create a service account that Inferic can use to discover projects, stage artifacts, and launch workers.</p>
      <ol className="setup-instructions">
        <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Create resource → Service account</strong>.</li>
        <li>Name it <code>inferic</code>, choose a project in your tenant, and click <strong>Create and continue</strong>. You can use an existing service account if it has the permissions below.</li>
        <li>On the <strong>Service accounts</strong> tab, find the account, open its row menu, and select <strong>Add to group</strong>. Choose the group that grants Inferic access to the regions you want to use.</li>
      </ol>
      <div className="setup-note">
        <strong>Permissions to grant</strong>
        <p>The account needs to read its tenant's projects and subnets and manage VMs, disks, and spot policies in the projects Inferic can use. In the storage project, it also needs to create a bucket and list, read, and upload objects, including multipart uploads.</p>
        <p>The tenant's built-in <code>editors</code> group grants broad resource-management access across all projects. Use your organization's approved group if access should be narrower. <NebiusLink path="https://docs.nebius.com/iam/service-accounts/manage#granting-editor-access-to-the-service-account">Nebius IAM instructions</NebiusLink></p>
      </div>
      <div className="setup-actions"><button type="button" className="primary" onClick={() => goTo(1)}>Continue to credentials</button></div>
    </>}

    {active === 1 && <form onSubmit={connect}>
      {useFile ? <>
        <p>Choose an existing Nebius authorized-key credentials JSON file.</p>
        <fieldset disabled={working}>
          <label className="wide">Authorized-key credentials JSON
            <input type="file" accept=".json,application/json" onChange={event => setFile(event.target.files?.[0] ?? null)} required={!file} />
            {file && <span className="field-hint">Selected {file.name}</span>}
          </label>
        </fieldset>
      </> : <>
        <p>Generate a key pair in this browser, then register the public key in Nebius. Inferic keeps the private key in this tab until you connect your service account.</p>
        <ol className="setup-instructions">
          <li>
            <button type="button" onClick={() => void generatePublicKey()} disabled={working}>{keyPair ? "Download public key again" : "Generate and download public key"}</button>
            {keyPair && <span className="field-hint" role="status"> The download is named <code>inferic-public.pem</code>.</span>}
          </li>
          <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Service accounts</strong>. Select your account, copy its <strong>Service account ID</strong>, and open <strong>Authorized keys</strong>.</li>
          <li>Click <strong>Upload authorized key → Attach file</strong>, select <code>inferic-public.pem</code>, and click <strong>Upload key</strong>. Copy the ID of the new key from the <strong>Authorized keys</strong> tab. <NebiusLink path="https://docs.nebius.com/iam/service-accounts/authorized-keys#uploading-the-public-key">Nebius upload instructions</NebiusLink></li>
        </ol>
        <fieldset disabled={working}>
          <label>Service account ID
            <input value={accountId} onChange={event => setAccountId(event.target.value)} placeholder="serviceaccount-…" pattern={"serviceaccount-[a-z0-9\\-]+"} required />
          </label>
          <label>Authorized key ID
            <input value={publicKeyId} onChange={event => setPublicKeyId(event.target.value)} placeholder="publickey-…" pattern={"publickey-[a-z0-9\\-]+"} required />
          </label>
        </fieldset>
      </>}
      <fieldset disabled={working}>
        <details className="wide">
          <summary>Project discovery needs a project ID</summary>
          <label className="override-field">Discovery project ID
            <input value={anchor} onChange={event => setAnchor(event.target.value)} placeholder="project-…" />
            <span className="field-hint">In the project selector, open a project row's menu and choose <strong>Copy project ID</strong>. Use a project the account can read. Inferic uses it to find the tenant, then lists the tenant's projects.</span>
          </label>
        </details>
        <div className="wide setup-actions">
          <button type="button" onClick={() => goTo(0)}>Back</button>
          <button type="submit" className="primary" disabled={!useFile && !keyPair}>Find my projects</button>
          <button type="button" onClick={() => { setUseFile(!useFile); setError(""); }}>
            {useFile ? "Generate a public key instead" : "Use an existing credentials JSON"}
          </button>
        </div>
      </fieldset>
    </form>}

    {active === 2 && discovery && <form onSubmit={event => { event.preventDefault(); goTo(3); }}>
      <p role="status">Connected. Inferic found {discovery.projects.length} {discovery.projects.length === 1 ? "project" : "projects"} in the tenant. It compares eligible spot GPUs across those projects when you send a request.</p>
      <fieldset>
        <label className="wide">Object Storage project
          <select value={bucket} onChange={event => setBucket(event.target.value)} required disabled={Boolean(bucketProject)}>
            {discovery.projects.map(project => <option key={project.id} value={project.id}>
              {project.name || project.id} · {project.region}
            </option>)}
          </select>
          <span className="field-hint">{bucketProject ? "This installation already has an assigned storage project." : "Inferic creates the private artifact bucket and starts the temporary CPU staging VM here."}</span>
        </label>
      </fieldset>
      <ol className="setup-instructions">
        <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Service accounts</strong> and select <code>{discovery.service_account_id}</code>.</li>
        <li>Under <strong>Access keys</strong>, select <strong>Create access key</strong>. Give the key a description like <code>Inferic artifact storage</code>.</li>
        <li>Copy the <strong>AWS access key ID</strong> and <strong>secret access key</strong> into the fields below before closing the dialog. <NebiusLink path="https://dev.nebius.com/cookbook/document-search-serverless-job">Nebius Object Storage setup example</NebiusLink></li>
      </ol>
      <fieldset>
        <label>Object Storage access key ID
          <input value={access} onChange={event => setAccess(event.target.value)} autoComplete="off" required />
        </label>
        <label>Object Storage secret access key
          <input value={secret} onChange={event => setSecret(event.target.value)} type="password" autoComplete="new-password" required />
        </label>
        <div className="wide setup-actions">
          <button type="button" onClick={() => goTo(1)}>Back</button>
          <button type="submit" className="primary" disabled={!storageProject}>Review setup</button>
        </div>
      </fieldset>
    </form>}

    {active === 3 && discovery && <form onSubmit={install}>
      <dl className="setup-review">
        <div><dt>Service account</dt><dd><code>{discovery.service_account_id}</code></dd></div>
        <div><dt>Projects discovered</dt><dd>{discovery.projects.length}</dd></div>
        <div><dt>Artifact storage and staging VM</dt><dd>{projectLabel}</dd></div>
      </dl>
      <div className="setup-note gateway-check">
        <strong>Check the public gateway before staging</strong>
        <p>Nebius workers connect through <code>{gateway.replace(/\/v1$/, "")}</code>. Point your HTTPS tunnel at <code>http://127.0.0.1:8780</code> for a tunnel running on the Mac, or <code>http://gateway:8780</code> for Compose. Forward <code>/v1/*</code> and <code>/worker/*</code> and allow WebSocket upgrades.</p>
        <button type="button" onClick={() => void checkGateway()} disabled={checking || working}>{checking ? "Checking…" : "Check gateway"}</button>
        {verified && <p className="field-hint" role="status">The public Codex and worker HTTP routes both responded.</p>}
        {gatewayCheck && !verified && <div role="alert" className="error">
          {gatewayCheck.codex && <p><strong>Codex route.</strong> {gatewayCheck.codex}</p>}
          {gatewayCheck.worker && <p><strong>Worker route.</strong> {gatewayCheck.worker}</p>}
          <p>Check the tunnel hostname and origin port, then run the check again.</p>
        </div>}
        {checkError && <p role="alert" className="error">{checkError}</p>}
      </div>
      <fieldset disabled={working}>
        <label>Maximum spot price (USD per GPU-hour)
          <input value={cap} onChange={event => setCap(event.target.value)} type="number" min="0.01" max="100" step="0.01" placeholder="0.50" required />
          <span className="field-hint">When Codex sends its first request, Inferic launches a worker on the cheapest eligible spot GPU within this limit.</span>
        </label>
        <p className="wide muted">Starting setup creates or reuses a private bucket and may start a temporary CPU VM. Nebius bills storage and CPU time separately from GPU rental.</p>
        <div className="wide setup-actions">
          <button type="button" onClick={() => goTo(2)}>Back</button>
          <button type="submit" className="primary">{working ? "Starting setup…" : "Start artifact staging"}</button>
        </div>
      </fieldset>
    </form>}

    {active === 4 && <>
      {artifactReady ? <>
        <p role="status">Qwen3.8-27B-FP8 and vLLM are ready in Object Storage. The next Codex request can start a worker.</p>
        <div className="setup-actions"><a href="#codex-gateway">Go to Codex gateway</a></div>
      </> : <>
        <ArtifactStaging staging={staging} busy={busy || working || !stagingFailed} detail={detail} />
        {stagingFailed && <div className="setup-actions">
          <button type="button" className="primary" onClick={() => void retry()} disabled={working}>Retry artifact staging</button>
          <button type="button" onClick={() => { setEditing(true); goTo(1); }} disabled={working}>Change credentials or price limit</button>
        </div>}
      </>}
    </>}

    {editing && !artifactReady && <div className="setup-actions">
      <button type="button" disabled={working} onClick={() => {
        setEditing(false);
        clearCredentials();
        goTo(4);
      }}>Cancel changes</button>
    </div>}
    {error && <p className="error" role="alert">{error}</p>}
  </section>;
}


const gib = (bytes: number) => `${(bytes / 2 ** 30).toFixed(2)} GiB`;

function ArtifactStaging({ staging, busy, detail }: { staging: StagingStatus | null; busy: boolean; detail: string | null }) {
  const index = steps.findIndex(([step]) => step === staging?.step);
  const transfer = staging?.transfer;
  const failure = staging?.failure ?? (!busy ? detail : null);
  return <div className="staging">
    <p className="muted" role="status">{failure
      ? index < 0 ? "Artifact staging stopped." : `Staging stopped during “${steps[index][1]}”.`
      : index < 0 ? "Waiting for the gateway to prepare the bucket." : steps[index][1]}</p>
    {staging && <p className="field-hint">Updated {new Date(staging.updated_at * 1000).toLocaleTimeString()}</p>}
    {failure && <p className="error" role="alert">{failure}</p>}
    <ol className="staging-steps">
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
    </ol>
  </div>;
}
