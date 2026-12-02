import { useState } from "react";

import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import type { Cost } from "@/features/costs/types";

import { KeysTable } from "./KeysTable";
import { RevokeKeysDialog, type RevokeTarget } from "./RevokeKeysDialog";
import type { ApiKey } from "./types";

interface KeyResultsProps {
  admin: boolean;
  keys: ApiKey[] | undefined;
  visible: ApiKey[] | undefined;
  readError: string;
  costs: Record<string, Cost> | undefined;
  costError: string;
  tableKey: string;
  onRevoked: (ids: string[]) => void;
}

export function KeyResults({
  admin,
  keys,
  visible,
  readError,
  costs,
  costError,
  tableKey,
  onRevoked,
}: KeyResultsProps) {
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [target, setTarget] = useState<RevokeTarget>();
  const [revokeMessage, setRevokeMessage] = useState("");

  const selectedIds = new Set(
    keys?.filter((key) => key.status !== "revoked" && selected.has(key.id)).map((key) => key.id),
  );

  function toggle(ids: string[], checked: boolean) {
    const next = new Set(selectedIds);
    for (const id of ids) {
      if (checked) next.add(id);
      else next.delete(id);
    }
    setSelected(next);
  }

  function showRevoke(next: RevokeTarget) {
    setRevokeMessage("");
    setTarget(next);
  }

  return (
    <>
      {selectedIds.size > 0 && (
        <div className="mb-3 flex flex-wrap items-center gap-2 rounded-lg bg-slate-50 px-3 py-2 ring-1 ring-inset ring-slate-200">
          <span className="mr-auto text-sm font-medium" role="status">
            {selectedIds.size} selected
          </span>
          <Button compact onClick={() => setSelected(new Set())}>
            Clear selection
          </Button>
          <Button compact variant="danger-plain" onClick={() => showRevoke({ ids: [...selectedIds] })}>
            Revoke selected
          </Button>
        </div>
      )}
      {revokeMessage && (
        <div className="mb-3">
          <Notice tone="success">{revokeMessage}</Notice>
        </div>
      )}
      {readError && <Notice tone="error">{readError}</Notice>}
      {costError && (
        <div className="mb-3">
          <Notice tone="error">{costError}</Notice>
        </div>
      )}
      {!keys && !readError && <p className={muted}>Loading keys…</p>}
      {keys?.length === 0 && <p className={muted}>Generate a key to connect Codex or another API client.</p>}
      {!!keys?.length && visible?.length === 0 && <p className={muted}>No keys match these filters.</p>}
      {!!visible?.length && (
        <KeysTable
          key={tableKey}
          rows={visible}
          admin={admin}
          costs={costs}
          toggle={toggle}
          selectedIds={selectedIds}
          onRevoke={(key) => showRevoke({ key })}
        />
      )}
      {target && (
        <RevokeKeysDialog
          target={target}
          onClose={() => setTarget(undefined)}
          onRevoked={(ids) => {
            onRevoked(ids);
            toggle(ids, false);
            setRevokeMessage(ids.length === 1 ? "API key revoked." : `${ids.length} API keys revoked.`);
          }}
        />
      )}
    </>
  );
}
