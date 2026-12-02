import { useState } from "react";

import { Button } from "@/components/Button";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { Select } from "@/components/Select";
import { keyLabel } from "@/features/keys/format";
import type { KeyOption } from "@/features/keys/types";
import { formQuery } from "@/lib/forms";
import { navigate } from "@/lib/navigation";

import { advanced, filterNames, requestUrl } from "./filters";

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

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
  const [error, setError] = useState("");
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
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        const params = formQuery(new FormData(event.currentTarget), filterNames);
        const id = params.get("response_id");
        const worker = params.get("worker");
        const from = params.get("started_from");
        const to = params.get("started_to");
        const message =
          id && !/^resp_[0-9a-f]{32}$/.test(id)
            ? "Enter the full response ID beginning with resp_."
            : worker && !uuid.test(worker)
              ? "Enter the full worker ID."
              : from && to && from > to
                ? "The end date must be on or after the start date."
                : "";
        setError(message);
        if (!message) navigate(requestUrl(params, pageSize), { scroll: false });
      }}
    >
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-6">
        <Field label="Response ID">
          <Input {...input("response_id")} placeholder="resp_…" />
        </Field>
        <Field label="Started from (UTC)">
          <Input type="date" {...input("started_from")} />
        </Field>
        <Field label="Started to (UTC)">
          <Input type="date" {...input("started_to")} />
        </Field>
        <Field label="Status">
          <Select {...input("status")}>
            <option value="">All statuses</option>
            {["Running", "Completed", "Incomplete", "Failed", "Cancelled", "Gateway restarted"].map(
              (status) => (
                <option key={status} value={status.toLowerCase().replace(" ", "_")}>
                  {status}
                </option>
              ),
            )}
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
      {(error || keysError) && <Notice tone="error">{error || keysError}</Notice>}
      <div className="flex items-center gap-2">
        <Button type="submit" variant="primary">
          Apply filters
        </Button>
        <Button
          type="reset"
          variant="plain"
          onClick={(event) => {
            event.preventDefault();
            event.currentTarget.form?.reset();
            setError("");
            setSelectedKey("");
            navigate(requestUrl(new URLSearchParams(), pageSize), { scroll: false });
          }}
        >
          Clear filters
        </Button>
      </div>
    </form>
  );
}
