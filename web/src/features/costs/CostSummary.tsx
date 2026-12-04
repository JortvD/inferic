import type { ReactNode } from "react";

import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";
import { Notice } from "@/components/Notice";

import { CostValue, TokenCostValue } from "./CostValue";
import { taxLabel, type Report } from "./types";

export function CostSummary({
  report,
  error,
  admin,
  period,
}: {
  report: Report | null;
  error: string;
  admin: boolean;
  period: ReactNode;
}) {
  return (
    <Card
      title={
        report ? `Estimated inference costs (${taxLabel(report.tax_percent)})` : "Estimated inference costs"
      }
      action={period}
    >
      {error && <Notice tone="error">{error}</Notice>}
      {report && (
        <MetricTiles
          stats={[
            ["Period spend", <CostValue value={report.inference} />],
            ["Completed turns", report.inference.completed.toLocaleString()],
            ["Cost per completed turn", <CostValue value={report.inference} perTurn />],
            ["Cost per 1M input tokens", <TokenCostValue value={report.input_tokens} />],
            ["Cost per 1M output tokens", <TokenCostValue value={report.output_tokens} />],
            ...(admin ? [["Unallocated spend", <CostValue value={report.unallocated} />] as const] : []),
          ]}
        />
      )}
    </Card>
  );
}
