import { useRef, useState } from "react";

import { errorMessage } from "@/lib/api";

/** Runs one UI action at a time, including before React has rendered the disabled controls. */
export function useAsyncAction() {
  const running = useRef(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");

  async function run(action: () => Promise<void>) {
    if (running.current) return;
    running.current = true;
    setPending(true);
    setError("");
    try {
      await action();
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      running.current = false;
      setPending(false);
    }
  }

  return { pending, error, run, clearError: () => setError("") };
}
