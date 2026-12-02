import { DataTable } from "@/components/DataTable";
import { link } from "@/components/styles";
import { useClock } from "@/hooks/useClock";
import { elapsed } from "@/lib/format";

import { CancelBenchmarkButton } from "./CancelBenchmarkButton";
import { date, decimal, label } from "./format";
import { RunBadge } from "./RunBadge";
import type { Run } from "./types";

export function BenchmarkRuns({ runs, onError }: { runs: Run[]; onError: (message: string) => void }) {
  const now = useClock(runs.some((run) => run.ended_ms === null) ? 3_000 : null);
  return (
    <DataTable
      label="Benchmark runs"
      columns={["Run", "Observed GPU", "Region", "Model", "Elapsed", "Coverage", "Status", "Actions"]}
    >
      {runs.map((run) => {
        const gpu = run.hardware?.gpus?.[0];
        return (
          <tr key={run.id}>
            <td>
              <a href={`/settings/benchmarks/${run.id}`} className={link}>
                {label(run.mode)}
              </a>
              <div className="whitespace-nowrap text-xs text-slate-500">{date(run.started_ms)}</div>
            </td>
            <td className="whitespace-nowrap">
              {gpu?.name ?? "Awaiting observation"}
              <div className="text-xs text-slate-500">
                {decimal(gpu?.vram_mib == null ? null : gpu.vram_mib / 1024, " GiB")}
              </div>
            </td>
            <td>{run.offer?.region ?? "—"}</td>
            <td>{run.hardware?.model ?? "—"}</td>
            <td>{elapsed((run.ended_ms ?? now) - run.started_ms)}</td>
            <td>
              {run.coverage?.attempted?.length ?? 0} attempted
              <br />
              {run.coverage?.confirmed?.length ?? 0} confirmed
            </td>
            <td>
              <RunBadge run={run} />
            </td>
            <td>
              <CancelBenchmarkButton run={run} onError={onError} />
            </td>
          </tr>
        );
      })}
    </DataTable>
  );
}
