import { useState } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Facts } from "@/components/Facts";
import { Notice } from "@/components/Notice";
import { link, muted } from "@/components/styles";
import { errorMessage, post } from "@/lib/api";
import { formatPrice } from "@/lib/format";

import { timestamp } from "./format";
import type { Worker } from "./types";
import { WorkerStatus } from "./WorkerStatus";

export function CurrentWorkerCard({ current }: { current: Worker | null }) {
  const [stopping, setStopping] = useState(false);
  const [stopError, setStopError] = useState("");
  if (!current)
    return (
      <Card title="Current worker">
        <p className={muted}>No inference worker is active.</p>
      </Card>
    );

  async function stopWorker(id: string) {
    if (
      !window.confirm(
        "Stop this worker? Active requests may be interrupted. Pending requests or a warm schedule can start a replacement.",
      )
    )
      return;
    setStopping(true);
    setStopError("");
    try {
      await post(`/api/workers/${id}/stop`, {});
    } catch (failure) {
      setStopError(errorMessage(failure));
      setStopping(false);
    }
  }

  return (
    <>
      {stopError && <Notice tone="error">{stopError}</Notice>}
      <Card
        title="Current worker"
        titleId="current-worker-title"
        action={
          <Actions>
            <WorkerStatus state={current.state} />
            {["allocating", "booting", "ready"].includes(current.state) && (
              <Button
                type="button"
                compact
                variant="danger-plain"
                disabled={stopping}
                onClick={() => void stopWorker(current.id)}
              >
                {stopping ? "Stopping…" : "Stop worker"}
              </Button>
            )}
          </Actions>
        }
      >
        <Facts
          rows={[
            [
              "Worker",
              <a className={link} href={`/workers/${current.id}`}>
                {current.id.slice(0, 8)}
              </a>,
            ],
            ["GPU", current.offer.gpu || current.offer.platform],
            ["Region", current.offer.region],
            ["Launch quote", formatPrice(current.offer.gpu_hour_microusd) + " / GPU hr"],
            ["Started", timestamp(current.started_at)],
          ]}
        />
      </Card>
    </>
  );
}
