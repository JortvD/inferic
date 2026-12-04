import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";
import { link, muted } from "@/components/styles";
import type { Cost } from "@/features/costs/types";

import { RequestRows } from "./RequestRows";
import { useRequestPage } from "./useRequestPage";

export function RecentRequests({
  turnCosts,
  taxPercent,
}: {
  turnCosts: Record<string, Cost> | undefined;
  taxPercent: number | null | undefined;
}) {
  const { data, error } = useRequestPage("page_size=10");
  return (
    <Card
      title="Recent requests"
      titleId="recent-requests-title"
      action={
        <a className={link + " text-sm"} href="/requests">
          View all requests
        </a>
      }
    >
      {error && <Notice tone="error">{error}</Notice>}
      {!data && !error && <p className={muted}>Loading requests…</p>}
      {data &&
        (data.requests.length ? (
          <RequestRows rows={data.requests} turnCosts={turnCosts} taxPercent={taxPercent} />
        ) : (
          <p className={muted}>Request timings will appear after the first response.</p>
        ))}
    </Card>
  );
}
