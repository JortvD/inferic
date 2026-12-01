import { Fragment, useEffect, useState } from "react";
import { apiFetch, errorMessage } from "./api";
import { Badge, Button, Card, DataTable, Input, muted, Notice } from "./ui";

import { CostValue, type Cost } from "./costs";
import { RequestTimeline } from "./request-timeline";

interface RequestTiming {
  id: string;
  api_key_name: string | null;
  started: number;
  first_output_ms: number | null;
  recovery_ms: number | null;
  recoveries: number;
  outcome: string | null;
  timing: NumericTiming | null;
}

interface NumericTiming {
  body_read_ms: number;
  admission_ms: number;
  gateway_queue_ms: number | null;
  worker_wait_ms: number | null;
  vllm_queue_ms: number | null;
  vllm_prefill_ms: number | null;
  first_model_token_ms: number | null;
  first_useful_output_ms: number | null;
  terminal_ms: number | null;
  prompt_tokens: number | null;
  cached_tokens: number | null;
  output_tokens: number;
  reasoning_tokens: number | null;
  decode_tokens_per_second: number | null;
  p95_stream_gap_ms: number | null;
  last_token_to_completion_ms: number | null;
}

const milliseconds = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const duration = (value?: number | null) => value == null ? "—" : milliseconds.format(value) + " ms";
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

interface RequestPage { requests: RequestTiming[]; page: number; total: number; snapshot: number }

const pageSize = 10;
const date = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });

export function RecentRequests({ workerLinks = false, turnCosts }: { workerLinks?: boolean; turnCosts?: Record<string, Cost> }) {
  const [query, setQuery] = useState<{ page: number; snapshot?: number }>({ page: 1 });
  const { page, snapshot } = query;
  const [searchText, setSearchText] = useState("");
  const [responseId, setResponseId] = useState("");
  const [searchError, setSearchError] = useState("");
  const [data, setData] = useState<RequestPage | null>(null);
  const [error, setError] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    let loading = false;
    let opening = true;
    async function refresh() {
      if (loading) return;
      loading = true;
      try {
        const params = new URLSearchParams({ page: String(page) });
        if (responseId) params.set("response_id", responseId);
        if (snapshot !== undefined) params.set("snapshot", String(snapshot));
        const response = await apiFetch("/api/requests?" + params, { cache: "no-store", signal: controller.signal });
        if (!response.ok) throw new Error(`Could not load recent requests (HTTP ${response.status}).`);
        const next: RequestPage = await response.json();
        if (controller.signal.aborted) return;
        setData(next);
        if (responseId && opening) { setExpanded(next.requests[0]?.id ?? null); opening = false; }
        setError("");
        if (next.page !== page) setQuery({ page: next.page, snapshot: next.page > 1 ? snapshot : undefined });
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      } finally {
        loading = false;
      }
    }
    void refresh();
    const interval = window.setInterval(refresh, 3_000);
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [page, snapshot, responseId]);

  const first = data?.total ? (data.page - 1) * pageSize + 1 : 0;
  const last = first && data ? first - 1 + data.requests.length : 0;
  const changing = data?.page !== page && !error;
  function search(id: string) {
    setSearchError("");
    if (id && !/^resp_[0-9a-f]{32}$/.test(id)) {
      setSearchError("Enter the full response ID beginning with resp_.");
      return;
    }
    if (id === responseId && page === 1) return;
    setData(null);
    setExpanded(null);
    setQuery({ page: 1 });
    setResponseId(id);
  }

  return <Card title="Recent requests" titleId="recent-requests-title">
    <form className="mb-4 flex flex-wrap items-end gap-2" onSubmit={event => {
      event.preventDefault();
      search(searchText.trim());
    }}>
      <label className="grid gap-1 text-sm font-medium">
        Response ID
        <Input value={searchText} onChange={event => setSearchText(event.target.value)} />
      </label>
      <Button type="submit">Search</Button>
      {!!responseId && <Button onClick={() => { setSearchText(""); search(""); }}>Clear</Button>}
    </form>
    {searchError && <Notice tone="error">{searchError}</Notice>}
    {error && <Notice tone="error">{error}</Notice>}
    {!data && !error && <p className={muted}>Loading requests…</p>}
    {data?.total === 0 && <p className={muted}>{responseId ? "No request matches this response ID." : "Request timings will appear after the first response."}</p>}
    {!!data?.requests.length && <>
      <div aria-busy={changing} className={changing ? "opacity-60" : undefined}>
        <DataTable label="Recent requests" columns={["Started", "API key", "First model token", "First useful output", "End of turn", "Last recovery", "Estimated cost", "Status"]}>
          {data.requests.map(request => <Fragment key={request.id}>
            <tr>
              <td className="whitespace-nowrap"><button type="button" className="underline decoration-slate-300 underline-offset-4"
                  aria-expanded={expanded === request.id}
                  aria-controls={expanded === request.id ? `timing-${request.id}` : undefined}
                  onClick={() => setExpanded(expanded === request.id ? null : request.id)}>
                  {date.format(request.started * 1000)}
                </button></td>
              <td>{request.api_key_name ?? "—"}</td>
              <td>{duration(request.timing?.first_model_token_ms)}</td>
              <td>{duration(request.timing?.first_useful_output_ms ?? request.first_output_ms)}</td>
              <td>{duration(request.timing?.terminal_ms)}</td>
              <td className="whitespace-nowrap">{request.recovery_ms === null ? "—" :
                `${duration(request.recovery_ms)} · ${request.recoveries} ${request.recoveries === 1 ? "recovery" : "recoveries"}`}</td>
              <td><CostValue value={turnCosts?.[request.id]} admin={workerLinks} /></td>
              <td><Badge tone={!request.outcome ? "active" : request.outcome === "Completed" ? "success" :
                request.outcome === "Failed" ? "error" : "neutral"}>{request.outcome ?? "Running"}</Badge></td>
            </tr>
            {expanded === request.id && <tr id={`timing-${request.id}`}><td colSpan={8} className="bg-slate-50/70">
              <RequestTimeline key={request.id} id={request.id} running={!request.outcome} workerLinks={workerLinks} />
              {request.timing && <dl className="mt-4 grid grid-cols-2 gap-x-5 gap-y-2 sm:grid-cols-4">
                {timingFields.map(([label, field]) => <div key={field}>
                  <dt className="text-xs text-slate-600">{label}</dt><dd>{duration(request.timing?.[field])}</dd>
                </div>)}
                <div><dt className="text-xs text-slate-600">Last recovery</dt><dd>{duration(request.recovery_ms)}</dd></div>
                {([
                  ["Prompt tokens", request.timing.prompt_tokens],
                  ["Cached tokens", request.timing.cached_tokens],
                  ["Output tokens", request.timing.output_tokens],
                  ["Reasoning tokens", request.timing.reasoning_tokens],
                  ["Delivery tokens/s", request.timing.decode_tokens_per_second],
                ] as const).map(([label, value]) => <div key={label}>
                  <dt className="text-xs text-slate-600">{label}</dt>
                  <dd>{label === "Delivery tokens/s" && value != null ? value.toFixed(1) : count(value)}</dd>
                </div>)}
              </dl>}
            </td></tr>}
          </Fragment>)}
        </DataTable>
      </div>
      <nav aria-label="Recent request pages" className="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-slate-100 pt-4">
        <p className="text-sm text-slate-600 tabular-nums" role="status">{first}–{last} of {data.total} requests</p>
        <div className="flex items-center gap-2">
          <Button disabled={changing || page <= 1} onClick={() => setQuery({ page: page - 1, snapshot: page > 2 ? snapshot : undefined })}>Newer</Button>
          <Button disabled={changing || last >= data.total} onClick={() => setQuery({ page: page + 1, snapshot: data.snapshot })}>Older</Button>
        </div>
      </nav>
    </>}
  </Card>;
}
