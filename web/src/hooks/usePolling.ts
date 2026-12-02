import { useCallback, useEffect, useRef, useState } from "react";

import { errorMessage, getJson } from "@/lib/api";

interface PollOptions {
  description: string;
  interval?: number | undefined;
  notFound?: string;
}

interface PollResult<T> {
  success?: { path: string; data: T };
  failure?: { path: string; error: string };
}

export function usePolling<T>(path: string | null, { description, interval, notFound }: PollOptions) {
  const [result, setResult] = useState<PollResult<T>>();
  const refreshCurrent = useRef<() => Promise<void>>(async () => {});
  const refresh = useCallback(() => refreshCurrent.current(), []);

  useEffect(() => {
    if (path === null) return;
    let pending: AbortController | undefined;

    async function load(replace = false) {
      if (path === null || (pending && !replace)) return;
      pending?.abort();
      const request = new AbortController();
      pending = request;
      try {
        const data = await getJson<T>(path, {
          signal: request.signal,
          description,
          ...(notFound ? { notFound } : {}),
        });
        if (!request.signal.aborted) setResult({ success: { path, data } });
      } catch (problem) {
        if (!request.signal.aborted) {
          setResult((previous) => ({
            ...previous,
            failure: { path, error: errorMessage(problem) },
          }));
        }
      } finally {
        if (pending === request) pending = undefined;
      }
    }

    refreshCurrent.current = () => load(true);
    void load();
    const timer =
      interval === undefined
        ? undefined
        : window.setInterval(() => {
            void load();
          }, interval);
    return () => {
      refreshCurrent.current = async () => {};
      pending?.abort();
      window.clearInterval(timer);
    };
  }, [description, interval, notFound, path]);

  const { success, failure } = result ?? {};
  return {
    data: success?.path === path ? success.data : undefined,
    error: failure?.path === path ? failure.error : "",
    latest: success?.data,
    refresh,
  };
}
