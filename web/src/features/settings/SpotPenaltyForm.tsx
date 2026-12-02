import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { SettingsForm } from "@/components/SettingsForm";
import type { SpotPenaltySettings } from "@/features/gateway/types";

import { fields } from "./layout";
import type { Refresh } from "./layout";

export function SpotPenaltyForm({ settings, refresh }: { settings: SpotPenaltySettings; refresh: Refresh }) {
  return (
    <SettingsForm
      id="offer-penalties"
      title="Spot offer penalties"
      endpoint="/api/worker/spot-penalty"
      version={JSON.stringify(settings)}
      refresh={refresh}
      description="Each failed or preempted worker lowers its offer’s base score. Penalties add up and expire individually."
      payload={(values) => ({ percent: Number(values.get("percent")), hours: Number(values.get("hours")) })}
    >
      <div className={fields}>
        <Field label="Penalty per worker (%)" hint="Use 0 to disable the penalty.">
          <Input
            name="percent"
            type="number"
            min="0"
            max="100"
            step="1"
            defaultValue={settings.percent}
            required
          />
        </Field>
        <Field label="Penalty duration (hours)">
          <Input name="hours" type="number" min="1" step="1" defaultValue={settings.hours} required />
        </Field>
      </div>
    </SettingsForm>
  );
}
