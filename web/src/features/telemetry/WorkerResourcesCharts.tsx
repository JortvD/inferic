import { byteUnit, formatDateTime } from "@/lib/format";
import { useState } from "react";

import { Notice } from "@/components/Notice";
import { usePolling } from "@/hooks/usePolling";

import { formatBytes, percentAxis, rate } from "./format";
import { MetricChart } from "./MetricChart";
import { cpu, gpu, ram, ranges, vram } from "./series";
import { TimeRange } from "./TimeRange";
import type { ChartPoint, ResourceHistory } from "./types";

const workerRanges = [...ranges, "all"] as const;

export default function WorkerResourcesCharts({ workerId, active }: { workerId: string; active: boolean }) {
  const [pickedRange, setRange] = useState<(typeof workerRanges)[number]>();
  const minutes = pickedRange ?? (active ? 5 : "all");
  const range = minutes === "all" ? "" : "&minutes=" + minutes;
  const endpoint = `/api/workers/${encodeURIComponent(workerId)}/resources?summary=true${range}`;
  const { data: history, error } = usePolling<ResourceHistory>(endpoint, {
    description: "Could not load worker telemetry",
    interval: active ? 5_000 : undefined,
  });
  const samples = history?.samples ?? [];
  const means = history?.means;
  const latest = samples.at(-1);
  const span = (latest?.timestamp_ms ?? 0) - (samples[0]?.timestamp_ms ?? 0);
  const gap = Math.max(12_000, span / 200);
  const hardware: ChartPoint[] = [];
  for (const sample of samples) {
    const previous = hardware.at(-1);
    if (previous && sample.timestamp_ms - previous.timestamp_ms > gap) {
      hardware.push({ timestamp_ms: Math.round((sample.timestamp_ms + previous.timestamp_ms) / 2) });
    }
    hardware.push(sample);
  }

  const memoryAxis = (key: "ram_total_bytes" | "vram_total_bytes") => {
    const unit = byteUnit(hardware.reduce((max, point) => Math.max(max, point[key] ?? 0), 0));
    return (value: number) => formatBytes(value, unit, " ");
  };
  const empty =
    !history && !error
      ? "Loading worker telemetry…"
      : error && !samples.length
        ? "Worker telemetry could not be loaded."
        : samples.length
          ? "No samples for this metric."
          : active
            ? "Waiting for worker telemetry…"
            : "No telemetry was saved for this worker.";
  return (
    <section aria-labelledby="worker-resources" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 id="worker-resources" className="text-lg font-semibold tracking-tight text-slate-950">
            Worker resources
          </h2>
          {latest && (
            <p className="text-xs text-slate-600">
              Last sample {formatDateTime(latest.timestamp_ms, "second")}
            </p>
          )}
        </div>
        <TimeRange minutes={minutes} setMinutes={setRange} options={workerRanges} />
      </div>
      {error && (
        <Notice tone="warning">
          {error}
          {samples.length > 0 && " Showing the last available samples."}
        </Notice>
      )}
      <div className="grid items-stretch gap-3 sm:grid-cols-2">
        <MetricChart
          title="CPU utilization"
          unit="%"
          description="Busy CPU time across the worker VM."
          samples={hardware}
          series={[cpu]}
          format={(value) => rate.format(value)}
          formatAxis={percentAxis}
          summary={means}
          maximum={100}
          empty={empty}
          historical
        />
        <MetricChart
          title="GPU utilization"
          unit="%"
          description="Time the GPU spends executing work."
          samples={hardware}
          series={[gpu]}
          format={(value) => rate.format(value)}
          formatAxis={percentAxis}
          summary={means}
          maximum={100}
          empty={empty}
          historical
        />
        <MetricChart
          title="RAM usage"
          description="Memory in use on the worker VM."
          samples={hardware}
          series={[ram]}
          format={formatBytes}
          formatAxis={memoryAxis("ram_total_bytes")}
          summary={means}
          capacity={latest?.ram_total_bytes}
          empty={empty}
          historical
        />
        <MetricChart
          title="VRAM usage"
          description="Device memory used by the GPU."
          samples={hardware}
          series={[vram]}
          format={formatBytes}
          formatAxis={memoryAxis("vram_total_bytes")}
          summary={means}
          capacity={latest?.vram_total_bytes}
          empty={empty}
          historical
        />
      </div>
    </section>
  );
}
