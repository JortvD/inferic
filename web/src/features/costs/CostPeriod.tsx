import { Select } from "@/components/Select";

export function CostPeriod({ days, choose }: { days: number; choose: (value: number) => void }) {
  return (
    <label className="flex items-center gap-2">
      <span className="text-xs text-slate-600">UTC</span>
      <Select
        compact
        aria-label="Cost period (UTC)"
        value={days}
        onChange={(event) => choose(Number(event.target.value))}
      >
        <option value={1}>Today</option>
        <option value={7}>7 days</option>
        <option value={30}>30 days</option>
        <option value={90}>90 days</option>
      </Select>
    </label>
  );
}
