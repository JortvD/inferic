import { DataTable } from "@/components/DataTable";
import { Facts } from "@/components/Facts";
import { Notice } from "@/components/Notice";

import { evidenceFields } from "./evidenceFields";
import { decimal, duration, label, number, relative } from "./format";
import type { Candidate, Evidence } from "./types";

export function CandidateDetails({
  candidate: current,
  samples,
}: {
  candidate: Candidate;
  samples: Evidence[];
}) {
  function peak(field: string) {
    let peak: number | null = null;
    for (const event of samples) {
      const value = number(evidenceFields(event.data["gpu"])[field]);
      if (value !== null) peak = peak === null ? value : Math.max(peak, value);
    }
    return peak;
  }

  return (
    <div className="mt-4 space-y-4">
      {current.reason && <Notice tone="warning">{current.reason}</Notice>}
      <Facts
        rows={[
          ["Startup", duration(current.startup_ms)],
          ["Correctness", current.score.correct ? "Passed matched fixtures" : "Incomplete or failed"],
          ["Accepted draft tokens", decimal(current.accepted_draft_tokens)],
          ["Peak sampled VRAM", decimal(peak("vram_used_mib"), " MiB")],
          ["Peak sampled GPU utilization", decimal(peak("gpu_percent"), "%")],
          ["Peak sampled power", decimal(peak("power_w"), " W")],
        ]}
      />
      {!!current.score.groups.length && (
        <DataTable
          label="Baseline-relative performance"
          columns={[
            "Workload",
            "Fixtures",
            "Requests",
            "First useful Δ",
            "Throughput Δ",
            "p95 gap Δ",
            "Score Δ",
          ]}
        >
          {current.score.groups.map((g) => (
            <tr key={g.group}>
              <td>{label(g.group)}</td>
              <td>{g.fixtures}</td>
              <td>{g.requests}</td>
              <td>{relative(g.first_useful)}</td>
              <td>{relative(g.throughput)}</td>
              <td>{relative(g.stream_gap)}</td>
              <td>{relative(g.score)}</td>
            </tr>
          ))}
        </DataTable>
      )}
      {!!current.scenarios.length && (
        <DataTable
          label="Scenario results"
          columns={["Fixture", "Concurrency", "Correct", "First useful", "Decode rate", "p95 gap"]}
        >
          {current.scenarios.map((s) => (
            <tr key={s.scenario}>
              <td>{label(s.fixture)}</td>
              <td>
                {s.achieved_concurrency}/{s.concurrency}
              </td>
              <td>{s.correct ? "Passed" : "Failed"}</td>
              <td>{duration(s.first_useful_ms)}</td>
              <td>{decimal(s.decode_tokens_per_sec, " tok/s")}</td>
              <td>{duration(s.p95_gap_ms)}</td>
            </tr>
          ))}
        </DataTable>
      )}
      <div className="grid gap-3 sm:grid-cols-2">
        {(
          [
            ["Requested profile", current.requested],
            ["Effective profile", current.effective],
            ["Tokenizer verification", current.tokenizer],
          ] as const
        ).map(
          ([key, value]) =>
            value && (
              <details key={key} className="rounded-lg border border-slate-200 p-3">
                <summary className="cursor-pointer text-sm font-medium">{key}</summary>
                <pre className="mt-2 max-h-72 overflow-auto text-xs">{JSON.stringify(value, null, 2)}</pre>
              </details>
            ),
        )}
      </div>
    </div>
  );
}
