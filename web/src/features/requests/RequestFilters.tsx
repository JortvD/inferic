import { useState } from "react";

import { FilterForm } from "@/components/FilterForm";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Select } from "@/components/Select";
import { keyLabel } from "@/features/keys/format";
import type { KeyOption } from "@/features/keys/types";
import { StartDateRangeFields } from "@/components/StartDateRangeFields";
import { validateStartDates } from "@/lib/forms";
import { navigate } from "@/lib/navigation";
import { pageUrl } from "@/lib/pagination";

import { advanced, filterNames } from "./filters";

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

function validateRequestFilters(params: URLSearchParams) {
  const id = params.get("response_id");
  const worker = params.get("worker");
  if (id && !/^resp_[0-9a-f]{32}$/.test(id)) return "Enter the full response ID beginning with resp_.";
  if (worker && !uuid.test(worker)) return "Enter the full worker ID.";
  return validateStartDates(params);
}

export function RequestFilters({
  applied,
  admin,
  keys,
  keysError,
  pageSize,
}: {
  applied: URLSearchParams;
  admin: boolean;
  keys: KeyOption[];
  keysError: string;
  pageSize: number;
}) {
  const [more, setMore] = useState(() => advanced.some((name) => applied.has(name)));
  const [selectedKey, setSelectedKey] = useState(applied.get("key") ?? "");
  const input = (name: string) => ({
    name,
    defaultValue: applied.get(name) ?? "",
  });
  const bool = (name: string, unknown = false) => (
    <Select {...input(name)}>
      <option value="">All</option>
      <option value={unknown ? "yes" : "true"}>Yes</option>
      <option value={unknown ? "no" : "false"}>No</option>
      {unknown && <option value="unknown">Unknown</option>}
    </Select>
  );
  return (
    <FilterForm
      names={filterNames}
      apply={(filters) => navigate(pageUrl("/requests", filters, pageSize), { scroll: false })}
      validate={validateRequestFilters}
      readError={keysError}
      onClear={() => setSelectedKey("")}
    >
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-6">
        <Field label="Response ID">
          <Input {...input("response_id")} placeholder="resp_…" />
        </Field>
        <StartDateRangeFields filters={applied} />
        <Field label="Status">
          <Select {...input("status")}>
            <option value="">All statuses</option>
            {[
              "Running",
              "Completed",
              "Incomplete",
              "Failed",
              "Cancelled",
              "Budget blocked",
              "Gateway restarted",
            ].map((status) => (
              <option key={status} value={status.toLowerCase().replace(" ", "_")}>
                {status}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="API key">
          <Select
            name="key"
            value={selectedKey}
            onChange={(event) => setSelectedKey(event.currentTarget.value)}
          >
            <option value="">All keys</option>
            {selectedKey && !keys.some((key) => key.id === selectedKey) && (
              <option value={selectedKey}>Selected key</option>
            )}
            {keys.map((key) => (
              <option key={key.id} value={key.id}>
                {keyLabel(key)}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Recovered">{bool("recovered")}</Field>
      </div>
      <details open={more} onToggle={(event) => setMore(event.currentTarget.open)}>
        <summary className="cursor-pointer text-sm font-medium text-slate-800">More filters</summary>
        <div className="mt-3 grid gap-3 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-6">
          {admin && (
            <Field label="Worker ID">
              <Input {...input("worker")} placeholder="Full worker ID" />
            </Field>
          )}
          <Field label="Triggered worker start">{bool("trigger", true)}</Field>
          <Field label="Waited for worker launch">{bool("waited_for_launch")}</Field>
          <Field label="Min. first useful output (ms)">
            <Input type="number" min="0" max="4294967295" {...input("min_first_output_ms")} />
          </Field>
          <Field label="Min. worker wait (ms)">
            <Input type="number" min="0" max="4294967295" {...input("min_worker_wait_ms")} />
          </Field>
          <Field label="Min. worker attempts">
            <Input type="number" min="1" max="4294967295" {...input("min_attempts")} />
          </Field>
        </div>
      </details>
    </FilterForm>
  );
}
