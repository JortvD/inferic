import { usePolling } from "@/hooks/usePolling";

import type { RequestPage } from "./types";

export function useRequestPage(query: string) {
  return usePolling<RequestPage>(`/api/requests?${query}`, {
    description: "Could not load requests",
    interval: 3_000,
  });
}
