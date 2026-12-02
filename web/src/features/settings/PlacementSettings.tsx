import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { SettingsForm } from "@/components/SettingsForm";
import { link, muted } from "@/components/styles";
import { usePolling } from "@/hooks/usePolling";
import { formText } from "@/lib/forms";

import { fields } from "./layout";
import { Loading } from "./SettingsLoading";

interface Placement {
  max_gpu_hour_cents: number;
  allowed_regions: string[];
}

export function PlacementSettings({ configured }: { configured: boolean }) {
  const { data: settings, error } = usePolling<Placement | null>(
    configured ? "/api/worker/placement" : null,
    {
      description: "Could not load placement settings",
    },
  );

  if (!configured || !settings)
    return (
      <Card id="spot-placement" title="Spot placement" titleId="spot-placement-title">
        {!configured ? (
          <p className={muted}>
            <a className={link} href="/settings?tab=nebius">
              Connect Nebius
            </a>{" "}
            to set placement limits.
          </p>
        ) : (
          <Loading error={error} />
        )}
      </Card>
    );

  return (
    <SettingsForm
      id="spot-placement"
      title="Spot placement"
      endpoint="/api/worker/placement"
      description="Only offers within these limits are eligible for new launches."
      payload={(values) => ({
        max_gpu_hour_cents: Math.round(Number(values.get("price")) * 100),
        allowed_regions: formText(values, "regions")
          .split(/[\s,]+/)
          .filter(Boolean),
      })}
    >
      <div className={fields}>
        <Field label="Maximum price (USD per GPU-hour)">
          <Input
            required
            type="number"
            name="price"
            min="0.01"
            max="42949672.95"
            step="0.01"
            defaultValue={(settings.max_gpu_hour_cents / 100).toFixed(2)}
          />
        </Field>
        <Field
          label="Allowed regions"
          hint="Separate region codes with commas. Use eu-* to match region codes beginning with eu-. Leave blank to allow all regions."
        >
          <Input name="regions" defaultValue={settings.allowed_regions.join(", ")} />
        </Field>
      </div>
    </SettingsForm>
  );
}
