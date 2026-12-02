import { useState } from "react";
import type { ReactNode } from "react";

import { errorMessage, post } from "@/lib/api";

import { Button } from "./Button";
import { Card } from "./Card";
import { Notice } from "./Notice";
import { muted } from "./styles";

export function SettingsForm({
  id,
  title,
  description,
  version = "",
  endpoint,
  payload,
  refresh,
  children,
  warning,
}: {
  id: string;
  title: string;
  description?: ReactNode;
  version?: string;
  endpoint: string;
  payload: (data: FormData) => object;
  refresh?: () => Promise<void>;
  children: ReactNode;
  warning?: string;
}) {
  // Keep the form mounted when polling updates defaults while someone is editing.
  const [editVersion, setEditVersion] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState("");

  async function save(fields: FormData) {
    if (busy) return;
    setBusy(true);
    setSaved(false);
    setError("");
    try {
      await post(endpoint, payload(fields));
      await refresh?.();
      setEditVersion(null);
      setSaved(true);
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card id={id} title={title} titleId={id + "-title"}>
      <form
        className="space-y-4"
        onChange={() => {
          setEditVersion((old) => old ?? version);
          setSaved(false);
        }}
        onSubmit={(event) => {
          event.preventDefault();
          void save(new FormData(event.currentTarget));
        }}
      >
        {description && <p className={muted}>{description}</p>}
        {warning && <Notice tone="warning">{warning}</Notice>}
        <fieldset key={editVersion ?? version} className="min-w-0 space-y-4" disabled={busy}>
          {children}
        </fieldset>
        {error && <Notice tone="error">{error}</Notice>}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-200 pt-4">
          <p role="status" className="text-sm font-medium text-emerald-800">
            {saved ? "Saved." : ""}
          </p>
          <Button type="submit" variant="primary" aria-label={`Save ${title.toLowerCase()}`} disabled={busy}>
            {busy ? "Saving…" : "Save"}
          </Button>
        </div>
      </form>
    </Card>
  );
}
