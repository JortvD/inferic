import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { PageHeading } from "@/components/PageHeading";
import { Pagination } from "@/components/Pagination";
import { muted } from "@/components/styles";
import { navigate, useLocation } from "@/lib/navigation";
import { defaultPageSize, readPage } from "@/lib/pagination";

import { CurrentWorkerCard } from "./CurrentWorkerCard";
import type { WorkerPage } from "./types";
import { useWorkerHistory } from "./useWorkerHistory";
import { filterNames, WorkerFilters } from "./WorkerFilters";
import { WorkerHistoryTable } from "./WorkerHistoryTable";

export default function WorkersPage() {
  const { searchParams } = useLocation();
  const { page: requestedPage, pageSize } = readPage(searchParams);
  const before = searchParams.get("before");
  const pinned = searchParams.has("snapshot");
  const applied = new URLSearchParams();
  for (const name of filterNames) {
    const value = searchParams.get(name);
    if (value) applied.set(name, value);
  }
  const query = new URLSearchParams(applied);
  for (const name of ["before", "snapshot"]) {
    const value = searchParams.get(name);
    if (value) query.set(name, value);
  }
  query.set("page", String(requestedPage));
  query.set("page_size", String(pageSize));
  const { data, latest, error } = useWorkerHistory<WorkerPage>(`/api/workers/history?${query}`);
  const workers = data?.workers;
  const current = latest?.current_worker;

  function go(filters: URLSearchParams, size: number, page = 1, keepBefore = false, snapshot?: number) {
    const params = new URLSearchParams(filters);
    if (keepBefore && before) params.set("before", before);
    if (snapshot != null) params.set("snapshot", String(snapshot));
    if (page !== 1) params.set("page", String(page));
    if (size !== defaultPageSize) params.set("page_size", String(size));
    navigate(params.size ? `/workers?${params}` : "/workers", { scroll: false });
  }

  return (
    <Page>
      <PageHeading title="Workers" />
      {latest && <CurrentWorkerCard key={current?.id} current={current ?? null} />}
      <Card title="Worker history" titleId="worker-history-title">
        <WorkerFilters
          key={applied.toString()}
          applied={applied}
          options={latest}
          apply={(filters) => go(filters, pageSize)}
        />
        {(before || pinned) && (
          <div className="mb-3">
            <Button compact variant="plain" onClick={() => go(applied, pageSize)}>
              Latest workers
            </Button>
          </div>
        )}
        <div className="space-y-3">
          {error && <Notice tone="error">{error}</Notice>}
          {!data && !error && <p className={muted}>Loading workers…</p>}
          {workers?.length === 0 && (
            <p className={muted}>
              {applied.size || before
                ? "No workers match these filters."
                : "Worker history appears when Inferic attempts a spot launch."}
            </p>
          )}
          {!!workers?.length && <WorkerHistoryTable workers={workers} />}
        </div>
        <Pagination
          label="Worker history pages"
          item="workers"
          page={data?.page ?? requestedPage}
          pageSize={pageSize}
          total={data?.total}
          onPage={(page) => go(applied, pageSize, page, true, data?.snapshot)}
          onPageSize={(size) => go(applied, size, 1, true)}
        />
      </Card>
      {!!latest?.placement_notes?.length && (
        <details className="rounded-xl border border-slate-200 bg-white px-4 py-3.5 shadow-xs sm:px-6">
          <summary className="cursor-pointer text-sm font-semibold text-slate-950">
            Recent placement diagnostics{" "}
            <span className="ml-1 font-normal text-slate-600">({latest.placement_notes.length})</span>
          </summary>
          <ul className="mt-3 divide-y divide-slate-100 text-sm text-slate-700">
            {latest.placement_notes.map((note, index) => (
              <li key={index} className="py-2 first:pt-0 last:pb-0 [overflow-wrap:anywhere]">
                {note}
              </li>
            ))}
          </ul>
        </details>
      )}
    </Page>
  );
}
