import { useEffect, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { Button, Card, Field, Input, muted, Notice, Select } from "./ui";

export type Cost = { microusd: number; completed: number; missing: string[] };
type TokenCost = { microusd: number; tokens: number; missing: string[] };
type Rates = Record<(typeof rates)[number][0], number | null>;
type Report = {
  inference: Cost;
  input_tokens: TokenCost;
  output_tokens: TokenCost;
  unallocated: Cost;
  benchmark: Cost;
  keys: Record<string, Cost>;
  turns: Record<string, Cost>;
  rates: Rates | null;
};

const rates = [
  ["disk_microusd_per_gib_hour", "Boot disk per GiB-hour"],
  ["object_microusd_per_gib_hour", "Object storage per GiB-hour"],
  ["object_microusd_per_operation", "Object storage per operation"],
  ["transfer_microusd_per_gib", "Object transfer per GiB"],
] as const;

const usd = new Intl.NumberFormat(undefined, {
  style: "currency", currency: "USD", maximumFractionDigits: 6,
});

export function money(microusd: number) {
  return usd.format(microusd / 1_000_000);
}

export function useCosts(days: number) {
  const [report, setReport] = useState<Report | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    let loading = false;
    async function refresh() {
      if (loading) return;
      loading = true;
      try {
        const response = await apiFetch(`/api/costs?days=${days}`, { signal: controller.signal });
        if (!response.ok) throw new Error(`Could not load estimated costs (HTTP ${response.status}).`);
        const next: Report = await response.json();
        if (!controller.signal.aborted) { setReport(next); setError(""); }
      } catch (problem) {
        if (!controller.signal.aborted) setError(errorMessage(problem));
      } finally { loading = false; }
    }
    void refresh();
    const timer = window.setInterval(refresh, 30_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [days]);
  return { report, error };
}

export function CostPeriod({ days, choose }: { days: number; choose: (value: number) => void }) {
  return <label className="flex items-center gap-2">
    <span className="text-xs text-slate-600">UTC</span>
    <Select compact aria-label="Cost period (UTC)" value={days} onChange={event => choose(Number(event.target.value))}>
      <option value={1}>Today</option>
      <option value={7}>7 days</option>
      <option value={30}>30 days</option>
      <option value={90}>90 days</option>
    </Select>
  </label>;
}

export function CostValue({ value, perTurn = false }: { value?: Cost; perTurn?: boolean }) {
  if (!value || (perTurn && !value.completed)) return <>—</>;
  return <EstimatedMoney microusd={value.microusd / (perTurn ? value.completed : 1)} partial={!!value.missing.length} />;
}

function TokenCostValue({ value }: { value?: TokenCost }) {
  if (!value?.tokens) return <>—</>;
  return <EstimatedMoney microusd={value.microusd * 1_000_000 / value.tokens} partial={!!value.missing.length} />;
}

function EstimatedMoney({ microusd, partial }: { microusd: number; partial: boolean }) {
  return <span className="whitespace-nowrap tabular-nums">
    {money(microusd)}
    {partial && <sup className="ml-0.5" title="Partial estimate">
      <span aria-hidden="true">*</span><span className="sr-only">Partial estimate</span>
    </sup>}
  </span>;
}

export function CostSummary({ data, admin, period }: {
  data: ReturnType<typeof useCosts>;
  admin: boolean;
  period: React.ReactNode;
}) {
  const { report, error } = data;
  return <Card title="Estimated inference costs" action={period}>
    {error && <Notice tone="error">{error}</Notice>}
    {report && <dl className="grid gap-3 sm:grid-cols-3">
      <div><dt className={muted}>Period spend</dt><dd><CostValue value={report.inference} /></dd></div>
      <div><dt className={muted}>Completed turns</dt><dd>{report.inference.completed.toLocaleString()}</dd></div>
      <div><dt className={muted}>Cost per completed turn</dt><dd><CostValue value={report.inference} perTurn /></dd></div>
      <div><dt className={muted}>Cost per 1M input tokens</dt><dd><TokenCostValue value={report.input_tokens} /></dd></div>
      <div><dt className={muted}>Cost per 1M output tokens</dt><dd><TokenCostValue value={report.output_tokens} /></dd></div>
      {admin && <>
        <div><dt className={muted}>Unallocated spend</dt><dd><CostValue value={report.unallocated} /></dd></div>
        <div><dt className={muted}>Benchmark spend</dt><dd><CostValue value={report.benchmark} /></dd></div>
      </>}
    </dl>}
  </Card>;
}

export function CostRates() {
  const { report, error } = useCosts(1);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const [saved, setSaved] = useState(false);
  const configured = report?.rates;
  return <Card id="cost-rates" title="Cloud cost rates">
    {error && <Notice tone="error">{error}</Notice>}
    {problem && <Notice tone="error">{problem}</Notice>}
    {saved && <Notice tone="success">Cloud cost rates saved.</Notice>}
    {configured && <form className="space-y-3" onSubmit={async event => {
      event.preventDefault();
      const values = new FormData(event.currentTarget);
      const payload = Object.fromEntries(rates.map(([id]) => {
        const value = String(values.get(id) ?? "");
        return [id, value === "" ? null : Math.round(Number(value) * 1_000_000)];
      }));
      setBusy(true);
      setProblem("");
      setSaved(false);
      try { await post("/api/costs/rates", payload); setSaved(true); }
      catch (error) { setProblem(errorMessage(error)); }
      finally { setBusy(false); }
    }}>
      <p className={muted}>Enter USD per unit. Leave unknown rates blank and enter zero for free usage.</p>
      <div className="grid gap-3 sm:grid-cols-2">
        {rates.map(([id, label]) => <Field label={label} key={id}>
          <Input name={id} type="number" step="0.000001" min="0" max="4294.967295"
            defaultValue={configured[id] == null ? "" : configured[id] / 1_000_000} />
        </Field>)}
      </div>
      <Button type="submit" disabled={busy}>Save cost rates</Button>
    </form>}
  </Card>;
}
