import { Fragment, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { CostPeriod, CostValue, useCosts, type Cost } from "./costs";
import { keyLabel } from "./format";
import { navigate, useLocation } from "./navigation";
import { defaultPageSize, Pagination, readPage } from "./pagination";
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
const adminOwner = "~admin";
const formatTime = (value: number | null) => value === null ? "Never" : time.format(value * 1000);
const emptySelection: ReadonlySet<string> = new Set();
const revokeStyle = "text-rose-700 hover:bg-rose-50";

function localDate(value: number) {
  const date = new Date(value * 1000);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 19);
}

export function ApiKeys({ admin }: { admin: boolean }) {
  const { searchParams } = useLocation();
  const { page: requestedPage, pageSize } = readPage(searchParams);
  const status = searchParams.get("status");
  const filter = status === "active" || status === "expired" || status === "revoked" ? status : "all";
  const owner = admin ? searchParams.get("owner") ?? "" : "";
  const selectionScope = JSON.stringify([admin, owner, filter]);
  const [days, setDays] = useState(7);
  const costs = useCosts(days);
  const [keys, setKeys] = useState<ApiKey[] | null>(null);
  const [readError, setReadError] = useState("");
  const [creating, setCreating] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [secret, setSecret] = useState<Secret | null>(null);
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState(false);
  const [selection, setSelection] = useState<{ scope: string; ids: ReadonlySet<string> }>();
  const [target, setTarget] = useState<{ ids: string[]; key?: ApiKey } | null>(null);
  const [revoking, setRevoking] = useState(false);
  const [revokeError, setRevokeError] = useState("");
  const [revokeMessage, setRevokeMessage] = useState("");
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
      setSelection(old => {
        if (!old?.ids.size) return old;
        const ids = new Set(latest.filter(key => key.status !== "revoked" && old.ids.has(key.id)).map(key => key.id));
        return ids.size === old.ids.size ? old : { ...old, ids };
      });
    } catch (error) {
      if (!controller.signal.aborted) setReadError(errorMessage(error));
    } finally {
      if (listRequest.current === controller) listRequest.current = null;
    }
  }

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { if (!listRequest.current) void refresh(); }, 5_000);
    return () => {
      window.clearInterval(timer);
      listRequest.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (creating) editor.current?.scrollIntoView({ block: "nearest" });
    if (secret) secretInput.current?.focus();
  }, [creating, secret]);

  useEffect(() => {
    setSelection(undefined);
    setExpanded(null);
  }, [selectionScope]);

  const owners = Array.from(new Set(keys?.flatMap(key => key.owner == null ? [] : [key.owner])))
    .sort((a, b) => a.localeCompare(b));
  const owned = keys?.filter(key => !owner || (key.owner ?? adminOwner) === owner);
  const matching = owned?.filter(key => filter === "all" || key.status === filter);
  const numActive = owned?.filter(key => key.status === "active").length;
  const page = Math.min(requestedPage, Math.max(1, Math.ceil((matching?.length ?? 0) / pageSize)));
  const visible = matching?.slice((page - 1) * pageSize, page * pageSize);
  const selectedIds = selection?.scope === selectionScope ? selection.ids : emptySelection;
  const selectable = visible?.filter(key => key.status !== "revoked").map(key => key.id) ?? [];
  const checked = selectable.filter(id => selectedIds.has(id)).length;

  function go({ nextPage = 1, size = pageSize, user = owner, state = filter, replace = false } = {}) {
    const params = new URLSearchParams();
    if (user) params.set("owner", user);
    if (state !== "all") params.set("status", state);
    if (size !== defaultPageSize) params.set("page_size", String(size));
    if (nextPage !== 1) params.set("page", String(nextPage));
    navigate(params.size ? `/keys?${params}` : "/keys", { scroll: false, replace });
  }

  useEffect(() => {
    if (keys && requestedPage !== page) go({ nextPage: page, replace: true });
  }, [keys, requestedPage, page]);

  function toggle(ids: string[], checked: boolean) {
    const next = new Set(selectedIds);
    ids.forEach(id => { if (checked) next.add(id); else next.delete(id); });
    setSelection({ scope: selectionScope, ids: next });
  }

  function confirmRevoke(ids: string[], key?: ApiKey) {
    setTarget({ ids, key });
    setRevokeMessage("");
    setRevokeError("");
    confirmation.current?.showModal();
  }

  async function revoke() {
    if (!target || revoking) return;
    setRevoking(true);
    setRevokeError("");
    try {
      if (target.key) await post(`/api/keys/${target.key.id}/revoke`, {});
      else await post("/api/keys/revoke-batch", { ids: target.ids });
      const revoked = new Set(target.ids);
      setKeys(old => old?.map(key => revoked.has(key.id) ? { ...key, status: "revoked" } : key) ?? null);
      setSelection(old => old && { ...old, ids: new Set([...old.ids].filter(id => !revoked.has(id))) });
      setRevokeMessage(target.ids.length === 1 ? "API key revoked." : `${target.ids.length} API keys revoked.`);
      confirmation.current?.close();
      await refresh();
    } catch (error) {
      setRevokeError(errorMessage(error));
    } finally {
      setRevoking(false);
    }
  }

  const columns = [{
    label: "Select",
    content: <input type="checkbox" className="size-4 align-middle accent-accent" aria-label="Select revocable keys on this page"
      ref={input => { if (input) input.indeterminate = checked > 0 && checked < selectable.length; }}
      checked={selectable.length > 0 && checked === selectable.length} disabled={selectable.length === 0}
      onChange={event => toggle(selectable, event.currentTarget.checked)} />,
  }, "Key", ...(admin ? ["Owner"] : []), "Status", "Created", "Expires", "Estimated cost", "Actions"];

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

  return <Page wide>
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
      <div className="mb-3 flex flex-wrap items-center justify-between gap-3">
        <Actions>
          {admin && <Select compact aria-label="Filter keys by user" value={owner} onChange={event => go({ user: event.currentTarget.value })}>
            <option value="">All users</option>
            <option value={adminOwner}>Administrator</option>
            {owner && owner !== adminOwner && !owners.includes(owner) && <option value={owner}>{owner}</option>}
            {owners.map(user => <option key={user} value={user}>{user}</option>)}
          </Select>}
          <Select compact aria-label="Filter keys by status" value={filter}
            onChange={event => go({ state: event.currentTarget.value as Status | "all" })}>
            <option value="all">All statuses</option>
            <option value="active">Active</option>
            <option value="expired">Expired</option>
            <option value="revoked">Revoked</option>
          </Select>
          {numActive != null && <span className="whitespace-nowrap text-xs text-slate-600">{numActive} active</span>}
        </Actions>
        <CostPeriod days={days} choose={setDays} />
      </div>
      {selectedIds.size > 0 && <div className="mb-3 flex flex-wrap items-center gap-2 rounded-lg bg-slate-50 px-3 py-2 ring-1 ring-inset ring-slate-200">
        <span className="mr-auto text-sm font-medium" role="status">{selectedIds.size} selected</span>
        <Button compact onClick={() => setSelection(undefined)}>Clear selection</Button>
        <Button compact className={revokeStyle} onClick={() => confirmRevoke([...selectedIds])}>Revoke selected</Button>
      </div>}
      {revokeMessage && <div className="mb-3"><Notice tone="success">{revokeMessage}</Notice></div>}
      {readError && <Notice tone="error">{readError}</Notice>}
      {costs.error && <div className="mb-3"><Notice tone="error">{costs.error}</Notice></div>}
      {!keys && !readError && <p className={muted}>Loading keys…</p>}
      {keys?.length === 0 && <p className={muted}>Generate a key to connect Codex or another API client.</p>}
      {!!keys?.length && visible?.length === 0 && <p className={muted}>No keys match these filters.</p>}
      {!!visible?.length && <DataTable label="API keys" columns={columns} compact>
        {visible.map(key => {
          const open = expanded === key.id;
          const detailsId = `key-details-${key.id}`;
          const label = keyLabel(key);
          const revocable = key.status !== "revoked";
          const cost = costs.report?.keys[key.id];
          return <Fragment key={key.id}>
            <tr>
              <td className="w-0">{revocable && <input type="checkbox" className="size-4 align-middle accent-accent"
                aria-label={`Select ${label} (${key.prefix}…)`} checked={selectedIds.has(key.id)}
                onChange={event => toggle([key.id], event.currentTarget.checked)} />}</td>
              <th scope="row" className="min-w-52 font-normal">
                <button type="button" aria-expanded={open} aria-controls={detailsId}
                  onClick={() => setExpanded(open ? null : key.id)}
                  className="flex w-full cursor-pointer items-center gap-3 rounded-sm px-3 py-2 text-left focus-visible:outline-offset-[-2px]">
                  <span aria-hidden="true" className={"size-1.5 shrink-0 border-b border-r border-slate-500 " +
                    (open ? "rotate-45" : "-rotate-45")} />
                  <span className="min-w-0 flex-1">
                    <span className="block font-semibold text-slate-900 [overflow-wrap:anywhere]">{label}</span>
                    <code className="block text-xs text-slate-600">{key.prefix}…</code>
                  </span>
                </button>
              </th>
              {admin && <td className="whitespace-nowrap">{key.owner ?? "Administrator"}</td>}
              <td className="w-0 whitespace-nowrap">
                <Badge tone={statusTone[key.status]}><span className="capitalize">{key.status}</span></Badge>
              </td>
              <td className="whitespace-nowrap">{formatTime(key.created_at)}</td>
              <td className="whitespace-nowrap">{formatTime(key.expires_at)}</td>
              <td>{cost ? <CostValue value={cost} /> : <>
                <span aria-hidden="true">—</span><span className="sr-only">No estimate for the selected period</span>
              </>}</td>
              <td>{revocable ? <Button compact variant="plain" className={revokeStyle}
                aria-label={`Revoke ${label} (${key.prefix}…)`} onClick={() => confirmRevoke([key.id], key)}>Revoke</Button> : null}</td>
            </tr>
            <tr id={detailsId} hidden={!open}>
              <td colSpan={columns.length} className="bg-slate-50 !p-0">
                {open && <KeyDetails apiKey={key} cost={cost} />}
              </td>
            </tr>
          </Fragment>;
        })}
      </DataTable>}
      <Pagination label="API key pages" item="keys" page={page} pageSize={pageSize} total={matching?.length}
        onPage={nextPage => { setExpanded(null); go({ nextPage }); }}
        onPageSize={size => { setExpanded(null); go({ size }); }} />
    </Card>
    <dialog ref={confirmation} role="alertdialog" aria-labelledby="revoke-key-title" aria-describedby="revoke-key-message"
      onClose={() => setTarget(null)} onCancel={event => { if (revoking) event.preventDefault(); }}
      className="m-auto max-w-md rounded-xl border border-slate-200 bg-white p-5 shadow-xl backdrop:bg-slate-950/45 sm:p-6">
      <h2 className="text-lg font-semibold" id="revoke-key-title">{target?.key ? "Revoke API key?" : "Revoke selected API keys?"}</h2>
      <p className={"mt-2 " + muted} id="revoke-key-message">
        New requests using {target?.key ? <strong>{keyLabel(target.key)}</strong> : <strong>{target?.ids.length} selected keys</strong>} will be rejected immediately. Requests already accepted can finish.
      </p>
      {revokeError && <div className="mt-3"><Notice tone="error">{revokeError}</Notice></div>}
      <div className="mt-5 flex justify-end gap-2">
        <Button disabled={revoking} onClick={() => confirmation.current?.close()}>Cancel</Button>
        <Button variant="primary" className="bg-rose-700 hover:bg-rose-800" disabled={revoking}
          onClick={() => void revoke()}>{revoking ? "Revoking…" : target?.key ? "Revoke key" : "Revoke selected"}</Button>
      </div>
    </dialog>
  </Page>;
}

function KeyDetails({ apiKey, cost }: {
  apiKey: ApiKey;
  cost?: Cost;
}) {
  const rows: [string, ReactNode][] = [
    ["Type", apiKey.kind === "codex" ? "Codex quick start" : "Standard"],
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
    </div>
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
