import { lazy, Suspense } from "react";

import { Card } from "@/components/Card";
import { Facts } from "@/components/Facts";
import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { PageHeading } from "@/components/PageHeading";
import { link, muted } from "@/components/styles";
import { elapsed, formatPrice } from "@/lib/format";

import { timestamp } from "./format";
import type { WorkerDetail } from "./types";
import { useWorkerHistory } from "./useWorkerHistory";
import { WorkerLog } from "./WorkerLog";
import { WorkerOutcome } from "./WorkerOutcome";
import { WorkerStatus } from "./WorkerStatus";
import { WorkerTimeline } from "./WorkerTimeline";

const WorkerResourcesCharts = lazy(() => import("@/features/telemetry/WorkerResourcesCharts"));

export default function WorkerDetails({ id }: { id: string }) {
  const { data, error } = useWorkerHistory<WorkerDetail>("/api/workers/" + encodeURIComponent(id));
  const worker = data?.worker;
  return (
    <Page>
      <div className="flex flex-wrap gap-4 text-sm">
        <a href="/workers" className={link}>
          ← All workers
        </a>
        <a href={`/requests?worker=${encodeURIComponent(id)}`} className={link}>
          View requests
        </a>
      </div>
      {error && <Notice tone="error">{error}</Notice>}
      {!worker && !error && <p className={muted}>Loading worker…</p>}
      {worker && data && (
        <>
          <PageHeading
            title={worker.offer.gpu || worker.offer.platform}
            description={
              <>
                {worker.offer.region} · <code>{worker.id.slice(0, 8)}</code>
              </>
            }
            action={<WorkerStatus state={worker.state} />}
          />
          {worker.outcome && <WorkerOutcome data={data} />}
          <Suspense fallback={<p className={muted}>Loading worker resources…</p>}>
            <WorkerResourcesCharts
              workerId={worker.id}
              active={["allocating", "booting", "ready", "draining", "releasing"].includes(worker.state)}
            />
          </Suspense>
          <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)] lg:gap-5">
            <div className="min-w-0 space-y-4">
              <WorkerTimeline key={worker.id} phases={data.phases ?? []} />
              <WorkerLog entries={data.entries} expanded={!data.phases?.length} />
            </div>
            <aside aria-label="Worker details" className="min-w-0 space-y-4">
              <Card title="Lifecycle">
                <Facts
                  rows={[
                    ["Launch requested", timestamp(worker.started_at)],
                    ["Time to ready", worker.ready_ms === null ? "—" : elapsed(worker.ready_ms)],
                    ["Resources released", timestamp(worker.ended_at)],
                  ]}
                />
              </Card>
              <Card title="Placement">
                <Facts
                  rows={[
                    ["Worker ID", <code>{worker.id}</code>],
                    ["Nebius instance", <code>{worker.instance_id ?? "—"}</code>],
                    ["Project", <code>{worker.offer.project_id}</code>],
                    ["Preset", worker.offer.preset],
                    ["Launch quote", formatPrice(worker.offer.gpu_hour_microusd) + " / GPU-hour"],
                    ["Model", worker.model],
                    ["Model revision", <code>{worker.revision}</code>],
                  ]}
                />
              </Card>
            </aside>
          </div>
        </>
      )}
    </Page>
  );
}
