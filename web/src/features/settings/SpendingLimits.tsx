import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { SettingsForm } from "@/components/SettingsForm";
import { muted } from "@/components/styles";
import { taxLabel } from "@/features/costs/types";
import { usePolling } from "@/hooks/usePolling";

const periods = ["daily", "monthly"] as const;
type Window = {
  limit_microusd: number | null;
  estimate_microusd: number;
  resets_at: string;
  reached: boolean;
  incomplete: boolean;
};
type Budget = {
  tax_percent: number | null;
  limits: { daily_microusd: number | null; monthly_microusd: number | null };
  daily: Window;
  monthly: Window;
  reliable_since: string | null;
  blocked: boolean;
  draining: boolean;
};

const currency = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 4,
});
const utc = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeStyle: "short", timeZone: "UTC" });
const endpoint = "/api/budget";

export function SpendingLimits() {
  const { data, error, refresh } = usePolling<Budget>(endpoint, {
    description: "Could not load spending limits",
    interval: 5000,
  });
  if (!data)
    return (
      <Card title="GPU spending limits">
        {error ? <Notice tone="error">{error}</Notice> : <p className={muted}>Loading spending limits…</p>}
      </Card>
    );

  return (
    <SettingsForm
      id="spending-limits"
      title="GPU spending limits"
      endpoint={endpoint}
      warning={error}
      version={JSON.stringify(data.limits)}
      refresh={refresh}
      description="Set daily and monthly limits in USD for managed GPU time, including idle time. Both periods reset at midnight UTC. Spend may exceed the limit while active requests finish and GPU resources are released."
      payload={(fields) =>
        Object.fromEntries(
          periods.map((period) => {
            const value = fields.get(period);
            return [period + "_microusd", value === "" ? null : Math.round(Number(value) * 1_000_000)];
          }),
        )
      }
    >
      {data.blocked && (
        <Notice tone="warning" title="Inference is blocked">
          {data.daily.reached && data.monthly.reached
            ? "Both spending limits have been reached."
            : data.daily.reached
              ? "The daily spending limit has been reached."
              : data.monthly.reached
                ? "The monthly spending limit has been reached."
                : "Inferic will resume accepting requests after worker cleanup."}
        </Notice>
      )}
      {(data.daily.incomplete || data.monthly.incomplete) && (
        <Notice tone="warning">
          Estimates for the{" "}
          {[data.daily.incomplete && "current day", data.monthly.incomplete && "current month"]
            .filter(Boolean)
            .join(" and ")}{" "}
          are incomplete. Limits use known GPU spend.
          {data.reliable_since &&
            " Historical coverage begins " + utc.format(new Date(data.reliable_since)) + " UTC."}
        </Notice>
      )}
      <div className="grid gap-4 sm:grid-cols-2">
        {periods.map((period) => {
          const status = data[period];
          return (
            <Field
              key={period}
              label={period === "daily" ? "Daily limit (USD)" : "Monthly limit (USD)"}
              hint={`Estimated spend ${currency.format(status.estimate_microusd / 1_000_000)} (${taxLabel(data.tax_percent)}) · Resets ${utc.format(new Date(status.resets_at))} UTC`}
            >
              <Input
                name={period}
                type="number"
                min="0.000001"
                max="1000000"
                step="0.000001"
                placeholder="Disabled"
                defaultValue={status.limit_microusd == null ? "" : status.limit_microusd / 1_000_000}
              />
            </Field>
          );
        })}
      </div>
    </SettingsForm>
  );
}
