import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { SettingsForm } from "@/components/SettingsForm";
import { link, muted } from "@/components/styles";
import type { CapacitySettings } from "@/features/gateway/types";

import { fields } from "./layout";
import type { Refresh } from "./layout";

export function CapacityForm({ capacity, refresh }: { capacity: CapacitySettings; refresh: Refresh }) {
  return (
    <SettingsForm
      id="request-capacity"
      title="Request capacity"
      endpoint="/api/worker/capacity"
      version={JSON.stringify(capacity)}
      refresh={refresh}
      payload={(values) => ({
        active_requests: Number(values.get("active_requests")),
        total_requests: Number(values.get("total_requests")),
        worker: {
          max_num_seqs: Number(values.get("max_num_seqs")),
          max_num_batched_tokens: Number(values.get("max_num_batched_tokens")),
          kv_cache_gib: Number(values.get("kv_cache_gib")),
        },
      })}
    >
      <fieldset className="space-y-3">
        <legend className="text-sm font-semibold">Gateway admission</legend>
        <p className={muted}>
          Takes effect when saved. Total admitted requests includes active and queued requests.
        </p>
        <div className={fields}>
          <Field label="Active requests">
            <Input
              name="active_requests"
              type="number"
              min={1}
              max={512}
              defaultValue={capacity.active_requests}
              required
            />
          </Field>
          <Field label="Total admitted requests">
            <Input
              name="total_requests"
              type="number"
              min={1}
              max={1024}
              defaultValue={capacity.total_requests}
              required
            />
          </Field>
        </div>
      </fieldset>
      <fieldset className="space-y-3">
        <legend className="text-sm font-semibold">Worker engine</legend>
        <p className={muted}>
          Takes effect on the next launch. If the KV cache change alters the context window,{" "}
          <a className={link} href="/settings?tab=worker#worker-launches">
            drain and pause the worker
          </a>{" "}
          before saving.
        </p>
        <div className={fields}>
          <Field label="Worker sequence slots">
            <Input
              name="max_num_seqs"
              type="number"
              min={1}
              max={512}
              defaultValue={capacity.worker.max_num_seqs}
              required
            />
          </Field>
          <Field label="Tokens per worker batch">
            <Input
              name="max_num_batched_tokens"
              type="number"
              min={1024}
              max={65536}
              defaultValue={capacity.worker.max_num_batched_tokens}
              required
            />
          </Field>
          <Field label="Worker KV cache (GiB)" hint="Use 0 to size the cache for the GPU.">
            <Input
              name="kv_cache_gib"
              type="number"
              min={0}
              max={512}
              defaultValue={capacity.worker.kv_cache_gib}
              required
            />
          </Field>
        </div>
      </fieldset>
    </SettingsForm>
  );
}
