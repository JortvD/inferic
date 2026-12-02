import { useState } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { Select } from "@/components/Select";
import { formQuery } from "@/lib/forms";

import { labels } from "./status";
import type { WorkerPage } from "./types";

export const filterNames = ["status", "gpu", "region", "preempted", "started_from", "started_to"] as const;

export function WorkerFilters({
  applied,
  options,
  apply,
}: {
  applied: URLSearchParams;
  options: WorkerPage | undefined;
  apply: (filters: URLSearchParams) => void;
}) {
  const [error, setError] = useState("");
  const status = applied.get("status") ?? "";
  const gpu = applied.get("gpu") ?? "";
  const region = applied.get("region") ?? "";
  return (
    <form
      className="mb-4 space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        const filters = formQuery(new FormData(event.currentTarget), filterNames);
        const from = filters.get("started_from");
        const to = filters.get("started_to");
        if (from && to && from > to) {
          setError("The end date must be on or after the start date.");
          return;
        }
        setError("");
        apply(filters);
      }}
    >
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
        <Field label="Status">
          <Select name="status" defaultValue={status}>
            <option value="">All statuses</option>
            {status && !Object.hasOwn(labels, status) && <option value={status}>{status}</option>}
            {Object.entries(labels).map(([state, label]) => (
              <option key={state} value={state}>
                {label}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="GPU">
          <Select name="gpu" defaultValue={gpu}>
            <option value="">All GPUs</option>
            {gpu && !options?.gpus.some((item) => item.platform === gpu) && (
              <option key={gpu} value={gpu}>
                {gpu}
              </option>
            )}
            {options?.gpus.map((option) => (
              <option key={option.platform} value={option.platform}>
                {option.name}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Region">
          <Select name="region" defaultValue={region}>
            <option value="">All regions</option>
            {region && !options?.regions.includes(region) && (
              <option key={region} value={region}>
                {region}
              </option>
            )}
            {options?.regions.map((value) => (
              <option key={value} value={value}>
                {value}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Spot preemption">
          <Select name="preempted" defaultValue={applied.get("preempted") ?? ""}>
            <option value="">Any</option>
            <option value="true">Yes</option>
            <option value="false">No</option>
          </Select>
        </Field>
        <Field label="Started from (UTC)">
          <Input type="date" name="started_from" defaultValue={applied.get("started_from") ?? ""} />
        </Field>
        <Field label="Started to (UTC)">
          <Input type="date" name="started_to" defaultValue={applied.get("started_to") ?? ""} />
        </Field>
      </div>
      {error && <Notice tone="error">{error}</Notice>}
      <Actions>
        <Button compact type="submit">
          Apply filters
        </Button>
        <Button
          compact
          variant="plain"
          onClick={(event) => {
            event.currentTarget.form?.reset();
            setError("");
            apply(new URLSearchParams());
          }}
        >
          Clear filters
        </Button>
      </Actions>
    </form>
  );
}
