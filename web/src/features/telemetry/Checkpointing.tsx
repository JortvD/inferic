import { formatCount } from "@/lib/format";
import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";
import { link, muted } from "@/components/styles";

import { formatBytes, duration, usedMemory } from "./format";
import type { LiveHistory } from "./types";

function relativeTime(at: number | null | undefined, now: number) {
  if (at == null) return "—";
  return (
    <time dateTime={new Date(at * 1000).toISOString()} title={new Date(at * 1000).toLocaleString()}>
      {duration(now - at * 1000)} ago
    </time>
  );
}

export function Checkpointing({
  history,
  minutes,
  now,
}: {
  history: LiveHistory | undefined;
  minutes: number;
  now: number;
}) {
  const latest = history?.samples.at(-1);
  const operations = latest?.checkpoint_operations;
  const gateway = latest?.gateway;
  const uploaded = history?.samples.reduce((total, sample) => total + sample.confirmed_checkpoint_bytes, 0);
  const recovered = history?.totals?.recovered_24h;
  const handoff = latest?.gpu_checkpoint_handoff;
  return (
    <Card
      title="Checkpointing"
      titleId="checkpointing-title"
      action={<span className="text-xs text-slate-600">Last {minutes}m</span>}
    >
      <MetricTiles
        stats={[
          [
            "Gateway replay memory",
            usedMemory(gateway?.replay_memory_bytes, gateway?.replay_memory_limit_bytes),
          ],
          [
            "Streams that lost recovery eligibility",
            gateway ? formatCount(gateway.replay_memory_exhausted_streams) : "—",
          ],
          [
            "GPU cache uploaded",
            uploaded == null ? "—" : formatBytes(uploaded),
          ],
          [
            "Last confirmed / last failure",
            latest ? (
              <>
                {relativeTime(latest.checkpoint_confirmed_at, now)} ·{" "}
                {latest.checkpoint_failed_at == null
                  ? "None"
                  : relativeTime(latest.checkpoint_failed_at, now)}
              </>
            ) : (
              "—"
            ),
          ],
          [
            "Recovered requests (24h)",
            recovered == null ? (
              "—"
            ) : (
              <a className={link} href="/requests?recovered=true">
                {formatCount(recovered)}
              </a>
            ),
          ],
        ]}
      />
      {operations && (
        <div className="mt-4">
          <h3 className="text-sm font-semibold">GPU cache operations since gateway start</h3>
          <MetricTiles
            stats={([["put", "PUT · Class A"], ["delete", "DELETE · Class A"], ["get", "GET · Class B"]] as const)
              .map(([key, label]) => {
                const { attempts, succeeded, failed } = operations[key];
                return [label, `${formatCount(attempts)} attempts · ${formatCount(succeeded)} succeeded · ${formatCount(failed)} failed`];
              })}
          />
        </div>
      )}
      {handoff && (
        <p className={"mt-3 " + muted}>
          GPU cache handoff for{" "}
          <a className={link} href={`/workers/${handoff.worker_id}`}>
            {handoff.worker_id.slice(0, 8)}
          </a>
          {" · "}
          {handoff.saved ? "Snapshot saved" : "No snapshot saved"}
          {" · "}
          {relativeTime(handoff.at, now)}
        </p>
      )}
    </Card>
  );
}
