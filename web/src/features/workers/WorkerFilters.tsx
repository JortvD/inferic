import { FilterForm } from "@/components/FilterForm";
import { Field } from "@/components/Field";
import { Select } from "@/components/Select";
import { StartDateRangeFields } from "@/components/StartDateRangeFields";
import { validateStartDates } from "@/lib/forms";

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
  const status = applied.get("status") ?? "";
  const gpu = applied.get("gpu") ?? "";
  const region = applied.get("region") ?? "";
  return (
    <FilterForm compact names={filterNames} apply={apply} validate={validateStartDates}>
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
        <StartDateRangeFields filters={applied} />
      </div>
    </FilterForm>
  );
}
