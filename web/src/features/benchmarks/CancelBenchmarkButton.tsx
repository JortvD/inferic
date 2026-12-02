import { useState } from "react";

import { Button } from "@/components/Button";
import { errorMessage, post } from "@/lib/api";

import { active } from "./format";
import type { Run } from "./types";

export function CancelBenchmarkButton({ run, onError }: { run: Run; onError: (message: string) => void }) {
  const [sending, setSending] = useState(false);
  if (!active(run)) return null;
  async function cancel() {
    setSending(true);
    try {
      await post(`/api/benchmarks/${run.id}/cancel`, {});
    } catch (error) {
      onError(errorMessage(error));
      setSending(false);
    }
  }
  return (
    <Button
      disabled={sending || run.status === "cancelling"}
      onClick={() => {
        void cancel();
      }}
    >
      {sending || run.status === "cancelling" ? "Cancelling…" : "Cancel benchmark"}
    </Button>
  );
}
