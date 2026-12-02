import { usePolling } from "@/hooks/usePolling";

import type { GatewayStatus } from "./types";

export function useGatewayStatus() {
  const {
    data: status,
    error: loadError,
    refresh,
  } = usePolling<GatewayStatus>("/api/status", {
    description: "Dashboard unavailable",
    interval: 2_500,
  });
  return { status, loadError, refresh };
}
