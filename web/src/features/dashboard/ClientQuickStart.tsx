import { useEffect, useRef, useState } from "react";

import { Button } from "@/components/Button";
import type { InferenceLimits } from "@/features/gateway/types";
import { errorMessage, postJson } from "@/lib/api";

import type { clientCommands } from "./clientCommands";
import { CopyBox } from "./CopyBox";

const commandTextStyle =
  "block h-[4.75rem] w-full min-w-0 py-1.5 font-mono text-[11px] leading-4 text-slate-900";

export function ClientQuickStart({
  gateway,
  client,
}: {
  gateway: string;
  client: (typeof clientCommands)[number];
}) {
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [manual, setManual] = useState("");
  const manualInput = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    if (manual) {
      manualInput.current?.focus();
      manualInput.current?.select();
    }
  }, [manual]);

  async function copy() {
    setWorking(true);
    setError("");
    setMessage("");
    const command = manual
      ? Promise.resolve(manual)
      : postJson<{ key: unknown; inference?: InferenceLimits }>(
          `/api/keys/codex?client=${client.id}`,
          {},
        ).then(({ key, inference }) => {
          if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
          if (
            !inference ||
            !Number.isSafeInteger(inference.context_window) ||
            !Number.isSafeInteger(inference.auto_compact_token_limit)
          ) {
            throw new Error("The gateway returned invalid inference settings.");
          }
          return client.command(gateway, key, inference);
        });
    try {
      if (navigator.clipboard?.write && typeof ClipboardItem !== "undefined") {
        // Keep the clipboard write in the click gesture while the gateway generates the key.
        const text = command.then((value) => new Blob([value], { type: "text/plain" }));
        void text.catch(() => {});
        await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      } else {
        const value = await command;
        await navigator.clipboard.writeText(value);
      }
      setManual("");
      setMessage(`${client.name} command copied.`);
    } catch {
      try {
        setManual(await command);
        setError("Automatic copy failed. Copy the selected command manually.");
      } catch (problem) {
        setError(errorMessage(problem));
      }
    } finally {
      setWorking(false);
    }
  }

  return (
    <div className="space-y-1">
      <h3 className="text-xs font-medium text-slate-600">{client.name}</h3>
      <CopyBox
        buttonBelow
        label={`Copy ${client.name} command`}
        copied={!!message}
        busy={working}
        onCopy={() => void copy()}
      >
        {manual ? (
          <textarea
            ref={manualInput}
            aria-label={`${client.name} command`}
            readOnly
            value={manual}
            wrap="off"
            onFocus={(event) => event.currentTarget.select()}
            spellCheck={false}
            autoComplete="off"
            className={commandTextStyle + " resize-none overflow-auto rounded-sm bg-transparent"}
          />
        ) : (
          <pre
            aria-label={`${client.name} command preview`}
            className={commandTextStyle + " overflow-x-auto overflow-y-hidden whitespace-pre"}
            tabIndex={0}
          >
            <code className="block w-max min-w-full text-right">{client.preview(gateway)}</code>
          </pre>
        )}
      </CopyBox>
      {manual && (
        <Button
          compact
          variant="plain"
          onClick={() => {
            setManual("");
            setError("");
          }}
        >
          Hide command
        </Button>
      )}
      <p role="status" className={error ? "text-sm text-rose-700" : "sr-only"}>
        {error || message}
      </p>
    </div>
  );
}
