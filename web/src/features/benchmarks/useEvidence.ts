import { useEffect, useState } from "react";

import { errorMessage, getJson } from "@/lib/api";

import type { Evidence, EvidencePage } from "./types";

const retryInterval = 3_000;

export function useEvidence(id: string, through: number) {
  const [events, setEvents] = useState<Evidence[]>([]);
  const [error, setError] = useState("");
  const cursor = events.at(-1)?.cursor ?? 0;
  const hasMore = through > cursor;
  useEffect(() => {
    if (!hasMore) return;
    const controller = new AbortController();
    let timer: number | undefined;

    function retry() {
      timer = window.setTimeout(() => {
        void more();
      }, retryInterval);
    }

    async function more() {
      try {
        const path = `/api/benchmarks/${id}/events?after=${cursor}&limit=500`;
        const page = await getJson<EvidencePage>(path, {
          signal: controller.signal,
          description: "Could not load evidence",
        });
        if (controller.signal.aborted) return;
        setError("");
        const fresh = page.events.filter((event) => event.cursor > cursor);
        if (fresh.length === 0) {
          retry();
          return;
        }
        setEvents((old) => [...old, ...fresh]);
      } catch (error) {
        if (!controller.signal.aborted) {
          setError(errorMessage(error));
          retry();
        }
      }
    }
    void more();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [id, hasMore, cursor]);
  return { events, error };
}
