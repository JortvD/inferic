import { useEffect, useRef, useState } from "react";

import { Button } from "@/components/Button";
import type { InferenceLimits } from "@/features/gateway/types";
import { errorMessage, post, readJson } from "@/lib/api";

import { codexCommand } from "./codexCommand";
import { CopyBox, copyTextStyle } from "./CopyBox";

export function CodexQuickStart({ gateway }: { gateway: string }) {
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [manual, setManual] = useState("");
  const manualInput = useRef<HTMLTextAreaElement>(null);
  const preview = ["INFERIC_API_KEY=<key> \\", "  codex -m inferic …"].join("\n");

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
      : post("/api/keys/codex", {}).then(async (response) => {
          const { key, inference } = await readJson<{ key: unknown; inference?: InferenceLimits }>(response);
          if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
          if (
            !inference ||
            !Number.isSafeInteger(inference.context_window) ||
            !Number.isSafeInteger(inference.auto_compact_token_limit)
          ) {
            throw new Error("The gateway returned invalid inference settings.");
          }
          return codexCommand(gateway, key, inference);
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
      setMessage("Codex command copied.");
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
    <div className="space-y-2">
      <CopyBox label="Copy Codex command" copied={!!message} busy={working} onCopy={() => void copy()}>
        {manual ? (
          <textarea
            ref={manualInput}
            aria-label="Codex command"
            readOnly
            value={manual}
            rows={manual.split("\n").length}
            wrap="off"
            onFocus={(event) => event.currentTarget.select()}
            spellCheck={false}
            autoComplete="off"
            className={copyTextStyle + " w-full resize-none overflow-x-auto rounded-sm bg-transparent"}
          />
        ) : (
          <pre
            aria-label="Codex command preview"
            className={copyTextStyle + " whitespace-pre-wrap py-1.5 [overflow-wrap:anywhere]"}
          >
            {preview}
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
      <p className="text-xs text-slate-600">
        Copy generates a key for the full command. It expires after 30 days or 24 hours of inactivity.
      </p>
      <p role="status" className={error ? "text-sm text-rose-700" : "sr-only"}>
        {error || message}
      </p>
    </div>
  );
}
