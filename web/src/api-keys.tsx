import { Fragment, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { CostPeriod, CostValue, useCosts, type Cost } from "./costs";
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
  const [creating, setCreating] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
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
    if (creating) editor.current?.scrollIntoView({ block: "nearest" });
    if (secret) secretInput.current?.focus();
  }, [creating, secret]);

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
      <Button variant="primary" disabled={creating || !!secret} onClick={() => setCreating(true)}>Generate API key</Button>
    } />
    {creating && <div ref={editor}>
      <KeyForm close={() => setCreating(false)} onSaved={value => {
        setCreating(false);
        setCopied(false);
        setCopyError(false);
        setSecret(value);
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
    <Card>
      {!!keys?.length && <div className="mb-3 flex items-center justify-between gap-2">
        <span className="whitespace-nowrap text-xs text-slate-600">{numActive} active</span>
        <Select compact aria-label="Filter keys by status" value={filter} onChange={event => {
          setFilter(event.target.value as Status | "all");
          setExpanded(null);
        }}>
          <option value="all">All statuses</option>
          <option value="active">Active</option>
          <option value="expired">Expired</option>
          <option value="revoked">Revoked</option>
        </Select>
      </div>}
      {readError && <Notice tone="error">{readError}</Notice>}
      {!keys && !readError && <p className={muted}>Loading keys…</p>}
      {keys?.length === 0 && <p className={muted}>Generate a key to connect Codex or another API client.</p>}
      {!!keys?.length && visible?.length === 0 && <p className={muted}>No keys match this status.</p>}
      {!!visible?.length && <DataTable label="API keys" columns={["Key", "Status"]} compact>
        {visible.map(key => {
          const open = expanded === key.id;
          const detailsId = `key-details-${key.id}`;
          return <Fragment key={key.id}>
            <tr>
              <th scope="row" className="font-normal">
                <button type="button" aria-expanded={open} aria-controls={detailsId}
                  onClick={() => setExpanded(open ? null : key.id)}
                  className="flex w-full cursor-pointer items-center gap-3 rounded-sm px-3 py-2 text-left focus-visible:outline-offset-[-2px]">
                  <span aria-hidden="true" className={"size-1.5 shrink-0 border-b border-r border-slate-500 " +
                    (open ? "rotate-45" : "-rotate-45")} />
                  <span className="w-0 min-w-0 flex-1">
                    <span title={key.name} className={"block font-semibold text-slate-900 " +
                      (open ? "[overflow-wrap:anywhere]" : "truncate")}>{key.name}</span>
                    <code className="block text-xs text-slate-600">{key.prefix}…</code>
                  </span>
                </button>
              </th>
              <td className="w-0 whitespace-nowrap">
                <Badge tone={statusTone[key.status]}><span className="capitalize">{key.status}</span></Badge>
              </td>
            </tr>
            <tr id={detailsId} hidden={!open}>
              <td colSpan={2} className="bg-slate-50 !p-0">
                {open && <KeyDetails apiKey={key} admin={admin} cost={costs.report?.keys[key.id]}
                  costError={costs.error} period={<CostPeriod days={days} choose={setDays} />} onRevoke={() => {
                    setSelected(key);
                    setRevokeError("");
                    confirmation.current?.showModal();
                  }} />}
              </td>
            </tr>
          </Fragment>;
        })}
      </DataTable>}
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

function KeyDetails({ apiKey, admin, cost, costError, period, onRevoke }: {
  apiKey: ApiKey;
  admin: boolean;
  cost?: Cost;
  costError: string;
  period: ReactNode;
  onRevoke: () => void;
}) {
  const formatTime = (value: number | null) => value === null ? "Never" : time.format(value * 1000);
  const rows: [string, ReactNode][] = [
    ...(admin ? [["Owner", apiKey.owner ?? "Administrator"] as [string, string]] : []),
    ["Type", apiKey.kind === "codex" ? "Codex quick start" : "Standard"],
    ["Created", formatTime(apiKey.created_at)],
    ["Expires", formatTime(apiKey.expires_at)],
    ["Inactivity revocation", apiKey.revoke_on_inactive ? "After 24 hours" : "Off"],
    ["Last used", formatTime(apiKey.last_used_at)],
    ...(apiKey.revoked_at !== null ? [["Revoked", formatTime(apiKey.revoked_at)] as [string, string]] : []),
    ["Requests", count.format(apiKey.requests)],
    ["Completed", count.format(apiKey.completed)],
    ["Failed", count.format(apiKey.failed)],
    ["Output tokens", count.format(apiKey.output_tokens)],
  ];
  return <div className="space-y-3 px-3 py-3 sm:px-5">
    <dl className="grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-3 lg:grid-cols-4">
      {rows.map(([label, value]) => <div key={label} className="min-w-0">
        <dt className="text-xs text-slate-600">{label}</dt>
        <dd className="font-medium tabular-nums text-slate-900 [overflow-wrap:anywhere]">{value}</dd>
      </div>)}
    </dl>
    <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-200 pt-3">
      <dl className="flex flex-wrap gap-x-5 gap-y-2">
        <div><dt className="text-xs text-slate-600">Estimated cost</dt><dd><CostValue value={cost} /></dd></div>
        <div><dt className="text-xs text-slate-600">Cost per completed turn</dt><dd><CostValue value={cost} perTurn /></dd></div>
        <div><dt className="text-xs text-slate-600">Completed in period</dt><dd>{cost ? count.format(cost.completed) : "—"}</dd></div>
      </dl>
      <div className="ml-auto">{period}</div>
    </div>
    {costError && <Notice tone="error">{costError}</Notice>}
    {apiKey.status !== "revoked" && <div className="flex justify-end">
      <Button compact variant="plain" className="text-rose-700 hover:bg-rose-50" onClick={onRevoke}>Revoke</Button>
    </div>}
  </div>;
}

function KeyForm({ close, onSaved }: { close: () => void; onSaved: (value: Secret) => void }) {
  const [expiry, setExpiry] = useState("30");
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
      const response = await post("/api/keys", {
        name, expires_at, revoke_on_inactive: values.has("revoke_on_inactive"),
      });
      const { key } = await response.json();
      if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
      onSaved({ name, value: key });
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setPending(false);
    }
  }

  return <Card title="Generate API key">
    <form className="space-y-4" onSubmit={event => void submit(event)}>
      <div className="grid items-start gap-3 sm:grid-cols-2">
        <Field label="Key name">
          <Input name="name" autoComplete="off" placeholder="e.g. Codex on laptop" maxLength={80} required autoFocus />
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
            defaultValue={localDate(Date.now() / 1000 + 30 * day)} />
        </Field>}
      </div>
      <label className="flex items-center gap-2 text-sm text-slate-700">
        <input type="checkbox" name="revoke_on_inactive" /> Revoke after 24 hours of inactivity
      </label>
      {error && <Notice tone="error">{error}</Notice>}
      <Actions>
        <Button variant="primary" type="submit" disabled={pending}>{pending ? "Saving…" : "Generate key"}</Button>
        <Button disabled={pending} onClick={close}>Cancel</Button>
      </Actions>
    </form>
  </Card>;
}
