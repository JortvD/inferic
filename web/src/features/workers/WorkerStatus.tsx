import { Badge } from "@/components/Badge";

import { labels } from "./status";

export function WorkerStatus({ state }: { state: string }) {
  const tone =
    state === "ready"
      ? "success"
      : state === "failed"
        ? "error"
        : state === "released"
          ? "neutral"
          : "active";
  return <Badge tone={tone}>{labels[state] ?? state}</Badge>;
}
