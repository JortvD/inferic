import { useState } from "react";

import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Select } from "@/components/Select";
import { SettingsForm } from "@/components/SettingsForm";
import { link, muted } from "@/components/styles";
import type { CapacitySettings, EffectiveCapacity } from "@/features/gateway/types";

import { fields } from "./layout";
import type { Refresh } from "./layout";

export function CapacityForm({ capacity, effective, refresh }: {
  capacity: CapacitySettings;
  effective: EffectiveCapacity;
  refresh: Refresh;
}) {
  const [sizing, setSizing] = useState(capacity.sizing);
  const automatic = sizing === "automatic";
  return (
    <SettingsForm
      id="request-capacity"
      title="Request capacity"
      endpoint="/api/worker/capacity"
      version={JSON.stringify(capacity)}
      refresh={refresh}
      payload={(values) => ({
        sizing,
        active_requests: Number(values.get("active_requests") ?? capacity.active_requests),
        total_requests: Number(values.get("total_requests") ?? capacity.total_requests),
        replay_memory_mib: Number(values.get("replay_memory_mib")),
        worker: {
          max_num_seqs: Number(values.get("max_num_seqs") ?? capacity.worker.max_num_seqs),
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
        <Field label="Capacity sizing">
          <Select value={sizing} onChange={(event) => setSizing(event.currentTarget.value === "manual" ? "manual" : "automatic")}>
            <option value="automatic">Automatic from KV capacity</option>
            <option value="manual">Manual</option>
          </Select>
        </Field>
        <p className={muted}>
          {effective.active_requests} active · {effective.total_requests} admitted
          {effective.kv_capacity_tokens !== null && ` · ${effective.kv_capacity_tokens.toLocaleString()} KV tokens`}
          {effective.worker_sequence_slots !== null && ` · ${effective.worker_sequence_slots} vLLM slots`}
          {effective.using_fallback && " · Using fallback sizing"}
        </p>
        <Field label="Replay memory (MiB)" hint="Shared by active and queued requests. Changes take effect when saved.">
          <Input name="replay_memory_mib" type="number" min={1} defaultValue={capacity.replay_memory_mib} required />
        </Field>
        {!automatic && (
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
        )}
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
          {!automatic && (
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
          )}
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
