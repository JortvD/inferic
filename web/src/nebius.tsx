import { useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";

import { errorMessage, post } from "./api";
import { ArtifactStaging, type StagingStatus } from "./artifact-staging";
import { Actions, Button, Card, Facts, Field, Input, link, muted, Notice, Select } from "./ui";

interface Discovery {
  service_account_id: string;
  anchor_project: string;
  projects: { id: string; name: string; region: string }[];
}

const setupSteps = [
  "Service account",
  "Connect credentials",
  "Object Storage",
  "Review and start",
  "Stage artifacts",
];

function NebiusLink({ path, children }: { path: string; children: string }) {
  return <a className={link} href={path} target="_blank" rel="noreferrer">{children}</a>;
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

export function NebiusSetup({ busy, configured, bucketProject, artifactReady, storageSetupRequired, staging, detail, gateway, refresh }: {
  busy: boolean;
  configured: boolean;
  bucketProject: string | null;
  artifactReady: boolean;
  storageSetupRequired: boolean;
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
  const [gatewayCheck, setGatewayCheck] = useState<GatewayResult | null>(null);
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
      setError(errorMessage(error));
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
      setError(errorMessage(error));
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
      setError(errorMessage(error));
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
      setCheckError(errorMessage(error));
    } finally {
      setChecking(false);
    }
  }

  const storageProject = discovery?.projects.find(project => project.id === bucket);
  const projectLabel = storageProject ? [(storageProject.name || storageProject.id), storageProject.region].join(" · ") : bucket;
  const canStartStaging = !busy && configured && !artifactReady;

  return <Card title="Set up Nebius" titleId="setup-title">
    <SetupProgress active={active} complete={artifactReady} />
    <div className="space-y-4 border-t border-slate-200 pt-5 sm:pt-6">
      <h3 tabIndex={-1} ref={heading} className="text-xl font-semibold tracking-tight text-slate-950 sm:text-2xl">
        {artifactReady ? "Nebius is ready" : setupSteps[active]}
      </h3>

      {active === 0 && <>
        <p className={muted}>Create a service account that Inferic can use to discover projects, stage artifacts, and launch workers.</p>
        <Instructions>
          <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Create resource → Service account</strong>.</li>
          <li>Name it <code>inferic</code>, choose a project in your tenant, and click <strong>Create and continue</strong>. You can use an existing service account if it has the permissions below.</li>
          <li>On the <strong>Service accounts</strong> tab, find the account, open its row menu, and select <strong>Add to group</strong>. Choose the group that grants Inferic access to the regions you want to use.</li>
        </Instructions>
        <Notice title="Permissions to grant">
          <p>The account needs to read its tenant's projects and subnets and manage VMs, disks, and spot policies in the projects Inferic can use. In the storage project, it also needs to create a bucket and list, read, and upload objects, including multipart uploads.</p>
          <p>The tenant's built-in <code>editors</code> group grants broad resource-management access across all projects. Use your organization's approved group if access should be narrower. <NebiusLink path="https://docs.nebius.com/iam/service-accounts/manage#granting-editor-access-to-the-service-account">Nebius IAM instructions</NebiusLink></p>
        </Notice>
        <Button variant="primary" onClick={() => goTo(1)}>Continue to credentials</Button>
      </>}

      {active === 1 && <form onSubmit={connect}>
        <fieldset className="min-w-0 space-y-4" disabled={working}>
          {useFile ? <>
            <p className={muted}>Choose an existing Nebius authorized-key credentials JSON file.</p>
            <Field label="Authorized-key credentials JSON" hint={file && "Selected " + file.name}>
              <Input className="w-full file:mr-2 file:font-semibold file:text-accent" type="file" accept=".json,application/json"
                onChange={event => setFile(event.target.files?.[0] ?? null)} required={!file} />
            </Field>
          </> : <>
            <p className={muted}>Generate a key pair in this browser, then register the public key in Nebius. Inferic keeps the private key in this tab until you connect your service account.</p>
            <Instructions>
              <li>
                <Actions>
                  <Button onClick={() => void generatePublicKey()}>{keyPair ? "Download public key again" : "Generate and download public key"}</Button>
                  {keyPair && <span className="text-xs text-slate-600" role="status">Downloaded as <code>inferic-public.pem</code>.</span>}
                </Actions>
              </li>
              <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Service accounts</strong>. Select your account, copy its <strong>Service account ID</strong>, and open <strong>Authorized keys</strong>.</li>
              <li>Click <strong>Upload authorized key → Attach file</strong>, select <code>inferic-public.pem</code>, and click <strong>Upload key</strong>. Copy the new key's ID from the <strong>Authorized keys</strong> tab. <NebiusLink path="https://docs.nebius.com/iam/service-accounts/authorized-keys#uploading-the-public-key">Nebius upload instructions</NebiusLink></li>
            </Instructions>
            <div className={fields}>
              <Field label="Service account ID">
                <Input value={accountId} onChange={event => setAccountId(event.target.value)} placeholder="serviceaccount-…"
                  pattern={"serviceaccount-[a-z0-9\\-]+"} required />
              </Field>
              <Field label="Authorized key ID">
                <Input value={publicKeyId} onChange={event => setPublicKeyId(event.target.value)} placeholder="publickey-…"
                  pattern={"publickey-[a-z0-9\\-]+"} required />
              </Field>
            </div>
          </>}
          <details className="rounded-lg border border-slate-200 bg-slate-50 p-3 text-sm text-slate-700">
            <summary className="cursor-pointer font-medium">Project discovery needs a project ID</summary>
            <div className="mt-3 max-w-md">
              <Field label="Discovery project ID" hint={<>In the project selector, open a project row's menu and choose <strong>Copy project ID</strong>. Use a project the account can read. Inferic uses it to find the tenant, then lists the tenant's projects.</>}>
                <Input value={anchor} onChange={event => setAnchor(event.target.value)} placeholder="project-…" />
              </Field>
            </div>
          </details>
          <StepActions back={() => goTo(0)} submit="Find my projects" disabled={!useFile && !keyPair}>
            <Button variant="plain" onClick={() => { setUseFile(!useFile); setError(""); }}>
              {useFile ? "Generate a public key instead" : "Use an existing credentials JSON"}
            </Button>
          </StepActions>
        </fieldset>
      </form>}

      {active === 2 && discovery && <form className="space-y-4" onSubmit={event => { event.preventDefault(); goTo(3); }}>
        <Notice tone="success">
          Connected. Inferic found {discovery.projects.length} {discovery.projects.length === 1 ? "project" : "projects"} in the tenant. It compares eligible spot GPUs across those projects when you send a request.
        </Notice>
        <Field label="Object Storage project" hint={bucketProject
          ? "This installation already has an assigned storage project."
          : "Inferic creates the private artifact bucket and starts the temporary CPU staging VM here."}>
          <Select value={bucket} onChange={event => setBucket(event.target.value)} required disabled={Boolean(bucketProject)}>
            {discovery.projects.map(project => <option key={project.id} value={project.id}>
              {project.name || project.id} · {project.region}
            </option>)}
          </Select>
        </Field>
        <Instructions>
          <li>In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open <strong>Administration → IAM → Service accounts</strong> and select <code>{discovery.service_account_id}</code>.</li>
          <li>Under <strong>Access keys</strong>, select <strong>Create access key</strong>. Give the key a description like <code>Inferic artifact storage</code>.</li>
          <li>Copy the <strong>AWS access key ID</strong> and <strong>secret access key</strong> into the fields below before closing the dialog. <NebiusLink path="https://dev.nebius.com/cookbook/document-search-serverless-job">Nebius Object Storage setup example</NebiusLink></li>
        </Instructions>
        <div className={fields}>
          <Field label="Object Storage access key ID">
            <Input value={access} onChange={event => setAccess(event.target.value)} autoComplete="off" required />
          </Field>
          <Field label="Object Storage secret access key">
            <Input value={secret} onChange={event => setSecret(event.target.value)} type="password" autoComplete="new-password" required />
          </Field>
        </div>
        <StepActions back={() => goTo(1)} submit="Review setup" disabled={!storageProject} />
      </form>}

      {active === 3 && discovery && <form className="space-y-4" onSubmit={install}>
        <Facts rows={[
          ["Service account", <code>{discovery.service_account_id}</code>],
          ["Projects discovered", discovery.projects.length],
          ["Artifact storage and staging VM", projectLabel],
        ]} />
        <GatewayCheck gateway={gateway} result={gatewayCheck} error={checkError} checking={checking} disabled={working}
          check={() => void checkGateway()} />
        <fieldset disabled={working} className="min-w-0 space-y-4">
          <div className="max-w-lg">
            <Field label="Maximum spot price (USD per GPU-hour)" hint="When Codex sends its first request, Inferic launches a worker on the cheapest eligible spot GPU within this limit.">
              <Input value={cap} onChange={event => setCap(event.target.value)} type="number" min="0.01" max="100"
                step="0.01" placeholder="0.50" required />
            </Field>
          </div>
          <p className={muted}>Starting setup creates or reuses a private bucket and may start a temporary CPU VM. Nebius bills storage and CPU time separately from GPU rental.</p>
          <StepActions back={() => goTo(2)} submit={working ? "Starting setup…" : "Start artifact staging"} />
        </fieldset>
      </form>}

      {active === 4 && (artifactReady ? <>
        <Notice tone="success">The Qwen3.8-27B-FP8 model files are ready in Object Storage. The next Codex request can start a worker.</Notice>
        {staging?.step === "ready" && <ArtifactStaging staging={staging} busy={false} detail={null} />}
        <a href="#response-gateway" className={link + " text-sm"}>Go to Response gateway</a>
      </> : <>
        {storageSetupRequired && !busy
          ? <Notice>Nebius is connected. Start Object Storage setup to prepare the bucket and stage the model files.</Notice>
          : <ArtifactStaging staging={staging} busy={busy || working || !canStartStaging} detail={detail} />}
        {canStartStaging && <Actions>
          <Button variant="primary" onClick={() => void retry()} disabled={working}>{storageSetupRequired ? "Set up Object Storage" : "Retry artifact staging"}</Button>
          <Button onClick={() => { setEditing(true); goTo(1); }} disabled={working}>Change credentials or price limit</Button>
        </Actions>}
      </>)}

      {editing && !artifactReady && <Button variant="plain" disabled={working} onClick={() => {
        setEditing(false);
        clearCredentials();
        goTo(4);
      }}>Cancel changes</Button>}
      {error && <Notice tone="error">{error}</Notice>}
    </div>
  </Card>;
}

const fields = "grid gap-4 sm:grid-cols-2";

function Instructions({ children }: { children: ReactNode }) {
  return <ol className="list-decimal space-y-2.5 pl-5 text-sm leading-relaxed text-slate-700 marker:font-semibold marker:text-slate-500 [overflow-wrap:anywhere]">
    {children}
  </ol>;
}

function StepActions({ back, submit, disabled, children }: {
  back: () => void;
  submit: string;
  disabled?: boolean;
  children?: ReactNode;
}) {
  return <Actions>
    <Button onClick={back}>Back</Button>
    <Button type="submit" variant="primary" disabled={disabled}>{submit}</Button>
    {children}
  </Actions>;
}

function SetupProgress({ active, complete }: { active: number; complete: boolean }) {
  return <div className="mb-4 space-y-2 sm:mb-5">
    {!complete && <p className="text-xs font-medium text-slate-600 sm:hidden">Step {active + 1} of {setupSteps.length}</p>}
    <ol className="grid grid-cols-5 gap-1.5 sm:gap-2" aria-label="Nebius setup steps">
      {setupSteps.map((label, index) => {
        const current = index === active && !complete;
        const done = index < active || complete;
        return <li key={label} aria-current={current ? "step" : undefined}
          className={"flex min-w-0 items-center gap-2 rounded-md border-t-4 sm:rounded-lg sm:border sm:border-t-4 sm:px-2 sm:py-2.5 sm:text-xs lg:px-3 lg:text-sm " +
            (current ? "border-blue-200 border-t-accent bg-blue-50 font-semibold text-accent" :
              done ? "border-slate-200 border-t-emerald-500 text-slate-700" : "border-slate-200 text-slate-600")}>
          <span aria-hidden="true" className={"hidden size-6 shrink-0 place-items-center rounded-full font-semibold tabular-nums sm:grid " +
            (current ? "bg-accent text-white" : done ? "bg-emerald-50 text-emerald-800" : "bg-slate-100")}>
            {done ? "✓" : index + 1}
          </span>
          <span className="sr-only sm:not-sr-only">{label}{done && <span className="sr-only"> completed</span>}</span>
        </li>;
      })}
    </ol>
  </div>;
}

type GatewayResult = { codex: string | null; worker: string | null };

function GatewayCheck({ gateway, result, error, checking, disabled, check }: {
  gateway: string;
  result: GatewayResult | null;
  error: string;
  checking: boolean;
  disabled: boolean;
  check: () => void;
}) {
  return <Notice title="Check the public gateway before staging">
    <p>Nebius workers connect through <code>{gateway.replace(/\/v1$/, "")}</code>. Point your HTTPS tunnel at <code>http://127.0.0.1:8780</code> for a tunnel running on the Mac, or <code>http://gateway:8780</code> for Compose. Forward <code>/v1/*</code> and <code>/worker/*</code> and allow WebSocket upgrades.</p>
    <Button onClick={check} disabled={checking || disabled}>{checking ? "Checking…" : "Check gateway"}</Button>
    {result && (result.codex || result.worker ? <Notice tone="error">
      {result.codex && <p><strong>Codex route.</strong> {result.codex}</p>}
      {result.worker && <p><strong>Worker route.</strong> {result.worker}</p>}
      <p>Check the tunnel hostname and origin port, then run the check again.</p>
    </Notice> : <p role="status" className="text-sm font-medium text-emerald-800">The public Codex and worker HTTP routes both responded.</p>)}
    {error && <Notice tone="error">{error}</Notice>}
  </Notice>;
}
