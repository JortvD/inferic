import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";

import { count, percentage, rate } from "./format";
import type { EngineCounters, EngineResources, LiveHistory } from "./types";

export function EngineOverview({
  engine,
  counters,
  timing,
  minutes,
}: {
  engine: EngineResources | undefined;
  counters: EngineCounters | undefined;
  timing: LiveHistory["timing"];
  minutes: number;
}) {
  const accepted = counters?.accepted_tokens;
  const drafted = counters?.draft_tokens;
  const steps = counters?.drafts;
  const acceptance = accepted != null && drafted ? (accepted / drafted) * 100 : null;
  const tokensPerStep = accepted != null && steps ? 1 + accepted / steps : null;
  const millis = (value: number | null | undefined) => (value == null ? "—" : rate.format(value) + " ms");
  return (
    <Card
      title="vLLM"
      titleId="live-engine-title"
      action={<span className="text-xs text-slate-600">Last {minutes}m</span>}
    >
      <MetricTiles
        stats={[
          [
            "MTP acceptance",
            tokensPerStep == null
              ? percentage(acceptance)
              : `${percentage(acceptance)} · ${rate.format(tokensPerStep)} tokens/step`,
          ],
          [
            "Engine batch",
            engine?.running != null || engine?.waiting != null
              ? `${count(engine?.running)} running · ${count(engine?.waiting)} waiting · max ${count(engine?.max_num_seqs)}`
              : "—",
          ],
          [
            "KV capacity",
            engine?.kv_capacity_tokens != null ? count(engine.kv_capacity_tokens) + " tokens" : "—",
          ],
          ["Engine preemptions", count(counters?.preemptions)],
          ["Queue / prefill p95", `${millis(timing?.queue_p95_ms)} / ${millis(timing?.prefill_p95_ms)}`],
          [
            "Finish reasons",
            counters?.finish_stop == null && counters?.finish_length == null && counters?.finish_abort == null
              ? "—"
              : `${count(counters.finish_stop)} stop · ${count(counters.finish_length)} length · ${count(counters.finish_abort)} abort`,
          ],
        ]}
      />
    </Card>
  );
}
