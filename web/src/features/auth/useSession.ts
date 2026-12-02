import { useEffect, useState } from "react";

import { ApiError, errorMessage, getJson, sessionExpiredEvent } from "@/lib/api";

import type { Session } from "./session";

export function useSession() {
  const [session, setSession] = useState<Session | null>();
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    let pending: AbortController | undefined;
    function expired() {
      pending?.abort();
      pending = undefined;
      setSession(null);
      setError("");
    }

    async function refresh() {
      if (pending) return;
      const request = new AbortController();
      pending = request;
      try {
        const user = await getJson<Session>("/api/auth/session", {
          signal: request.signal,
          description: "Could not check your session",
        });
        if (!request.signal.aborted) {
          setSession(user);
          setError("");
        }
      } catch (error) {
        if (request.signal.aborted) return;
        if (error instanceof ApiError && error.status === 401) expired();
        else setError(errorMessage(error));
      } finally {
        if (pending === request) pending = undefined;
      }
    }
    void refresh();
    const poll = () => {
      void refresh();
    };
    const timer = window.setInterval(poll, 30_000);
    window.addEventListener("focus", poll);
    window.addEventListener(sessionExpiredEvent, expired);
    return () => {
      pending?.abort();
      window.clearInterval(timer);
      window.removeEventListener("focus", poll);
      window.removeEventListener(sessionExpiredEvent, expired);
    };
  }, [retry]);

  return {
    session,
    error,
    retry: () => {
      setError("");
      setRetry((previous) => previous + 1);
    },
  };
}
