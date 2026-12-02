import { useState } from "react";

export function useClipboard() {
  const [status, setStatus] = useState<"idle" | "copied" | "failed">("idle");

  async function copy(value: string, fallback?: HTMLInputElement | HTMLTextAreaElement | null) {
    try {
      await navigator.clipboard.writeText(value);
      setStatus("copied");
    } catch {
      fallback?.focus();
      fallback?.select();
      setStatus("failed");
    }
  }

  return { copy, status };
}
