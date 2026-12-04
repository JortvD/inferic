import type { ReactNode } from "react";

import { Notice } from "@/components/Notice";
import type { GatewayStatus } from "@/features/gateway/types";
import { useClock } from "@/hooks/useClock";

import { Checkpointing } from "./Checkpointing";
import { EngineOverview } from "./EngineOverview";
import { GatewayOverview } from "./GatewayOverview";
import { LiveCharts } from "./LiveCharts";
import { ranges } from "./series";
import { TimeRange } from "./TimeRange";
import { useLiveMetrics } from "./useLiveMetrics";
import { WorkerOverview } from "./WorkerOverview";

export default function LiveOverview({
  status,
  details,
  state,
}: {
  status: GatewayStatus;
  details: ReactNode;
  state: ReactNode;
}) {
  const { history, error, minutes, setMinutes } = useLiveMetrics();
  const visible = history?.samples ?? [];
  const latest = visible.at(-1);
  const localTime = useClock(latest ? null : 1_000);
  const now = latest?.timestamp_ms ?? localTime;
  return (
    <>
      <WorkerOverview
        status={status}
        latest={latest}
        totals={history?.totals}
        taxPercent={history?.tax_percent}
        now={now}
        details={details}
        state={state}
      />
      <section aria-labelledby="live-overview" className="space-y-4">
        <div className="flex items-center justify-between gap-3">
          <h2 id="live-overview" className="text-lg font-semibold tracking-tight text-slate-950">
            Live overview
          </h2>
          <TimeRange minutes={minutes} setMinutes={setMinutes} options={ranges} />
        </div>
        {error && (
          <Notice tone="warning">
            {error}
            {visible.length > 0 && " Showing the last available samples."}
          </Notice>
        )}
        <LiveCharts visible={visible} history={history} />
      </section>
      <EngineOverview
        engine={latest?.worker_id === status.current_worker?.id ? latest?.worker?.engine : undefined}
        counters={history?.engine}
        timing={history?.timing}
        minutes={minutes}
      />
      <Checkpointing history={history} minutes={minutes} now={now} />
      <GatewayOverview history={history} minutes={minutes} />
    </>
  );
}
