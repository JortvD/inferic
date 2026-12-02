import { Field } from "./Field";
import { Input } from "./Input";

export function StartDateRangeFields({ filters }: { filters: URLSearchParams }) {
  return (
    <>
      <Field label="Started from (UTC)">
        <Input type="date" name="started_from" defaultValue={filters.get("started_from") ?? ""} />
      </Field>
      <Field label="Started to (UTC)">
        <Input type="date" name="started_to" defaultValue={filters.get("started_to") ?? ""} />
      </Field>
    </>
  );
}
