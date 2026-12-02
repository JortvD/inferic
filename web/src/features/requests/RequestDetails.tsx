import { Card } from "@/components/Card";
import { muted } from "@/components/styles";

import { duration } from "./format";
import { RequestTimeline } from "./timeline/RequestTimeline";
import type { RequestTiming } from "./types";

const count = (value?: number | null) => (value == null ? "—" : value.toLocaleString());

const timingFields = [
  ["Body read", "body_read_ms"],
  ["Admission", "admission_ms"],
  ["Gateway queue", "gateway_queue_ms"],
  ["Worker wait", "worker_wait_ms"],
  ["vLLM queue", "vllm_queue_ms"],
  ["vLLM prefill", "vllm_prefill_ms"],
  ["First model token", "first_model_token_ms"],
  ["First useful output", "first_useful_output_ms"],
  ["Total time", "terminal_ms"],
  ["p95 token delivery gap", "p95_stream_gap_ms"],
  ["Last token to completion", "last_token_to_completion_ms"],
] as const;

export function RequestDetails({ detail, admin }: { detail: RequestTiming; admin: boolean }) {
  return (
    <Card
      id="request-detail"
      title="Request details"
      action={
        <span className={muted}>
          Triggered worker start ·{" "}
          {detail.triggered_worker_start == null ? "Unknown" : detail.triggered_worker_start ? "Yes" : "No"}
        </span>
      }
    >
      <RequestTimeline key={detail.id} id={detail.id} running={!detail.outcome} workerLinks={admin} />
      {detail.timing && (
        <dl className="mt-4 grid grid-cols-2 gap-3 border-t border-slate-200 pt-4 sm:grid-cols-4 lg:grid-cols-6">
          {timingFields.map(([label, field]) => (
            <div key={field}>
              <dt className="text-xs text-slate-600">{label}</dt>
              <dd className="text-sm">{duration(detail.timing?.[field])}</dd>
            </div>
          ))}
          {(
            [
              ["Prompt tokens", detail.timing.prompt_tokens],
              ["Cached tokens", detail.timing.cached_tokens],
              ["Output tokens", detail.timing.output_tokens],
              ["Reasoning tokens", detail.timing.reasoning_tokens],
              ["Delivery tokens/s", detail.timing.decode_tokens_per_second?.toFixed(1)],
            ] as const
          ).map(([label, value]) => (
            <div key={label}>
              <dt className="text-xs text-slate-600">{label}</dt>
              <dd className="text-sm">{typeof value === "string" ? value : count(value)}</dd>
            </div>
          ))}
        </dl>
      )}
    </Card>
  );
}
