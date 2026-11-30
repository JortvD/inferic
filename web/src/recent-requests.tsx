import { useEffect, useState } from "react";
import { errorMessage } from "./api";
import { elapsed } from "./format";
import { Badge, Button, Card, DataTable, muted, Notice } from "./ui";

interface RequestTiming {
  id: string;
  started: number;
  first_output_ms: number | null;
  recovery_ms: number | null;
  recoveries: number;
  outcome: string | null;
}

interface RequestPage { requests: RequestTiming[]; page: number; total: number; snapshot: number }

const pageSize = 20;
const date = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });

export function RecentRequests() {
  const [query, setQuery] = useState<{ page: number; snapshot?: number }>({ page: 1 });
  const { page, snapshot } = query;
  const [data, setData] = useState<RequestPage | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    const controller = new AbortController();
    let loading = false;
    async function refresh() {
      if (loading) return;
      loading = true;
      try {
        const params = new URLSearchParams({ page: String(page) });
        if (snapshot !== undefined) params.set("snapshot", String(snapshot));
        const response = await fetch("/api/requests?" + params, { cache: "no-store", signal: controller.signal });
        if (!response.ok) throw new Error(`Could not load recent requests (HTTP ${response.status}).`);
        const next: RequestPage = await response.json();
        if (controller.signal.aborted) return;
        setData(next);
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
  }, [page, snapshot]);

  const first = data?.total ? (data.page - 1) * pageSize + 1 : 0;
  const last = first && data ? first - 1 + data.requests.length : 0;
  const changing = data?.page !== page && !error;
  return <Card title="Recent requests" titleId="recent-requests-title">
    {error && <Notice tone="error">{error}</Notice>}
    {!data && !error && <p className={muted}>Loading requests…</p>}
    {data?.total === 0 && <p className={muted}>Request timings will appear after the first response.</p>}
    {!!data?.requests.length && <>
      <div aria-busy={changing} className={changing ? "opacity-60" : undefined}>
        <DataTable label="Recent requests" columns={["Started", "First output", "Last recovery", "Status"]}>
          {data.requests.map(request => <tr key={request.id}>
            <td className="whitespace-nowrap">{date.format(request.started * 1000)}</td>
            <td className="tabular-nums">{request.first_output_ms === null ? "—" : elapsed(request.first_output_ms)}</td>
            <td className="whitespace-nowrap tabular-nums">{request.recovery_ms === null ? "—" :
              `${elapsed(request.recovery_ms)} · ${request.recoveries} ${request.recoveries === 1 ? "recovery" : "recoveries"}`}</td>
            <td><Badge tone={!request.outcome ? "active" : request.outcome === "Completed" ? "success" :
              request.outcome === "Failed" ? "error" : "neutral"}>{request.outcome ?? "Running"}</Badge></td>
          </tr>)}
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
