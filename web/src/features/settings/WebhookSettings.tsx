import { useRef, useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useAsyncAction } from "@/hooks/useAsyncAction";
import { useClipboard } from "@/hooks/useClipboard";
import { usePolling } from "@/hooks/usePolling";
import { apiFetch, post, postJson } from "@/lib/api";
import { formText } from "@/lib/forms";

const groups = [
  [
    "Spending",
    [
      ["daily_budget_warning", "Daily spending at 80%"],
      ["daily_budget_reached", "Daily limit reached"],
      ["monthly_budget_warning", "Monthly spending at 80%"],
      ["monthly_budget_reached", "Monthly limit reached"],
      ["inference_unblocked", "Inference unblocked"],
      ["spending_limits_changed", "Limits changed"],
      ["spend_estimate_degraded", "Estimate coverage degraded"],
      ["spend_estimate_restored", "Estimate coverage restored"],
    ],
  ],
  [
    "Workers",
    [
      ["worker_ready", "Worker ready"],
      ["worker_stopped", "Worker stopped"],
      ["spot_interruption", "Spot interruption confirmed"],
      ["provisioning_failed", "Provisioning failed"],
      ["worker_lost", "Worker lost unexpectedly"],
      ["worker_shutdown_failed", "Shutdown cleanup overdue"],
      ["worker_unavailable", "Serving capacity unavailable"],
      ["worker_capacity_restored", "Serving capacity restored"],
    ],
  ],
  [
    "Checkpoint and inference health",
    [
      ["checkpoint_save_failed", "Checkpoint save failed"],
      ["checkpoint_restore_failed", "Checkpoint restore failed"],
      ["inference_errors_elevated", "Inference errors elevated"],
      ["inference_errors_recovered", "Inference errors recovered"],
    ],
  ],
] as const;

type Destination = {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  events: string[];
  last_result: string | null;
  last_attempt_ms: number | null;
};
type Secret = { id: string; secret: string };
const endpoint = "/api/webhooks";
const defaultEvents = ["daily_budget_reached", "monthly_budget_reached"];

function SigningSecret({ value, dismiss }: { value: string; dismiss: () => void }) {
  const input = useRef<HTMLInputElement>(null);
  const clipboard = useClipboard();
  return (
    <Notice title="Webhook signing secret">
      <p>Copy this secret into your receiver. Inferic shows it once.</p>
      <div className="flex flex-wrap gap-2">
        <Input
          ref={input}
          className="min-w-0 flex-1 font-mono"
          aria-label="Signing secret"
          readOnly
          value={value}
        />
        <Button onClick={() => void clipboard.copy(value, input.current)}>
          {clipboard.status === "copied" ? "Copied" : "Copy"}
        </Button>
        <Button onClick={dismiss}>Dismiss</Button>
      </div>
    </Notice>
  );
}

function DestinationForm({
  destination,
  refresh,
  onSecret,
  onClose,
}: {
  destination?: Destination;
  refresh: () => Promise<void>;
  onSecret: (secret: Secret) => void;
  onClose: () => void;
}) {
  const { pending, error, run } = useAsyncAction();

  function save(fields: FormData) {
    const payload = {
      name: formText(fields, "name"),
      url: formText(fields, "url"),
      enabled: fields.has("enabled"),
      events: fields.getAll("events"),
    };
    void run(async () => {
      if (destination) {
        await post(`${endpoint}/${destination.id}`, payload);
      } else {
        onSecret(await postJson<Secret>(endpoint, payload));
      }
      await refresh();
      onClose();
    });
  }

  return (
    <Card title={destination ? "Edit webhook" : "Add webhook"}>
      <form
        className="space-y-4"
        onSubmit={(event) => {
          event.preventDefault();
          save(new FormData(event.currentTarget));
        }}
      >
        <fieldset className="min-w-0 space-y-4" disabled={pending}>
          <div className="grid gap-4 sm:grid-cols-2">
            <Field label="Name">
              <Input name="name" required maxLength={80} defaultValue={destination?.name} />
            </Field>
            <Field label="Public HTTPS URL">
              <Input
                name="url"
                required
                type="url"
                maxLength={2048}
                defaultValue={destination?.url}
                autoComplete="off"
              />
            </Field>
          </div>
          <label className="flex items-center gap-2 text-sm text-slate-800">
            <input name="enabled" type="checkbox" defaultChecked={destination?.enabled ?? true} />
            Enabled
          </label>
          {groups.map(([group, events]) => (
            <fieldset key={group} className="grid gap-2 sm:grid-cols-2">
              <legend className="mb-2 text-sm font-semibold text-slate-900">{group}</legend>
              {events.map(([id, label]) => (
                <label key={id} className="flex items-center gap-2 text-sm text-slate-800">
                  <input
                    name="events"
                    type="checkbox"
                    value={id}
                    defaultChecked={(destination?.events ?? defaultEvents).includes(id)}
                  />
                  {label}
                </label>
              ))}
            </fieldset>
          ))}
        </fieldset>
        {error && <Notice tone="error">{error}</Notice>}
        <div className="flex flex-wrap gap-2">
          <Button type="submit" variant="primary" disabled={pending}>
            {pending ? "Saving…" : "Save webhook"}
          </Button>
          <Button disabled={pending} onClick={onClose}>
            Cancel
          </Button>
        </div>
      </form>
    </Card>
  );
}

export default function WebhookSettings() {
  const { data, error, refresh } = usePolling<Destination[]>(endpoint, {
    description: "Could not load webhooks",
    interval: 5000,
  });
  const action = useAsyncAction();
  const [editing, setEditing] = useState<string>();
  const [secret, setSecret] = useState<Secret>();
  const [confirmation, setConfirmation] = useState<{ item: Destination; operation: "rotate" | "remove" }>();
  const current = data?.find((item) => item.id === editing);

  function change({ item, operation }: NonNullable<typeof confirmation>) {
    void action.run(async () => {
      if (operation === "rotate") {
        setSecret(await postJson<Secret>(`${endpoint}/${item.id}/rotate`, {}));
      } else {
        const result = await apiFetch(`${endpoint}/${item.id}`, { method: "DELETE" });
        if (!result.ok) throw new Error(`Could not delete the webhook (HTTP ${result.status}).`);
        setSecret((shown) => (shown?.id === item.id ? undefined : shown));
      }
      setConfirmation(undefined);
      await refresh();
    });
  }

  return (
    <div className="space-y-4">
      {(error || action.error) && <Notice tone="error">{error || action.error}</Notice>}
      {secret && (
        <SigningSecret key={secret.secret} value={secret.secret} dismiss={() => setSecret(undefined)} />
      )}
      {confirmation && (
        <Notice
          tone="warning"
          title={confirmation.operation === "rotate" ? "Rotate signing secret?" : "Delete this webhook?"}
        >
          <p>
            {confirmation.operation === "rotate"
              ? `Update the receiver for ${confirmation.item.name} with the new secret to verify future attempts.`
              : `Delete ${confirmation.item.name} and discard its queued deliveries.`}
          </p>
          <div className="flex gap-2">
            <Button variant="danger" disabled={action.pending} onClick={() => change(confirmation)}>
              {confirmation.operation === "rotate" ? "Rotate secret" : "Delete webhook"}
            </Button>
            <Button
              disabled={action.pending}
              onClick={() => {
                setConfirmation(undefined);
                action.clearError();
              }}
            >
              Cancel
            </Button>
          </div>
        </Notice>
      )}
      <Card
        title="Webhook destinations"
        action={
          <Button
            variant="primary"
            disabled={!data || editing !== undefined || !!confirmation}
            onClick={() => setEditing("new")}
          >
            Add webhook
          </Button>
        }
      >
        {!data && !error && <p className={muted}>Loading webhook destinations…</p>}
        {data?.length === 0 && <p className={muted}>No webhook destinations configured.</p>}
        {data && data.length > 0 && (
          <ul className="divide-y divide-slate-200">
            {data.map((item) => (
              <li
                key={item.id}
                className="flex flex-wrap items-center justify-between gap-3 py-3 first:pt-0 last:pb-0"
              >
                <div className="min-w-0 space-y-1">
                  <p className="text-sm font-semibold text-slate-900">{item.name}</p>
                  <p className={muted}>
                    {item.enabled ? "Enabled" : "Disabled"} · {item.events.length} subscribed events
                  </p>
                  <p className={muted}>
                    {item.last_result ?? "No deliveries yet"}
                    {item.last_attempt_ms != null && ` · ${new Date(item.last_attempt_ms).toLocaleString()}`}
                  </p>
                </div>
                <div className="flex flex-wrap gap-1">
                  <Button
                    compact
                    disabled={editing !== undefined || !!confirmation}
                    onClick={() => setEditing(item.id)}
                  >
                    Edit
                  </Button>
                  <Button
                    compact
                    disabled={editing !== undefined || !!confirmation}
                    onClick={() => setConfirmation({ item, operation: "rotate" })}
                  >
                    Rotate secret
                  </Button>
                  <Button
                    compact
                    variant="danger-plain"
                    disabled={editing !== undefined || !!confirmation}
                    onClick={() => setConfirmation({ item, operation: "remove" })}
                  >
                    Delete
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </Card>
      {editing === "new" && (
        <DestinationForm refresh={refresh} onSecret={setSecret} onClose={() => setEditing(undefined)} />
      )}
      {current && (
        <DestinationForm
          key={current.id}
          destination={current}
          refresh={refresh}
          onSecret={setSecret}
          onClose={() => setEditing(undefined)}
        />
      )}
    </div>
  );
}
