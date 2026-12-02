import type { ReactNode } from "react";

import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";
import { link } from "@/components/styles";
import type { GatewayStatus } from "@/features/gateway/types";
import { formatCount, formatPrice } from "@/lib/format";

import { dollars, duration, percentage, usedMemory } from "./format";
import type { LiveHistory, Sample } from "./types";

export function WorkerOverview({
  status,
  latest,
  totals,
  state,
  details,
  now,
}: {
  status: GatewayStatus;
  latest: Sample | undefined;
  totals: LiveHistory["totals"];
  state: ReactNode;
  details: ReactNode;
  now: number;
}) {
  const current = status.current_worker;
  const placement =
    current?.offer ??
    (["ready", "booting", "allocating"].includes(status.worker.state) ? status.worker.placement : null);
  const sameWorker = current != null && latest?.worker_id === current.id;
  const resources = sameWorker ? latest?.worker : null;
  const spend = sameWorker ? totals?.worker_spend_microusd : null;
  const readyFor =
    current?.ready_ms != null && status.worker.state === "ready"
      ? duration(now - (current.started_at * 1000 + current.ready_ms)) + " ready"
      : "—";
  const untilIdle =
    sameWorker &&
    !status.paused &&
    status.requests === 0 &&
    !status.schedule_status.active &&
    status.worker.state === "ready" &&
    latest?.idle_deadline_ms != null
      ? Math.max(0, Math.ceil((latest.idle_deadline_ms - now) / 1000))
      : null;
  return (
    <Card title="Worker" titleId="live-worker-title" titleAside={state}>
      <MetricTiles
        stats={[
          [
            "GPU and region",
            placement ? (
              <>
                {placement.gpu} · {placement.region}
                {current && (
                  <>
                    {" "}
                    ·{" "}
                    <a className={link} href={`/workers/${current.id}`}>
                      {current.id.slice(0, 8)}
                    </a>
                  </>
                )}
              </>
            ) : (
              "—"
            ),
          ],
          [
            "Uptime and idle shutdown",
            untilIdle == null
              ? readyFor
              : `${readyFor} · stops in ${Math.floor(untilIdle / 60)}:${String(untilIdle % 60).padStart(2, "0")} if idle`,
          ],
          [
            "Estimated worker spend",
            placement ? (
              <>
                {spend != null && <>{dollars.format(spend / 1_000_000)} at </>}
                {formatPrice(placement.gpu_hour_microusd)} / GPU-hr
              </>
            ) : (
              "—"
            ),
          ],
          [
            "GPU utilization and VRAM",
            resources
              ? `${percentage(resources.gpu_percent)} util · ${usedMemory(resources.vram_used_bytes, resources.vram_total_bytes)}`
              : "—",
          ],
          [
            "Host CPU and RAM",
            resources
              ? `${percentage(resources.cpu_percent)} CPU · ${usedMemory(resources.ram_used_bytes, resources.ram_total_bytes)} RAM`
              : "—",
          ],
          [
            "Spot interruptions (24h)",
            <>
              {formatCount(totals?.spot_interruptions_24h)}
              {status.current_worker_penalty_percent != null && (
                <> · {percentage(status.current_worker_penalty_percent)} offer penalty</>
              )}
            </>,
          ],
        ]}
      />
      {details}
    </Card>
  );
}
