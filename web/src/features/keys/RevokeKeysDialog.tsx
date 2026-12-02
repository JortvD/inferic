import { useEffect, useId, useRef, useState } from "react";

import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { errorMessage, post } from "@/lib/api";

import { keyLabel } from "./format";
import type { ApiKey } from "./types";

export type RevokeTarget = { key: ApiKey } | { ids: string[] };

interface RevokeKeysDialogProps {
  target: RevokeTarget;
  onClose: () => void;
  onRevoked: (ids: string[]) => void;
}

export function RevokeKeysDialog({ target, onClose, onRevoked }: RevokeKeysDialogProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const descriptionId = useId();
  const [revoking, setRevoking] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
  }, []);

  const key = "key" in target ? target.key : null;
  const ids = "ids" in target ? target.ids : [target.key.id];

  async function revoke() {
    if (revoking) return;
    setRevoking(true);
    setError("");
    try {
      if (key) await post(`/api/keys/${key.id}/revoke`, {});
      else await post("/api/keys/revoke-batch", { ids });
      onRevoked(ids);
      dialog.current?.close();
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setRevoking(false);
    }
  }

  return (
    <dialog
      ref={dialog}
      role="alertdialog"
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      onClose={onClose}
      onCancel={(event) => {
        if (revoking) event.preventDefault();
      }}
      className="m-auto max-w-md rounded-xl border border-slate-200 bg-white p-5 shadow-xl backdrop:bg-slate-950/45 sm:p-6"
    >
      <h2 className="text-lg font-semibold" id={titleId}>
        {key ? "Revoke API key?" : "Revoke selected API keys?"}
      </h2>
      <p className={"mt-2 " + muted} id={descriptionId}>
        New requests using{" "}
        {key ? <strong>{keyLabel(key)}</strong> : <strong>{ids.length} selected keys</strong>} will be
        rejected immediately. Requests already accepted can finish.
      </p>
      {error && (
        <div className="mt-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
      <div className="mt-5 flex justify-end gap-2">
        <Button disabled={revoking} onClick={() => dialog.current?.close()}>
          Cancel
        </Button>
        <Button
          variant="danger"
          disabled={revoking}
          onClick={() => {
            void revoke();
          }}
        >
          {revoking ? "Revoking…" : key ? "Revoke key" : "Revoke selected"}
        </Button>
      </div>
    </dialog>
  );
}
