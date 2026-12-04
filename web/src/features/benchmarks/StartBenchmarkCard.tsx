import { useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { MetricTiles } from "@/components/MetricTiles";
import { Notice } from "@/components/Notice";
import { Select } from "@/components/Select";
import { muted } from "@/components/styles";
import { taxLabel } from "@/features/costs/types";
import { errorMessage, postJson } from "@/lib/api";
import { formatPrice } from "@/lib/format";
import { navigate } from "@/lib/navigation";

import type { Listing, Mode } from "./types";

export function StartBenchmarkCard({ data }: { data: Listing | undefined }) {
  const [mode, setMode] = useState<Mode>("simple");
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  const minutes = mode === "simple" ? 30 : 120;
  const tax = data?.tax_percent;
  const cost = data?.offer?.gpu_hour_microusd
    ? (data.offer.count * data.offer.gpu_hour_microusd * minutes * (1 + (tax ?? 0) / 100)) / 60
    : null;

  async function start() {
    setStarting(true);
    setError("");
    try {
      const run = await postJson<{ id: string }>("/api/benchmarks", { mode });
      navigate(`/settings/benchmarks/${run.id}`);
    } catch (error) {
      setError(errorMessage(error));
      setStarting(false);
    }
  }

  return (
    <Card title="Start a benchmark" titleId="start-benchmark">
      <div className="space-y-4">
        <p className={muted}>
          A benchmark reserves the current idle worker and clears its warm prefix cache by restarting the
          engine. New Responses requests receive a retryable 503 until restoration completes.
        </p>
        <div className="max-w-sm">
          <Field label="Workload">
            <Select value={mode} onChange={(event) => setMode(event.target.value as Mode)}>
              <option value="simple">Simple · about 30 min</option>
              <option value="deep">Deep · about 120 min</option>
            </Select>
          </Field>
        </div>
        <MetricTiles
          stats={[
            [
              `Estimated GPU cost (${taxLabel(tax)})`,
              cost == null ? "Quote unavailable" : `About ${formatPrice(cost)}`,
            ],
            ["Worker GPU", data?.offer?.gpu ?? "—"],
            ["Region", data?.offer?.region ?? "—"],
          ]}
        />
        {error && <Notice tone="error">{error}</Notice>}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-200 pt-4">
          <p className={muted} role="status">
            {data?.eligible
              ? "The current worker is eligible."
              : (data?.eligibility_reason ?? "Checking worker eligibility…")}
          </p>
          <Button
            variant="primary"
            disabled={starting || !data?.eligible}
            onClick={() => {
              void start();
            }}
          >
            {starting ? "Reserving worker…" : "Start benchmark"}
          </Button>
        </div>
      </div>
    </Card>
  );
}
