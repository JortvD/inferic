import { useEffect, useRef, useState, type FormEvent } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { CostPeriod, CostValue, useCosts } from "./costs";
import { Actions, Badge, Button, Card, DataTable, Field, Input, muted, Notice, Page, PageHeading, Select } from "./ui";

type Status = "active" | "expired" | "revoked";

interface ApiKey {
  id: string;
  prefix: string;
  name: string;
  owner: string | null;
  status: Status;
  created_at: number;
  expires_at: number | null;
  revoked_at: number | null;
  last_used_at: number | null;
  kind: "standard" | "codex";
  revoke_on_inactive: boolean;
  requests: number;
  completed: number;
  failed: number;
  output_tokens: number;
}

type Form = { mode: "new" } | { mode: "edit" | "replace"; key: ApiKey };
type Secret = { name: string; value: string };
const statusTone = { active: "success", expired: "warning", revoked: "neutral" } as const;
const time = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const count = new Intl.NumberFormat();
const day = 86_400;

function localDate(value: number) {
  const date = new Date(value * 1000);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 19);
}

export function ApiKeys({ admin }: { admin: boolean }) {
  const [days, setDays] = useState(7);
  const costs = useCosts(days);
  const [keys, setKeys] = useState<ApiKey[] | null>(null);
  const [readError, setReadError] = useState("");
  const [form, setForm] = useState<Form | null>(null);
  const [secret, setSecret] = useState<Secret | null>(null);
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState(false);
  const [filter, setFilter] = useState<Status | "all">("all");
  const [selected, setSelected] = useState<ApiKey | null>(null);
  const [revoking, setRevoking] = useState(false);
  const [revokeError, setRevokeError] = useState("");
  const listRequest = useRef<AbortController | null>(null);
  const confirmation = useRef<HTMLDialogElement>(null);
  const editor = useRef<HTMLDivElement>(null);
  const secretInput = useRef<HTMLInputElement>(null);

  async function refresh() {
    listRequest.current?.abort();
    const controller = new AbortController();
    listRequest.current = controller;
    try {
      const response = await apiFetch("/api/keys", { cache: "no-store", signal: controller.signal });
      if (!response.ok) throw new Error(`Could not load API keys (HTTP ${response.status}).`);
      const latest: ApiKey[] = await response.json();
      if (controller.signal.aborted) return;
      setKeys(latest);
      setReadError("");
    } catch (error) {
      if (!controller.signal.aborted) setReadError(errorMessage(error));
    }
  }

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(refresh, 5_000);
    return () => {
      window.clearInterval(timer);
      listRequest.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (form) editor.current?.scrollIntoView({ block: "nearest" });
    if (secret) secretInput.current?.focus();
  }, [form, secret]);

  const visible = keys?.filter(key => filter === "all" || key.status === filter);
  const numActive = keys?.filter(key => key.status === "active").length;

  async function revoke() {
    if (!selected) return;
    setRevoking(true);
    setRevokeError("");
    try {
      await post(`/api/keys/${selected.id}/revoke`, {});
      confirmation.current?.close();
      await refresh();
    } catch (error) {
      setRevokeError(errorMessage(error));
    } finally {
      setRevoking(false);
    }
  }

  async function copy() {
    if (!secret) return;
    try {
      await navigator.clipboard.writeText(secret.value);
      setCopied(true);
      setCopyError(false);
    } catch {
      secretInput.current?.focus();
      secretInput.current?.select();
      setCopyError(true);
    }
  }

  return <Page>
    <PageHeading title="Keys" action={
      <Button variant="primary" disabled={!!form || !!secret} onClick={() => setForm({ mode: "new" })}>Generate API key</Button>
    } />
    {form && <div ref={editor}>
      <KeyForm key={form.mode + ("key" in form ? form.key.id : "")} form={form} close={() => setForm(null)}
        onSaved={value => {
          setForm(null);
          if (value) {
            setCopied(false);
            setCopyError(false);
            setSecret(value);
          }
          void refresh();
        }} />
    </div>}
    {secret && <Card title={`${secret.name} is ready`} titleId="new-key-title">
      <Notice tone="success">Copy this secret now. You can only see the full key on this screen.</Notice>
      <div className="mt-4 space-y-3">
        <Field label="New API key">
          <Input ref={secretInput} readOnly value={secret.value} autoComplete="off" spellCheck={false}
            onFocus={event => event.currentTarget.select()} className="w-full font-mono" />
        </Field>
        <Actions>
          <Button variant="primary" onClick={() => void copy()}>{copied ? "Copied" : "Copy API key"}</Button>
          <Button onClick={() => setSecret(null)}>Done</Button>
        </Actions>
        {copyError && <p role="status" className={muted}>The key is selected. Use your keyboard to copy it.</p>}
      </div>
    </Card>}
    <Card title="Manage keys" titleId="manage-keys-title" action={keys && keys.length > 0 ?
      <div className="flex items-center gap-2">
        <span className="whitespace-nowrap text-xs text-slate-600">{numActive} active</span>
        <Select compact aria-label="Filter keys by status" value={filter} onChange={event => setFilter(event.target.value as Status | "all")}>
          <option value="all">All statuses</option>
          <option value="active">Active</option>
          <option value="expired">Expired</option>
          <option value="revoked">Revoked</option>
        </Select>
      </div> : undefined}>
      {readError && <Notice tone="error">{readError}</Notice>}
      {costs.error && <Notice tone="error">{costs.error}</Notice>}
      <div className="mb-3"><CostPeriod days={days} choose={setDays} /></div>
      {!keys && !readError && <p className={muted}>Loading keys…</p>}
      {keys?.length === 0 && <p className={muted}>Generate a key to connect Codex or another API client.</p>}
      {!!keys?.length && visible?.length === 0 && <p className={muted}>No keys match this status.</p>}
      {!!visible?.length && <DataTable label="API key usage" columns={["Key", ...(admin ? ["Owner"] : []), "Expiry", "Usage", "Estimated cost", "Last used", "Actions"]}>
        {visible.map(key => <tr key={key.id} className="align-top">
          <td>
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="font-semibold text-slate-900 [overflow-wrap:anywhere]">{key.name}</span>
              <Badge tone={statusTone[key.status]}><span className="capitalize">{key.status}</span></Badge>
            </div>
            <code className="mt-1 block text-slate-600">{key.prefix}…</code>
          </td>
          {admin && <td className="whitespace-nowrap">{key.owner ?? "Administrator"}</td>}
          <td className="text-slate-700">
            {key.expires_at === null ? key.revoke_on_inactive ? null : "Never" : time.format(key.expires_at * 1000)}
            {key.revoke_on_inactive && <p className="text-xs text-slate-600">24h inactivity</p>}
          </td>
          <td className="min-w-30 text-slate-700">
            <p>{count.format(key.requests)} requests</p>
            <p className="text-xs">{count.format(key.completed)} completed · {count.format(key.failed)} failed</p>
            <p className="text-xs">{count.format(key.output_tokens)} output tokens</p>
          </td>
          <td className="min-w-32">
            <CostValue value={costs.report?.keys[key.id]} />
            {costs.report?.keys[key.id] && <p className="mt-1 text-xs text-slate-600">
              {costs.report.keys[key.id].completed} completed · <CostValue value={costs.report.keys[key.id]} perTurn /> per turn
            </p>}
          </td>
          <td className="text-slate-700">{key.last_used_at === null ? "Never" : time.format(key.last_used_at * 1000)}</td>
          <td>
            <div className="flex flex-wrap gap-1.5">
              {key.status === "active" && key.kind !== "codex" && <Button variant="plain" disabled={!!form || !!secret}
                onClick={() => setForm({ mode: "edit", key })}>Edit</Button>}
              <Button variant="plain" disabled={!!form || !!secret}
                onClick={() => setForm({ mode: "replace", key })}>Replace</Button>
              {key.status !== "revoked" && <Button variant="plain" className="text-rose-700 hover:bg-rose-50"
                onClick={() => {
                  setSelected(key);
                  setRevokeError("");
                  confirmation.current?.showModal();
                }}>Revoke</Button>}
            </div>
          </td>
        </tr>)}
      </DataTable>}
      {!!keys?.length && <p className="mt-3 text-xs text-slate-600">Usage counts accepted inference requests. Output tokens are counted when a request ends.</p>}
    </Card>
    <dialog ref={confirmation} role="alertdialog" aria-labelledby="revoke-key-title" aria-describedby="revoke-key-message"
      onClose={() => setSelected(null)} onCancel={event => { if (revoking) event.preventDefault(); }}
      className="m-auto max-w-md rounded-xl border border-slate-200 bg-white p-5 shadow-xl backdrop:bg-slate-950/45 sm:p-6">
      <h2 className="text-lg font-semibold" id="revoke-key-title">Revoke API key?</h2>
      <p className={"mt-2 " + muted} id="revoke-key-message">
        New requests using <strong>{selected?.name}</strong> will be rejected immediately. Requests already accepted can finish.
      </p>
      {revokeError && <div className="mt-3"><Notice tone="error">{revokeError}</Notice></div>}
      <div className="mt-5 flex justify-end gap-2">
        <Button disabled={revoking} onClick={() => confirmation.current?.close()}>Cancel</Button>
        <Button variant="primary" className="bg-rose-700 hover:bg-rose-800" disabled={revoking}
          onClick={() => void revoke()}>{revoking ? "Revoking…" : "Revoke key"}</Button>
      </div>
    </dialog>
  </Page>;
}

function KeyForm({ form, close, onSaved }: { form: Form; close: () => void; onSaved: (value?: Secret) => void }) {
  const existing = "key" in form ? form.key : undefined;
  const editing = form.mode === "edit";
  const [expiry, setExpiry] = useState(editing ? existing?.expires_at ? "custom" : "never" : "30");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (pending) return;
    const values = new FormData(event.currentTarget);
    const name = String(values.get("name") ?? "").trim();
    const expires_at = expiry === "never" ? null : expiry === "custom"
      ? Math.floor(new Date(String(values.get("date"))).getTime() / 1000)
      : Math.floor(Date.now() / 1000) + Number(expiry) * day;
    if (expires_at !== null && (!Number.isFinite(expires_at) || expires_at <= Math.floor(Date.now() / 1000))) {
      setError("Choose a future expiry date.");
      return;
    }
    setPending(true);
    setError("");
    try {
      const response = await post(editing && existing ? `/api/keys/${existing.id}` : "/api/keys", {
        name, expires_at,
        ...(!editing ? { revoke_on_inactive: values.has("revoke_on_inactive") } : {}),
        ...(form.mode === "replace" ? { replacement_for: form.key.id } : {}),
      });
      if (editing) onSaved();
      else {
        const { key } = await response.json();
        if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
        onSaved({ name, value: key });
      }
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setPending(false);
    }
  }

  return <Card title={editing ? "Edit API key" : form.mode === "replace" ? "Create replacement key" : "Generate API key"}>
    <form className="space-y-4" onSubmit={event => void submit(event)}>
      {form.mode === "replace" && <p className={muted}>Update the client with the new key, then revoke the old key when you are ready.</p>}
      <div className="grid items-start gap-3 sm:grid-cols-2">
        <Field label="Key name">
          <Input name="name" autoComplete="off" placeholder="e.g. Codex on laptop" maxLength={80} required defaultValue={existing?.name} autoFocus />
        </Field>
        <Field label="Expiry">
          <Select value={expiry} onChange={event => setExpiry(event.target.value)}>
            <option value="7">In 7 days</option>
            <option value="30">In 30 days</option>
            <option value="90">In 90 days</option>
            <option value="custom">Custom date and time</option>
            <option value="never">Never expires</option>
          </Select>
        </Field>
        {expiry === "custom" && <Field label="Expires at" hint="Uses your local time.">
          <Input name="date" type="datetime-local" step={1} required
            defaultValue={existing?.expires_at ? localDate(existing.expires_at) : localDate(Date.now() / 1000 + 30 * day)} />
        </Field>}
      </div>
      {!editing && <label className="flex items-center gap-2 text-sm text-slate-700">
        <input type="checkbox" name="revoke_on_inactive" /> Revoke after 24 hours of inactivity
      </label>}
      {error && <Notice tone="error">{error}</Notice>}
      <Actions>
        <Button variant="primary" type="submit" disabled={pending}>{pending ? "Saving…" : editing ? "Save changes" : "Generate key"}</Button>
        <Button disabled={pending} onClick={close}>Cancel</Button>
      </Actions>
    </form>
  </Card>;
}
