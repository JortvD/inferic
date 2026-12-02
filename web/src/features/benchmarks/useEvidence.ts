import { useEffect, useState } from "react";

import { errorMessage, getJson } from "@/lib/api";

import type { Evidence, EvidencePage } from "./types";

export function useEvidence(id: string, through: number) {
  const [events, setEvents] = useState<Evidence[]>([]);
  const [error, setError] = useState("");
  const cursor = events.at(-1)?.cursor ?? 0;
  useEffect(() => {
    if (through <= cursor) return;
    const controller = new AbortController();
    async function more() {
      try {
        const path = `/api/benchmarks/${id}/events?after=${cursor}&limit=500`;
        const page = await getJson<EvidencePage>(path, {
          signal: controller.signal,
          description: "Could not load evidence",
        });
        if (controller.signal.aborted) return;
        setEvents((old) => [
          ...old,
          ...page.events.filter((event) => event.cursor > (old.at(-1)?.cursor ?? 0)),
        ]);
        setError("");
      } catch (error) {
        if (!controller.signal.aborted) setError(errorMessage(error));
      }
    }
    void more();
    return () => controller.abort();
  }, [id, through, cursor]);
  return { events, error };
}
