import { useEffect, useState } from "react";
import { apiFetch, errorMessage } from "./api";
import { Badge, Card, DataTable, link, muted, Notice } from "./ui";

import { CostValue, type Cost } from "./costs";

interface RequestTiming {
  id: string;
  api_key_name: string | null;
  triggered_worker_start: boolean | null;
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
export const duration = (value?: number | null) => value == null ? "—" : milliseconds.format(value) + " ms";
interface RequestPage { requests: RequestTiming[]; page: number; total: number; snapshot: number }

export const pageSize = 10;
const date = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });

export function useRequestPage(query: string) {
  const [result, setResult] = useState<{ query: string; data?: RequestPage; error?: string }>();
  useEffect(() => {
    const controller = new AbortController();
    let loading = false;
    async function refresh() {
      if (loading) return;
      loading = true;
      try {
        const response = await apiFetch("/api/requests?" + query, {
          cache: "no-store", signal: controller.signal,
        });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          throw new Error(body?.error?.message ?? `Could not load requests (HTTP ${response.status}).`);
        }
        const data: RequestPage = await response.json();
        if (!controller.signal.aborted) setResult({ query, data });
      } catch (error) {
        if (!controller.signal.aborted) setResult(previous => ({
          query, data: previous?.query === query ? previous.data : undefined, error: errorMessage(error),
        }));
      } finally {
        loading = false;
      }
    }
    void refresh();
    const interval = window.setInterval(refresh, 3_000);
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [query]);
  return result?.query === query ? result : undefined;
}

function requestHref(id: string) {
  return `/requests?response_id=resp_${id.replaceAll("-", "")}#request-detail`;
}

export function RequestRows({ rows, turnCosts, onSelect, selected }: {
  rows: RequestTiming[];
  turnCosts?: Record<string, Cost>;
  onSelect?: (id: string) => void;
  selected?: string | null;
}) {
  const columns = ["Started", "API key", "First model token", "First useful output", "End of turn"];
  if (onSelect) columns.push("Last recovery");
  columns.push("Estimated cost", "Status");
  return <DataTable label={onSelect ? "Requests" : "Recent request table"} columns={columns} compact>
    {rows.map(request => <tr key={request.id} className={selected === request.id ? "bg-blue-50/60" : undefined}>
      <td className="whitespace-nowrap">
        {onSelect ? <button type="button" className={link} aria-expanded={selected === request.id}
          aria-controls={selected === request.id ? "request-detail" : undefined}
          onClick={() => onSelect(request.id)}>{date.format(request.started * 1000)}</button>
          : <a className={link} href={requestHref(request.id)}>{date.format(request.started * 1000)}</a>}
      </td>
      <td><span className="block max-w-[10rem] truncate xl:max-w-52" title={request.api_key_name ?? undefined}>
        {request.api_key_name ?? "—"}
      </span></td>
      <td className="whitespace-nowrap">{duration(request.timing?.first_model_token_ms)}</td>
      <td className="whitespace-nowrap">{duration(request.timing?.first_useful_output_ms ?? request.first_output_ms)}</td>
      <td className="whitespace-nowrap">{duration(request.timing?.terminal_ms)}</td>
      {onSelect && <td className="whitespace-nowrap">{request.recovery_ms === null ? "—" :
        `${duration(request.recovery_ms)} · ${request.recoveries}`}</td>}
      <td className="whitespace-nowrap"><CostValue value={turnCosts?.[request.id]} /></td>
      <td className="whitespace-nowrap"><Badge tone={!request.outcome ? "active" : request.outcome === "Completed" ? "success" :
        request.outcome === "Failed" ? "error" : "neutral"}>{request.outcome ?? "Running"}</Badge></td>
    </tr>)}
  </DataTable>;
}

export function RecentRequests({ turnCosts }: { turnCosts?: Record<string, Cost> }) {
  const result = useRequestPage("");
  return <Card title="Recent requests" titleId="recent-requests-title"
    action={<a className={link + " text-sm"} href="/requests">View all requests</a>}>
    {result?.error && <Notice tone="error">{result.error}</Notice>}
    {!result && <p className={muted}>Loading requests…</p>}
    {result?.data && (result.data.requests.length ?
      <RequestRows rows={result.data.requests} turnCosts={turnCosts} /> :
      <p className={muted}>Request timings will appear after the first response.</p>)}
  </Card>;
}
