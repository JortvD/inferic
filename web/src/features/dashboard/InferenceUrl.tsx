import { useEffect, useRef, useState } from "react";

import { Card } from "@/components/Card";

import { CodexQuickStart } from "./CodexQuickStart";
import { CopyBox, copyTextStyle } from "./CopyBox";

export function InferenceUrl({ gateway }: { gateway: string }) {
  const chat = gateway.replace(/\/+$/, "") + "/chat/completions";

  return (
    <Card id="response-gateway" compact>
      <div className="space-y-2">
        <CopyUrl label="Inference base URL" url={gateway} />
        <CopyUrl label="Chat Completions URL" url={chat} />
        <CodexQuickStart gateway={gateway} />
      </div>
    </Card>
  );
}

function CopyUrl({ label, url }: { label: string; url: string }) {
  const [copyState, setCopyState] = useState<"ready" | "copied" | "error">("ready");
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  async function copy() {
    window.clearTimeout(timer.current);
    try {
      await navigator.clipboard.writeText(url);
      setCopyState("copied");
      timer.current = window.setTimeout(() => setCopyState("ready"), 2_000);
    } catch {
      setCopyState("error");
    }
  }

  return (
    <div className="space-y-1">
      <p className="text-xs font-medium text-slate-600">{label}</p>
      <CopyBox label={`Copy ${label}`} copied={copyState === "copied"} onCopy={() => void copy()}>
        <code className={copyTextStyle + " select-all py-1.5 [overflow-wrap:anywhere]"}>{url}</code>
      </CopyBox>
      <p role="status" className={copyState === "error" ? "text-sm text-rose-700" : "sr-only"}>
        {copyState === "error"
          ? "Could not copy the URL. Select it to copy manually."
          : copyState === "copied"
            ? `${label} copied.`
            : ""}
      </p>
    </div>
  );
}
