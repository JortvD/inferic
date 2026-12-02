import { pageUrl } from "@/lib/pagination";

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
  return pageUrl("/keys", params, pageSize, page);
}
