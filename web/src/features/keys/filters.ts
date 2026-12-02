import { defaultPageSize } from "@/lib/pagination";

import type { KeyStatus } from "./types";

export const administratorOwner = "~admin";

export type StatusFilter = KeyStatus | "all";

export function readStatus(status: string | null): StatusFilter {
  return status === "active" || status === "expired" || status === "revoked" ? status : "all";
}

export function keysUrl(owner: string, status: StatusFilter, page: number, pageSize: number) {
  const params = new URLSearchParams();
  if (owner) params.set("owner", owner);
  if (status !== "all") params.set("status", status);
  if (pageSize !== defaultPageSize) params.set("page_size", String(pageSize));
  if (page !== 1) params.set("page", String(page));
  return params.size ? `/keys?${params}` : "/keys";
}
