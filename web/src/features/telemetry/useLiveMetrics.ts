import { useState } from "react";

import { usePolling } from "@/hooks/usePolling";

import type { ranges } from "./series";
import type { LiveHistory } from "./types";

export function useLiveMetrics() {
  const [minutes, setMinutes] = useState<(typeof ranges)[number]>(5);
  const { data: history, error } = usePolling<LiveHistory>(`/api/metrics?minutes=${minutes}`, {
    description: "Could not load live metrics",
    interval: 2_000,
  });
  return { history, error, minutes, setMinutes };
}
