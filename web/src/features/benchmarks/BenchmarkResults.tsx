import { Actions } from "@/components/Actions";
import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";
import { link, muted } from "@/components/styles";

import { label } from "./format";
import type { Summary } from "./types";

export function BenchmarkResults({ summary }: { summary: Summary }) {
  const { run, completeness } = summary;
  const { recommendation } = summary.ranking.results;
  return (
    <Card
      title="Results and evidence"
      titleId="benchmark-results"
      action={
        <Actions>
          {(
            [
              ["json", "Summary JSON"],
              ["csv", "Comparison CSV"],
              ["evidence", "Evidence JSONL.gz"],
            ] as const
          ).map(([format, name]) => (
            <a
              key={format}
              className={"text-sm " + link}
              href={`/api/benchmarks/${run.id}/export?format=${format}`}
            >
              {name}
            </a>
          ))}
        </Actions>
      }
    >
      <MetricTiles
        stats={[
          [
            "Balanced",
            recommendation.final
              ? recommendation.balanced === "baseline"
                ? "Baseline retained"
                : label(recommendation.balanced)
              : "Provisional",
          ],
          [
            "Best first useful output",
            recommendation.best_first_useful ? label(recommendation.best_first_useful) : "—",
          ],
          [
            "Highest throughput",
            recommendation.highest_throughput ? label(recommendation.highest_throughput) : "—",
          ],
          [
            "Best long context",
            recommendation.best_long_context ? label(recommendation.best_long_context) : "—",
          ],
        ]}
      />
      <p className={"mt-3 " + muted}>{recommendation.reason}</p>
      <p className={"mt-2 " + muted}>
        {run.coverage?.planned?.length ?? 0} planned · {run.coverage?.attempted?.length ?? 0} attempts ·{" "}
        {Object.keys(run.coverage?.skipped ?? {}).length} skipped · {run.coverage?.confirmed?.length ?? 0}{" "}
        confirmed · {run.rejected} rejected Responses requests
      </p>
      <p className={muted}>
        Last committed worker sequence {run.last_ack}.{" "}
        {completeness.restoration_verified && "Restoration verified. "}
        {completeness.unacknowledged_tail_may_be_lost && "The unacknowledged worker tail may be missing. "}
        {completeness.diagnostic_gap_markers > 0 &&
          `${completeness.diagnostic_gap_markers} diagnostic gap markers. `}
        {completeness.dropped_diagnostic_samples > 0 &&
          `${completeness.dropped_diagnostic_samples} diagnostic samples dropped.`}
      </p>
    </Card>
  );
}
