import { Card } from "@/components/Card";
import { Facts } from "@/components/Facts";
import { useClock } from "@/hooks/useClock";
import { elapsed, formatPrice } from "@/lib/format";

import { decimal } from "./format";
import { RunBadge } from "./RunBadge";
import type { Run } from "./types";

export function HardwareCard({ run }: { run: Run }) {
  const now = useClock(run.ended_ms === null ? 3_000 : null);
  const hw = run.hardware;
  const gpu = hw?.gpus?.[0];
  return (
    <Card title="Observed hardware" titleId="observed-hardware" action={<RunBadge run={run} />}>
      <h3 className="mb-4 text-2xl font-semibold tracking-tight">
        {gpu?.name ?? "Awaiting worker hardware report"}
      </h3>
      <div className="grid gap-5 md:grid-cols-2">
        <Facts
          rows={[
            ["GPU count", hw?.gpu_count ?? "—"],
            ["VRAM per GPU", decimal(gpu?.vram_mib == null ? null : gpu.vram_mib / 1024, " GiB")],
            ["Device UUID", gpu?.device_uuid ?? "—"],
            ["PCI device / bus", `${gpu?.pci_device_id ?? "—"} / ${gpu?.pci_bus_id ?? "—"}`],
            ["Compute capability / MIG", `${gpu?.compute_capability ?? "—"} / ${gpu?.mig_mode ?? "—"}`],
            [
              "Driver / CUDA (driver maximum)",
              `${gpu?.driver_version ?? "—"} / ${hw?.cuda_driver_max_version ?? "—"}`,
            ],
            [
              "vCPU / host RAM",
              `${hw?.host_vcpus ?? "—"} / ${decimal(hw?.host_ram_bytes == null ? null : hw.host_ram_bytes / 2 ** 30, " GiB")}`,
            ],
          ]}
        />
        <Facts
          rows={[
            ["Worker ID", run.worker_id],
            ["Provider instance", run.instance_id ?? "—"],
            [
              "Advertised offer",
              run.offer ? `${run.offer.gpu} · ${run.offer.preset} · ${run.offer.region}` : "—",
            ],
            [
              "Quoted GPU price (before tax)",
              run.offer ? `${formatPrice(run.offer.gpu_hour_microusd)}/GPU hour` : "—",
            ],
            ["Model / revision", hw?.model ? `${hw.model} · ${hw.model_revision ?? "—"}` : "—"],
            ["Context limit", decimal(hw?.context_limit, " tokens")],
            ["Elapsed", elapsed(Math.max(0, (run.ended_ms ?? now) - run.started_ms))],
          ]}
        />
      </div>
    </Card>
  );
}
