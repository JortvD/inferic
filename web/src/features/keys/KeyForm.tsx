import { useState } from "react";
import type { FormEvent } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { Select } from "@/components/Select";
import { errorMessage, post, readJson } from "@/lib/api";
import { formText } from "@/lib/forms";

import type { Secret } from "./types";

const day = 86_400;

function localDate(value: number) {
  const date = new Date(value * 1000);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 19);
}

export function KeyForm({ close, onSaved }: { close: () => void; onSaved: (value: Secret) => void }) {
  const [initialDate] = useState(() => localDate(Date.now() / 1000 + 30 * day));
  const [expiry, setExpiry] = useState("30");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (pending) return;
    const values = new FormData(event.currentTarget);
    const name = formText(values, "name").trim();
    const expires_at =
      expiry === "never"
        ? null
        : expiry === "custom"
          ? Math.floor(new Date(formText(values, "date")).getTime() / 1000)
          : Math.floor(Date.now() / 1000) + Number(expiry) * day;
    if (
      expires_at !== null &&
      (!Number.isFinite(expires_at) || expires_at <= Math.floor(Date.now() / 1000))
    ) {
      setError("Choose a future expiry date.");
      return;
    }
    setPending(true);
    setError("");
    try {
      const response = await post("/api/keys", {
        name,
        expires_at,
        revoke_on_inactive: values.has("revoke_on_inactive"),
      });
      const { key } = await readJson<{ key: unknown }>(response);
      if (typeof key !== "string" || !key) throw new Error("The gateway returned no key.");
      onSaved({ name, value: key });
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setPending(false);
    }
  }

  return (
    <Card title="Generate API key">
      <form className="space-y-4" onSubmit={(event) => void submit(event)}>
        <div className="grid items-start gap-3 sm:grid-cols-2">
          <Field label="Key name">
            <Input
              name="name"
              autoComplete="off"
              placeholder="e.g. Codex on laptop"
              maxLength={80}
              required
              autoFocus
            />
          </Field>
          <Field label="Expiry">
            <Select value={expiry} onChange={(event) => setExpiry(event.target.value)}>
              <option value="7">In 7 days</option>
              <option value="30">In 30 days</option>
              <option value="90">In 90 days</option>
              <option value="custom">Custom date and time</option>
              <option value="never">Never expires</option>
            </Select>
          </Field>
          {expiry === "custom" && (
            <Field label="Expires at" hint="Uses your local time.">
              <Input name="date" type="datetime-local" step={1} required defaultValue={initialDate} />
            </Field>
          )}
        </div>
        <label className="flex items-center gap-2 text-sm text-slate-700">
          <input type="checkbox" name="revoke_on_inactive" /> Revoke after 24 hours of inactivity
        </label>
        {error && <Notice tone="error">{error}</Notice>}
        <Actions>
          <Button variant="primary" type="submit" disabled={pending}>
            {pending ? "Saving…" : "Generate key"}
          </Button>
          <Button disabled={pending} onClick={close}>
            Cancel
          </Button>
        </Actions>
      </form>
    </Card>
  );
}
