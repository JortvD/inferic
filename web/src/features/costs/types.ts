export type Cost = { microusd: number; completed: number; missing: string[] };

export type TokenCost = { microusd: number; tokens: number; missing: string[] };

type Rates = Record<(typeof rates)[number][0], number | null> & { tax_percent: number | null };

export type Report = {
  inference: Cost;
  input_tokens: TokenCost;
  output_tokens: TokenCost;
  unallocated: Cost;
  keys: Record<string, Cost>;
  turns: Record<string, Cost>;
  rates: Rates | null;
  tax_percent: number | null;
};

export const rates = [
  ["disk_microusd_per_gib_hour", "Boot disk per GiB-hour"],
  ["object_microusd_per_gib_hour", "Object storage per GiB-hour"],
  ["object_microusd_per_operation", "Object storage per operation"],
  ["transfer_microusd_per_gib", "Object transfer per GiB"],
] as const;

export function taxLabel(percent: number | null | undefined) {
  return percent == null ? "before tax" : `incl. ${percent}% tax`;
}
