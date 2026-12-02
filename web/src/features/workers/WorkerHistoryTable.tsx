import { DataTable } from "@/components/DataTable";
import { link } from "@/components/styles";
import { formatPrice } from "@/lib/format";

import { timestamp } from "./format";
import type { Worker } from "./types";
import { WorkerStatus } from "./WorkerStatus";

export function WorkerHistoryTable({ workers }: { workers: Worker[] }) {
  return (
    <DataTable label="Worker history" columns={["Worker", "Region", "Status", "Launch quote", "Started"]}>
      {workers.map((worker) => (
        <tr key={worker.id}>
          <td className="whitespace-nowrap">
            <a className={link} href={"/workers/" + worker.id}>
              {worker.offer.gpu || worker.offer.platform}
              <code className="mt-0.5 block font-normal text-slate-600">{worker.id.slice(0, 8)}</code>
            </a>
          </td>
          <td>{worker.offer.region}</td>
          <td>
            <WorkerStatus state={worker.state} />
            {worker.spot_preempted && <p className="mt-1 text-xs text-slate-700">Nebius spot preemption</p>}
            {worker.state === "failed" && worker.outcome && (
              <p className="mt-1 max-w-xs truncate text-xs text-slate-700" title={worker.outcome}>
                {worker.outcome}
              </p>
            )}
          </td>
          <td className="whitespace-nowrap">{formatPrice(worker.offer.gpu_hour_microusd)} / hr</td>
          <td className="whitespace-nowrap text-slate-600">{timestamp(worker.started_at)}</td>
        </tr>
      ))}
    </DataTable>
  );
}
