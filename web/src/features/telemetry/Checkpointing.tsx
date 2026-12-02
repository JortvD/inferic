import { formatCount } from "@/lib/format";
import { Card } from "@/components/Card";
import { MetricTiles } from "@/components/MetricTiles";
import { link, muted } from "@/components/styles";

import { formatBytes, rate, duration } from "./format";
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
  const checkpoint = history?.checkpoint;
  const totals = history?.samples.reduce(
    (total, sample) => ({
      batches: total.batches + sample.confirmed_checkpoint_batches,
      bytes: total.bytes + sample.confirmed_checkpoint_bytes,
      peak: Math.max(total.peak, sample.worker_checkpoint_peak_bytes ?? 0),
    }),
    { batches: 0, bytes: 0, peak: checkpoint?.peak_buffer_bytes ?? 0 },
  );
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
            "Buffered",
            latest && totals
              ? `Worker ${latest.worker_checkpoint_buffer_bytes == null ? "—" : formatBytes(latest.worker_checkpoint_buffer_bytes)} (peak ${formatBytes(totals.peak)}) · gateway ${formatBytes(latest.pending_checkpoint_bytes)}`
              : "—",
          ],
          [
            "Inference stalled by checkpointing",
            checkpoint ? formatCount(checkpoint.credit_wait_ms) + " ms" : "—",
          ],
          [
            "Upload",
            checkpoint
              ? `${checkpoint.batches ? rate.format(checkpoint.upload_ms / checkpoint.batches) + " ms average" : "—"} · ${formatCount(checkpoint.retries)} retries`
              : "—",
          ],
          [
            "Confirmed",
            totals ? `${formatCount(totals.batches)} batches · ${formatBytes(totals.bytes)}` : "—",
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
