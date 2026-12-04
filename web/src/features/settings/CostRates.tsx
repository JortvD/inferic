import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { SettingsForm } from "@/components/SettingsForm";
import { muted } from "@/components/styles";
import { rates } from "@/features/costs/types";
import { useCosts } from "@/features/costs/useCosts";
import { formText } from "@/lib/forms";

import { SpendingLimits } from "./SpendingLimits";

export default function CostSettings() {
  return (
    <div className="space-y-4">
      <SpendingLimits />
      <CostRates />
    </div>
  );
}

function CostRates() {
  const { report, error, refresh } = useCosts(1);
  const configured = report?.rates;
  if (!configured)
    return (
      <Card id="cost-rates" title="Cloud cost rates" titleId="cost-rates-title">
        {error ? <Notice tone="error">{error}</Notice> : <p className={muted}>Loading cloud cost rates…</p>}
      </Card>
    );
  return (
    <SettingsForm
      id="cost-rates"
      title="Cloud cost rates"
      endpoint="/api/costs/rates"
      warning={error}
      version={JSON.stringify(configured)}
      refresh={refresh}
      description="Enter before-tax rates in USD per unit. Leave unknown rates blank and enter zero for free usage."
      payload={(values) => {
        const tax = formText(values, "tax_percent");
        return {
          ...Object.fromEntries(
            rates.map(([id]) => {
              const value = formText(values, id);
              return [id, value === "" ? null : Math.round(Number(value) * 1_000_000)];
            }),
          ),
          tax_percent: tax === "" ? null : Number(tax),
        };
      }}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <Field
          label="Tax percentage"
          hint="Leave blank for before-tax estimates. The current rate applies to past costs and GPU spending limits."
        >
          <Input
            name="tax_percent"
            type="number"
            step="0.000001"
            min="0"
            max="4294.967295"
            defaultValue={configured.tax_percent ?? ""}
          />
        </Field>
        {rates.map(([id, label]) => (
          <Field label={label} key={id}>
            <Input
              name={id}
              type="number"
              step="0.000001"
              min="0"
              max="4294.967295"
              defaultValue={configured[id] == null ? "" : configured[id] / 1_000_000}
            />
          </Field>
        ))}
      </div>
    </SettingsForm>
  );
}
