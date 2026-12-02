import { useEffect, useRef } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";

import type { Secret } from "./types";

export function KeySecret({ secret, onDone }: { secret: Secret; onDone: () => void }) {
  const input = useRef<HTMLInputElement>(null);
  const { copy, status } = useClipboard();
  useEffect(() => {
    input.current?.focus();
  }, []);

  return (
    <Card title={`${secret.name} is ready`} titleId="new-key-title">
      <Notice tone="success">Copy this secret now. You can only see the full key on this screen.</Notice>
      <div className="mt-4 space-y-3">
        <Field label="New API key">
          <Input
            ref={input}
            readOnly
            value={secret.value}
            autoComplete="off"
            spellCheck={false}
            onFocus={(event) => event.currentTarget.select()}
            className="w-full font-mono"
          />
        </Field>
        <Actions>
          <Button
            variant="primary"
            onClick={() => {
              void copy(secret.value, input.current);
            }}
          >
            {status === "copied" ? "Copied" : "Copy API key"}
          </Button>
          <Button onClick={onDone}>Done</Button>
        </Actions>
        {status === "failed" && (
          <p role="status" className={muted}>
            The key is selected. Use your keyboard to copy it.
          </p>
        )}
      </div>
    </Card>
  );
}
