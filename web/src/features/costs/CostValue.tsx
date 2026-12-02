import type { Cost, TokenCost } from "./types";

const usd = new Intl.NumberFormat(undefined, {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 6,
});

function money(microusd: number) {
  return usd.format(microusd / 1_000_000);
}

export function CostValue({ value, perTurn = false }: { value: Cost | undefined; perTurn?: boolean }) {
  if (!value || (perTurn && !value.completed)) return <>—</>;
  return (
    <EstimatedMoney
      microusd={value.microusd / (perTurn ? value.completed : 1)}
      partial={!!value.missing.length}
    />
  );
}

export function TokenCostValue({ value }: { value: TokenCost | undefined }) {
  if (!value?.tokens) return <>—</>;
  return (
    <EstimatedMoney microusd={(value.microusd * 1_000_000) / value.tokens} partial={!!value.missing.length} />
  );
}

function EstimatedMoney({ microusd, partial }: { microusd: number; partial: boolean }) {
  return (
    <span className="whitespace-nowrap tabular-nums">
      {money(microusd)}
      {partial && (
        <sup className="ml-0.5" title="Partial estimate">
          <span aria-hidden="true">*</span>
          <span className="sr-only">Partial estimate</span>
        </sup>
      )}
    </span>
  );
}
