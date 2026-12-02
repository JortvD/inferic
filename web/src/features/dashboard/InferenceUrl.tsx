import { useEffect, useRef, useState } from "react";

import { Card } from "@/components/Card";

import { ClientQuickStart } from "./ClientQuickStart";
import { clientCommands } from "./clientCommands";
import { CopyBox, copyTextStyle } from "./CopyBox";

export function InferenceUrl({ gateway }: { gateway: string }) {
  const base = gateway.replace(/\/+$/, "");

  return (
    <>
      <Card id="response-gateway" title="API endpoints" titleId="inference-endpoints-title" compact>
        <div className="grid gap-3 lg:grid-cols-3">
          <CopyUrl label="Inference base URL" url={base} />
          <CopyUrl label="Chat Completions URL" url={`${base}/chat/completions`} />
          <CopyUrl label="Claude Messages URL" url={`${base}/messages`} />
        </div>
      </Card>
      <Card
        title="CLI quick start"
        titleId="inference-cli-title"
        titleAside={
          <p className="text-xs text-slate-600">
            Copy creates a new Inferic API key and includes it in the full command. The key expires after 30
            days or 24 hours of inactivity, whichever comes first.
          </p>
        }
        compact
      >
        <div className="grid items-start gap-3 lg:grid-cols-3">
          {clientCommands.map((client) => (
            <ClientQuickStart key={client.id} gateway={base} client={client} />
          ))}
        </div>
      </Card>
    </>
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
    <div className="flex flex-col gap-1">
      <p className="text-xs font-medium text-slate-600">{label}</p>
      <div className="grid grow">
        <CopyBox label={`Copy ${label}`} copied={copyState === "copied"} onCopy={() => void copy()}>
          <code className={copyTextStyle + " select-all py-1.5 [overflow-wrap:anywhere]"}>{url}</code>
        </CopyBox>
      </div>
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
