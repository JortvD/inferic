import { formatCount } from "@/lib/format";
import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";

import { duration, formatBytes, percentage } from "./format";
import type { LiveHistory } from "./types";

export function GatewayOverview({ history, minutes }: { history: LiveHistory | undefined; minutes: number }) {
  const latest = history?.samples.at(-1);
  const gateway = latest?.gateway;
  const totals = history?.totals;
  return (
    <Card
      title="Gateway"
      titleId="gateway-stats-title"
      action={<span className="text-xs text-slate-600">Last {minutes}m</span>}
    >
      <MetricTiles
        stats={[
          [
            "Admitted",
            latest && gateway
              ? `${formatCount(latest.live_requests)} / ${formatCount(gateway.admission_limit)}`
              : "—",
          ],
          [
            "Oldest queued request",
            latest?.oldest_queued_ms != null ? duration(latest.oldest_queued_ms) : "—",
          ],
          [
            "Outcomes",
            totals
              ? `${formatCount(totals.completed)} completed · ${formatCount(totals.failed)} failed · ${formatCount(totals.incomplete)} incomplete`
              : "—",
          ],
          ["Active keys", formatCount(totals?.active_keys)],
          ["Stream reconnects", formatCount(history?.stream_reconnects)],
          [
            "Process",
            gateway
              ? `${percentage(gateway.cpu_percent)} CPU · ${gateway.resident_memory_bytes == null ? "—" : formatBytes(gateway.resident_memory_bytes)}`
              : "—",
          ],
        ]}
      />
    </Card>
  );
}
