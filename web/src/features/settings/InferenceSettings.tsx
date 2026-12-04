import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { SettingsForm } from "@/components/SettingsForm";
import { link } from "@/components/styles";
import { useGatewayStatus } from "@/features/gateway/useGatewayStatus";

import { CapacityForm } from "./CapacityForm";
import { fields } from "./layout";
import { Loading } from "./SettingsLoading";

export default function InferenceSettings() {
  const { status, loadError, refresh } = useGatewayStatus();
  if (!status) return <Loading error={loadError} />;
  const { inference_settings: settings, inference_limits: limits } = status;
  return (
    <>
      {loadError && <Notice tone="warning">{loadError}</Notice>}
      <SettingsForm
        id="context"
        title="Context and compaction"
        endpoint="/api/inference/settings"
        version={JSON.stringify(settings)}
        refresh={refresh}
        description={
          <>
            Leave a field blank to use its automatic value. To change the context window, drain and pause in{" "}
            <a className={link} href="/settings?tab=worker#worker-launches">
              Worker
            </a>
            , then allow launches after saving. Copy a new Codex command to use the saved values.
          </>
        }
        payload={(values) => ({
          context_window: values.get("context") === "" ? null : Number(values.get("context")),
          auto_compact_token_limit: values.get("compaction") === "" ? null : Number(values.get("compaction")),
        })}
      >
        <div className={fields}>
          <Field
            label="Context window (tokens)"
            hint={`Estimated ceiling: ${limits.max_context_window.toLocaleString()} tokens with the current KV cache budget.`}
          >
            <Input
              type="number"
              name="context"
              min={4096}
              max={limits.max_context_window}
              step={1}
              defaultValue={settings.context_window ?? ""}
              placeholder={String(limits.context_window)}
            />
          </Field>
          <Field label="Codex auto-compaction threshold (tokens)">
            <Input
              type="number"
              name="compaction"
              min={1}
              step={1}
              defaultValue={settings.auto_compact_token_limit ?? ""}
              placeholder={String(limits.auto_compact_token_limit)}
            />
          </Field>
        </div>
      </SettingsForm>
      <CapacityForm key={status.capacity.sizing} capacity={status.capacity} effective={status.effective_capacity} refresh={refresh} />
    </>
  );
}
