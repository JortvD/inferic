import { usePolling } from "@/hooks/usePolling";

import type { Report } from "./types";

export function useCosts(days: number) {
  const { data, error, refresh } = usePolling<Report>(`/api/costs?days=${days}`, {
    description: "Could not load estimated costs",
    interval: 30_000,
  });
  return { report: data ?? null, error, refresh };
}
