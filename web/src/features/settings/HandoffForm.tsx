import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { SettingsForm } from "@/components/SettingsForm";
import type { HandoffSettings } from "@/features/gateway/types";

import { fields } from "./layout";
import type { Refresh } from "./layout";

export function HandoffForm({ settings, refresh }: { settings: HandoffSettings; refresh: Refresh }) {
  return (
    <SettingsForm
      id="shutdown-handoff"
      title="Shutdown handoff"
      endpoint="/api/worker/handoff"
      version={JSON.stringify(settings)}
      refresh={refresh}
      description="Applies to newly launched workers. Up to 50 seconds are available for drain and export, with eight seconds reserved for registration."
      payload={(values) => ({
        drain_seconds: Number(values.get("drain_seconds")),
        export_seconds: Number(values.get("export_seconds")),
        upload_concurrency: Number(values.get("upload_concurrency")),
        staging_cache_gib: Number(values.get("staging_cache_gib")),
      })}
    >
      <div className={fields}>
        <Field label="Drain before export (seconds)">
          <Input
            name="drain_seconds"
            type="number"
            min={0}
            max={54}
            defaultValue={settings.drain_seconds}
            required
          />
        </Field>
        <Field label="GPU export window (seconds)">
          <Input
            name="export_seconds"
            type="number"
            min={1}
            max={55}
            defaultValue={settings.export_seconds}
            required
          />
        </Field>
        <Field label="Concurrent checkpoint uploads">
          <Input
            name="upload_concurrency"
            type="number"
            min={1}
            max={64}
            defaultValue={settings.upload_concurrency}
            required
          />
        </Field>
        <Field label="GPU checkpoint staging cache (GiB)">
          <Input
            name="staging_cache_gib"
            type="number"
            min={2}
            max={16}
            defaultValue={settings.staging_cache_gib}
            required
          />
        </Field>
      </div>
    </SettingsForm>
  );
}
