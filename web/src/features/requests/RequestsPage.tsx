import { useEffect, useState } from "react";

import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { PageHeading } from "@/components/PageHeading";
import { Pagination } from "@/components/Pagination";
import { muted } from "@/components/styles";
import { useCosts } from "@/features/costs/useCosts";
import type { KeyOption } from "@/features/keys/types";
import { usePolling } from "@/hooks/usePolling";
import { navigate, useLocation } from "@/lib/navigation";
import { pageUrl, pickQuery, readPage } from "@/lib/pagination";

import { filterNames } from "./filters";
import { RequestDetails } from "./RequestDetails";
import { RequestFilters } from "./RequestFilters";
import { RequestRows } from "./RequestRows";
import { useRequestPage } from "./useRequestPage";

export default function RequestsPage({ admin }: { admin: boolean }) {
  const location = useLocation();
  const { page: requestedPage, pageSize } = readPage(location.searchParams);
  const availableFilters = admin ? filterNames : filterNames.filter((name) => name !== "worker");
  const applied = pickQuery(location.searchParams, availableFilters);
  const query = pickQuery(location.searchParams, [...availableFilters, "page", "snapshot"]);
  query.set("page_size", String(pageSize));
  const queryString = query.toString();
  const exact = applied.has("response_id");
  const { data, error } = useRequestPage(queryString);
  const costs = useCosts(1);
  const { data: keys, error: keysError } = usePolling<KeyOption[]>("/api/keys", {
    description: "Could not load API keys",
  });
  const [selection, setSelection] = useState<{ query: string; id: string | null }>();
  const selected = selection?.query === queryString ? selection.id : exact ? data?.requests[0]?.id : null;
  const detail = data?.requests.find((request) => request.id === selected);

  useEffect(() => {
    if (detail?.id && selection?.id === detail.id) {
      document.getElementById("request-detail")?.scrollIntoView({ block: "nearest", behavior: "instant" });
    }
  }, [detail?.id, selection?.id]);

  function go(page: number) {
    if (!data) return;
    const next = new URLSearchParams(applied);
    next.set("snapshot", String(data.snapshot));
    navigate(pageUrl("/requests", next, pageSize, page), { scroll: false });
  }

  return (
    <Page wide>
      <PageHeading title="Requests" />
      <Card>
        <RequestFilters
          key={applied.toString()}
          applied={applied}
          admin={admin}
          keys={keys ?? []}
          keysError={keysError}
          pageSize={pageSize}
        />
      </Card>
      <Card>
        {error && <Notice tone="error">{error}</Notice>}
        {!data && !error && <p className={muted}>Loading requests…</p>}
        {data &&
          (data.requests.length ? (
            <RequestRows
              rows={data.requests}
              turnCosts={costs.report?.turns}
              taxPercent={costs.report?.tax_percent}
              selected={selected}
              onSelect={(id) => setSelection({ query: queryString, id: selected === id ? null : id })}
            />
          ) : (
            <p className={muted} role="status">
              {applied.size ? "No requests match these filters." : "No requests yet."}
            </p>
          ))}
        <Pagination
          label="Request pages"
          item="requests"
          page={data?.page ?? requestedPage}
          pageSize={pageSize}
          total={data?.total}
          onPage={go}
          onPageSize={(size) => navigate(pageUrl("/requests", applied, size), { scroll: false })}
        />
      </Card>
      {detail && <RequestDetails detail={detail} admin={admin} />}
    </Page>
  );
}
