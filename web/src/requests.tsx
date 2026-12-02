import { useEffect, useState } from "react";
import { apiFetch, errorMessage } from "./api";
import { useCosts } from "./costs";
import { keyLabel } from "./format";
import { navigate, useLocation } from "./navigation";
import { duration, RequestRows, useRequestPage } from "./recent-requests";
import { RequestTimeline } from "./request-timeline";
import { Button, Card, Field, Input, muted, Notice, Page, PageHeading, Select } from "./ui";

const pageSizes = [10, 25, 50, 100];
const defaultPageSize = 25;

const count = (value?: number | null) => value == null ? "—" : value.toLocaleString();
const timingFields = [
  ["Body read", "body_read_ms"],
  ["Admission", "admission_ms"],
  ["Gateway queue", "gateway_queue_ms"],
  ["Worker wait", "worker_wait_ms"],
  ["vLLM queue", "vllm_queue_ms"],
  ["vLLM prefill", "vllm_prefill_ms"],
  ["First model token", "first_model_token_ms"],
  ["First useful output", "first_useful_output_ms"],
  ["Total time", "terminal_ms"],
  ["p95 token delivery gap", "p95_stream_gap_ms"],
  ["Last token to completion", "last_token_to_completion_ms"],
] as const;

const primary = ["response_id", "started_from", "started_to", "status", "key", "recovered"];
const advanced = ["worker", "trigger", "waited_for_launch", "min_first_output_ms", "min_worker_wait_ms", "min_attempts"];
const filterNames = [...primary, ...advanced];
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

function requestParams(source: URLSearchParams, admin: boolean, names: string[]) {
  const params = new URLSearchParams();
  for (const name of names) {
    const value = source.get(name);
    if (value && (name !== "worker" || admin)) params.set(name, value);
  }
  return params;
}

function requestUrl(params: URLSearchParams, pageSize: number) {
  if (pageSize !== defaultPageSize) params.set("page_size", String(pageSize));
  return params.size ? "/requests?" + params.toString() : "/requests";
}

type KeyOption = { id: string; name: string; kind: string; created_at: number };

function RequestFilters({ applied, admin, keys, keysError, pageSize }: {
  applied: URLSearchParams;
  admin: boolean;
  keys: KeyOption[];
  keysError: string;
  pageSize: number;
}) {
  const [more, setMore] = useState(() => advanced.some(name => applied.has(name)));
  const [error, setError] = useState("");
  const [selectedKey, setSelectedKey] = useState(applied.get("key") ?? "");
  const input = (name: string) => ({
    name, defaultValue: applied.get(name) ?? "",
  });
  const bool = (name: string, unknown = false) => <Select {...input(name)}>
    <option value="">All</option>
    <option value={unknown ? "yes" : "true"}>Yes</option>
    <option value={unknown ? "no" : "false"}>No</option>
    {unknown && <option value="unknown">Unknown</option>}
  </Select>;
  return <form className="space-y-4" onSubmit={event => {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const params = new URLSearchParams();
    for (const name of filterNames) {
      const value = String(fields.get(name) ?? "").trim();
      if (value) params.set(name, value);
    }
    const id = params.get("response_id");
    const worker = params.get("worker");
    const from = params.get("started_from");
    const to = params.get("started_to");
    const message = id && !/^resp_[0-9a-f]{32}$/.test(id) ? "Enter the full response ID beginning with resp_." :
      worker && !uuid.test(worker) ? "Enter the full worker ID." :
      from && to && from > to ? "The end date must be on or after the start date." : "";
    setError(message);
    if (!message) navigate(requestUrl(params, pageSize), { scroll: false });
  }}>
    <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-6">
      <Field label="Response ID"><Input {...input("response_id")} placeholder="resp_…" /></Field>
      <Field label="Started from (UTC)"><Input type="date" {...input("started_from")} /></Field>
      <Field label="Started to (UTC)"><Input type="date" {...input("started_to")} /></Field>
      <Field label="Status"><Select {...input("status")}>
        <option value="">All statuses</option>
        {["Running", "Completed", "Incomplete", "Failed", "Cancelled", "Gateway restarted"].map(status =>
          <option key={status} value={status.toLowerCase().replace(" ", "_")}>{status}</option>)}
      </Select></Field>
      <Field label="API key"><Select name="key" value={selectedKey} onChange={event => setSelectedKey(event.currentTarget.value)}>
        <option value="">All keys</option>
        {applied.has("key") && !keys.some(key => key.id === applied.get("key")) &&
          <option value={applied.get("key")!}>Selected key</option>}
        {keys.map(key => <option key={key.id} value={key.id}>{keyLabel(key)}</option>)}
      </Select></Field>
      <Field label="Recovered">{bool("recovered")}</Field>
    </div>
    <details open={more} onToggle={event => setMore(event.currentTarget.open)}>
      <summary className="cursor-pointer text-sm font-medium text-slate-800">More filters</summary>
      <div className="mt-3 grid gap-3 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-6">
        {admin && <Field label="Worker ID"><Input {...input("worker")} placeholder="Full worker ID" /></Field>}
        <Field label="Triggered worker start">{bool("trigger", true)}</Field>
        <Field label="Waited for worker launch">{bool("waited_for_launch")}</Field>
        <Field label="Min. first useful output (ms)"><Input type="number" min="0" max="4294967295" {...input("min_first_output_ms")} /></Field>
        <Field label="Min. worker wait (ms)"><Input type="number" min="0" max="4294967295" {...input("min_worker_wait_ms")} /></Field>
        <Field label="Min. worker attempts"><Input type="number" min="1" max="4294967295" {...input("min_attempts")} /></Field>
      </div>
    </details>
    {(error || keysError) && <Notice tone="error">{error || keysError}</Notice>}
    <div className="flex items-center gap-2">
      <Button type="submit" variant="primary">Apply filters</Button>
      <Button type="reset" variant="plain" onClick={event => {
        event.preventDefault();
        event.currentTarget.form?.reset();
        setError("");
        setSelectedKey("");
        navigate(requestUrl(new URLSearchParams(), pageSize), { scroll: false });
      }}>Clear filters</Button>
    </div>
  </form>;
}

export function Requests({ admin }: { admin: boolean }) {
  const location = useLocation();
  const sizeParam = Number(location.searchParams.get("page_size"));
  const pageSize = pageSizes.includes(sizeParam) ? sizeParam : defaultPageSize;
  const applied = requestParams(location.searchParams, admin, filterNames);
  const query = requestParams(location.searchParams, admin, [...filterNames, "page", "snapshot"]);
  query.set("page_size", String(pageSize));
  const queryString = query.toString();
  const exact = applied.has("response_id");
  const result = useRequestPage(queryString);
  const data = result?.data;
  const offset = data ? (data.page - 1) * pageSize : 0;
  const costs = useCosts(1);
  const [keys, setKeys] = useState<KeyOption[]>([]);
  const [keysError, setKeysError] = useState("");
  const [selection, setSelection] = useState<{ query: string; id: string | null }>();
  const selected = selection?.query === queryString ? selection.id : exact ? data?.requests[0]?.id : null;
  const detail = data?.requests.find(request => request.id === selected);

  useEffect(() => {
    const controller = new AbortController();
    async function loadKeys() {
      try {
        const response = await apiFetch("/api/keys", { signal: controller.signal });
        if (!response.ok) throw new Error("Could not load API keys.");
        const list: KeyOption[] = await response.json();
        if (!controller.signal.aborted) setKeys(list);
      } catch (error) {
        if (!controller.signal.aborted) setKeysError(errorMessage(error));
      }
    }
    void loadKeys();
    return () => controller.abort();
  }, []);

  useEffect(() => {
    if (detail?.id && selection?.id === detail.id) {
      document.getElementById("request-detail")?.scrollIntoView({ block: "nearest", behavior: "instant" });
    }
  }, [detail?.id, selection?.id]);

  function go(page: number) {
    if (!data) return;
    const next = new URLSearchParams(applied);
    if (page > 1) next.set("page", String(page));
    next.set("snapshot", String(data.snapshot));
    navigate(requestUrl(next, pageSize), { scroll: false });
  }

  return <Page wide>
    <PageHeading title="Requests" />
    <Card>
      <RequestFilters key={applied.toString()} applied={applied} admin={admin} keys={keys} keysError={keysError} pageSize={pageSize} />
    </Card>
    <Card>
      {result?.error && <Notice tone="error">{result.error}</Notice>}
      {!result && <p className={muted}>Loading requests…</p>}
      {data && (data.requests.length ?
        <RequestRows rows={data.requests} turnCosts={costs.report?.turns} selected={selected}
          onSelect={id => setSelection({ query: queryString, id: selected === id ? null : id })} />
        : <p className={muted} role="status">{applied.size ? "No requests match these filters." : "No requests yet."}</p>)}
      <nav aria-label="Request pages" className="mt-3 flex flex-wrap items-center justify-between gap-3">
        <p className={muted} role="status">{data && data.total > 0 ?
          `${offset + 1}–${offset + data.requests.length} of ${data.total} requests` : ""}</p>
        <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
          <label className="flex items-center gap-2 text-xs text-slate-600">
            Rows per page
            <Select compact value={pageSize} onChange={event => {
              navigate(requestUrl(new URLSearchParams(applied), Number(event.currentTarget.value)), { scroll: false });
            }}>
              {pageSizes.map(size => <option key={size} value={size}>{size}</option>)}
            </Select>
          </label>
          <Button compact disabled={!data || data.page <= 1} onClick={() => data && go(data.page - 1)}>Newer</Button>
          <Button compact disabled={!data || data.page * pageSize >= data.total} onClick={() => data && go(data.page + 1)}>Older</Button>
        </div>
      </nav>
    </Card>
    {detail && <Card id="request-detail" title="Request details" action={
      <span className={muted}>Triggered worker start · {detail.triggered_worker_start == null ? "Unknown" :
        detail.triggered_worker_start ? "Yes" : "No"}</span>
    }>
      <RequestTimeline key={detail.id} id={detail.id} running={!detail.outcome} workerLinks={admin} />
      {detail.timing && <dl className="mt-4 grid grid-cols-2 gap-3 border-t border-slate-200 pt-4 sm:grid-cols-4 lg:grid-cols-6">
        {timingFields.map(([label, field]) => <div key={field}>
          <dt className="text-xs text-slate-600">{label}</dt><dd className="text-sm">{duration(detail.timing?.[field])}</dd>
        </div>)}
        {([
          ["Prompt tokens", detail.timing.prompt_tokens],
          ["Cached tokens", detail.timing.cached_tokens],
          ["Output tokens", detail.timing.output_tokens],
          ["Reasoning tokens", detail.timing.reasoning_tokens],
          ["Delivery tokens/s", detail.timing.decode_tokens_per_second?.toFixed(1)],
        ] as const).map(([label, value]) => <div key={label}>
          <dt className="text-xs text-slate-600">{label}</dt>
          <dd className="text-sm">{typeof value === "string" ? value : count(value)}</dd>
        </div>)}
      </dl>}
    </Card>}
  </Page>;
}
