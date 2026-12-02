import { useRef } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";

export function InviteLink({ url, onDone }: { url: string; onDone: () => void }) {
  const input = useRef<HTMLInputElement>(null);
  const { copy, status } = useClipboard();

  return (
    <div className="mb-4 space-y-3 rounded-lg bg-blue-50 p-4">
      <Field
        label="Signup link"
        hint="Send this link to one person. It expires in seven days and can be used once."
      >
        <Input
          ref={input}
          value={url}
          readOnly
          onFocus={(event) => event.currentTarget.select()}
          className="w-full font-mono"
        />
      </Field>
      <Actions>
        <Button
          onClick={() => {
            void copy(url, input.current);
          }}
        >
          {status === "copied" ? "Copied" : "Copy invite link"}
        </Button>
        <Button onClick={onDone}>Done</Button>
        <span role="status" className={muted}>
          {status === "copied"
            ? "Link copied."
            : status === "failed"
              ? "The link is selected. Copy it using your keyboard."
              : ""}
        </span>
      </Actions>
    </div>
  );
}
