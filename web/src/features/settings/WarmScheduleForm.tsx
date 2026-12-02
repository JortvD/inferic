import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { SettingsForm } from "@/components/SettingsForm";
import type { WarmSchedule } from "@/features/gateway/types";
import { formText } from "@/lib/forms";

import type { Refresh } from "./layout";

const weekdays = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

export function WarmScheduleForm({ schedule, refresh }: { schedule: WarmSchedule; refresh: Refresh }) {
  return (
    <SettingsForm
      id="warm-schedule"
      title="Warm schedule"
      endpoint="/api/worker/schedule"
      version={JSON.stringify(schedule)}
      refresh={refresh}
      payload={(values) => ({
        enabled: values.has("enabled"),
        timezone: formText(values, "timezone").trim(),
        weekdays: values.getAll("day").map(Number),
        start: formText(values, "start"),
        end: formText(values, "end"),
      })}
    >
      <label className="flex items-center gap-2 text-sm font-medium">
        <input
          className="size-4 accent-accent"
          type="checkbox"
          name="enabled"
          defaultChecked={schedule.enabled}
        />
        Keep one spot worker warm on a schedule
      </label>
      <div className="grid gap-4 sm:grid-cols-3">
        <Field label="Timezone">
          <Input name="timezone" defaultValue={schedule.timezone} required />
        </Field>
        <Field label="Start">
          <Input type="time" name="start" defaultValue={schedule.start} required />
        </Field>
        <Field label="End">
          <Input type="time" name="end" defaultValue={schedule.end} required />
        </Field>
      </div>
      <fieldset className="flex flex-wrap gap-2">
        <legend className="mb-2 text-sm font-medium">Days</legend>
        {weekdays.map((day, i) => (
          <label
            className="flex items-center gap-2 rounded-lg border border-slate-200 px-2.5 py-1.5 text-sm"
            key={day}
          >
            <input
              className="accent-accent"
              type="checkbox"
              name="day"
              value={i + 1}
              defaultChecked={schedule.weekdays.includes(i + 1)}
            />
            {day}
          </label>
        ))}
      </fieldset>
    </SettingsForm>
  );
}
