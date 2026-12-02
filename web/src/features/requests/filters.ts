import { defaultPageSize } from "@/lib/pagination";

const primary = ["response_id", "started_from", "started_to", "status", "key", "recovered"];

export const advanced = [
  "worker",
  "trigger",
  "waited_for_launch",
  "min_first_output_ms",
  "min_worker_wait_ms",
  "min_attempts",
];

export const filterNames = [...primary, ...advanced];

export function requestParams(source: URLSearchParams, admin: boolean, names: string[]) {
  const params = new URLSearchParams();
  for (const name of names) {
    const value = source.get(name);
    if (value && (name !== "worker" || admin)) params.set(name, value);
  }
  return params;
}

export function requestUrl(params: URLSearchParams, pageSize: number) {
  if (pageSize !== defaultPageSize) params.set("page_size", String(pageSize));
  return params.size ? "/requests?" + params.toString() : "/requests";
}
