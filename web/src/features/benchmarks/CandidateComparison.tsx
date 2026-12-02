import { useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { Field } from "@/components/Field";
import { Select } from "@/components/Select";
import { link } from "@/components/styles";

import { CandidateDetails } from "./CandidateDetails";
import { decimal, duration, label, relative } from "./format";
import type { Candidate, CandidateSelection, Evidence } from "./types";

export function CandidateComparison({
  candidates,
  selected,
  clearable,
  samples,
  workload,
  concurrency,
  setWorkload,
  setConcurrency,
  choose,
}: {
  candidates: Candidate[];
  selected: CandidateSelection | null;
  clearable: boolean;
  samples: Evidence[];
  workload: string;
  concurrency: string;
  setWorkload: (value: string) => void;
  setConcurrency: (value: string) => void;
  choose: (candidate: CandidateSelection | null) => void;
}) {
  const [sort, setSort] = useState<"score" | "latency" | "throughput" | "gap">("score");
  const current = candidates.find(
    (candidate) => candidate.id === selected?.id && candidate.phase === selected?.phase,
  );
  const sortNumber = (candidate: Candidate) =>
    sort === "score"
      ? -(candidate.score.balanced ?? -Infinity)
      : sort === "throughput"
        ? -(candidate.throughput_tokens_per_sec ?? -Infinity)
        : ((sort === "latency" ? candidate.first_useful_ms : candidate.p95_gap_ms) ?? Infinity);
  const sorted = [...candidates].sort(
    (a, b) => sortNumber(a) - sortNumber(b) || a.phase.localeCompare(b.phase) || a.id.localeCompare(b.id),
  );
  return (
    <Card
      title="Candidate comparison"
      titleId="benchmark-comparison"
      action={
        clearable ? (
          <Button compact onClick={() => choose(null)}>
            Clear selection
          </Button>
        ) : undefined
      }
    >
      <div className="mb-4 flex flex-wrap items-end gap-3">
        <Field label="Workload">
          <Select value={workload} onChange={(e) => setWorkload(e.target.value)}>
            <option value="">All workloads</option>
            {["solo", "concurrent", "long_context"].map((group) => (
              <option key={group} value={group}>
                {label(group)}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Concurrency">
          <Select value={concurrency} onChange={(e) => setConcurrency(e.target.value)}>
            <option value="">All concurrencies</option>
            {[1, 2, 4].map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Sort by">
          <Select value={sort} onChange={(e) => setSort(e.target.value as typeof sort)}>
            <option value="score">Balanced score</option>
            <option value="latency">First useful output</option>
            <option value="throughput">Throughput</option>
            <option value="gap">p95 stream gap</option>
          </Select>
        </Field>
      </div>
      <DataTable
        label="Candidate comparison"
        columns={[
          "Candidate",
          "Phase",
          "Outcome",
          "Requests",
          "First useful",
          "Decode rate",
          "p95 gap",
          "Balanced Δ",
        ]}
      >
        {sorted.map((candidate) => (
          <tr key={candidate.phase + candidate.id} className={current === candidate ? "bg-blue-50" : ""}>
            <td>
              <button
                type="button"
                className={link}
                aria-pressed={current === candidate}
                onClick={() => choose({ id: candidate.id, phase: candidate.phase })}
              >
                {label(candidate.id)}
              </button>
            </td>
            <td>
              {label(candidate.phase)}
              {candidate.phase === "screen" && <div className="text-xs text-slate-500">Provisional</div>}
            </td>
            <td>{candidate.eligible ? "Eligible" : label(candidate.outcome ?? "collecting")}</td>
            <td>{candidate.requests}</td>
            <td>{duration(candidate.first_useful_ms)}</td>
            <td>{decimal(candidate.throughput_tokens_per_sec, " tok/s")}</td>
            <td>{duration(candidate.p95_gap_ms)}</td>
            <td>{relative(candidate.score.balanced)}</td>
          </tr>
        ))}
      </DataTable>
      {current && <CandidateDetails candidate={current} samples={samples} />}
    </Card>
  );
}
