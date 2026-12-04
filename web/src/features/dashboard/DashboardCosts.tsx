import { useState } from "react";

import { CostPeriod } from "@/features/costs/CostPeriod";
import { CostSummary } from "@/features/costs/CostSummary";
import { useCosts } from "@/features/costs/useCosts";
import { RecentRequests } from "@/features/requests/RecentRequests";

export function DashboardCosts({ admin }: { admin: boolean }) {
  const [days, setDays] = useState(7);
  const costs = useCosts(days);
  return (
    <>
      <CostSummary {...costs} admin={admin} period={<CostPeriod days={days} choose={setDays} />} />
      <RecentRequests turnCosts={costs.report?.turns} taxPercent={costs.report?.tax_percent} />
    </>
  );
}
