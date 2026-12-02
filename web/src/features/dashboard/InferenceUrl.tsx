import { useEffect, useRef, useState } from "react";

import { Card } from "@/components/Card";

import { CodexQuickStart } from "./CodexQuickStart";
import { CopyBox, copyTextStyle } from "./CopyBox";

export function InferenceUrl({ gateway }: { gateway: string }) {
  const [copyState, setCopyState] = useState<"ready" | "copied" | "error">("ready");
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  async function copy() {
    window.clearTimeout(timer.current);
    try {
      await navigator.clipboard.writeText(gateway);
      setCopyState("copied");
      timer.current = window.setTimeout(() => setCopyState("ready"), 2_000);
    } catch {
      setCopyState("error");
    }
  }
  return (
    <Card id="response-gateway" compact>
      <div className="space-y-2">
        <CopyBox label="Copy inference URL" copied={copyState === "copied"} onCopy={() => void copy()}>
          <code className={copyTextStyle + " select-all py-1.5 [overflow-wrap:anywhere]"}>{gateway}</code>
        </CopyBox>
        <p role="status" className={copyState === "error" ? "text-sm text-rose-700" : "sr-only"}>
          {copyState === "error"
            ? "Could not copy the URL. Select it to copy manually."
            : copyState === "copied"
              ? "Inference URL copied."
              : ""}
        </p>
        <CodexQuickStart gateway={gateway} />
      </div>
    </Card>
  );
}
