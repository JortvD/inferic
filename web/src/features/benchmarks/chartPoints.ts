import { evidenceFields } from "./evidenceFields";
import { number } from "./format";
import type { Evidence } from "./types";

type ChartPoint = {
  time: number;
  gpu: number | null;
  vram: number | null;
  power: number | null;
  sm: number | null;
  memory: number | null;
  cpu: number | null;
  engineCpu: number | null;
  running: number | null;
  waiting: number | null;
  inFlight: number | null;
};

const emptyPoint = (time: number): ChartPoint => ({
  time,
  gpu: null,
  vram: null,
  power: null,
  sm: null,
  memory: null,
  cpu: null,
  engineCpu: null,
  running: null,
  waiting: null,
  inFlight: null,
});

export function buildChartPoints(events: Evidence[], end: number) {
  const buckets = new Map<number, ChartPoint>();
  const size = Math.max(1000, Math.ceil(end / 700 / 1000) * 1000);
  for (const event of events) {
    if (event.kind !== "resource" && event.kind !== "metrics") continue;
    const time = Math.floor(event.offset_ms / size) * size;
    const point = buckets.get(time) ?? emptyPoint(time);
    if (event.kind === "resource") {
      const gpu = evidenceFields(event.data["gpu"]);
      point.gpu = number(gpu["gpu_percent"]);
      const vram = number(gpu["vram_used_mib"]);
      point.vram = vram == null ? null : vram / 1024;
      point.power = number(gpu["power_w"]);
      point.sm = number(gpu["sm_clock_mhz"]);
      point.memory = number(gpu["memory_clock_mhz"]);
      point.cpu = number(event.data["host_cpu_percent"]);
      point.engineCpu = number(event.data["engine_cpu_percent"]);
      point.inFlight = number(event.data["in_flight"]);
    } else {
      const counts = evidenceFields(event.data["counters"]);
      point.running = number(counts["num_requests_running"]);
      point.waiting = number(counts["num_requests_waiting"]);
    }
    buckets.set(time, point);
  }
  return [...buckets.values()].sort((a, b) => a.time - b.time);
}
