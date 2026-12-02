import { useState } from "react";

import { Actions } from "@/components/Actions";
import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";
import { link, muted } from "@/components/styles";
import type { GatewayStatus } from "@/features/gateway/types";
import { errorMessage, post } from "@/lib/api";

import type { Refresh } from "./layout";

export function WorkerLaunches({ status, refresh }: { status: GatewayStatus; refresh: Refresh }) {
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  async function changeLaunches(paused: boolean, restart = false) {
    setWorking(true);
    setError("");
    setMessage("");
    try {
      await post("/api/worker/pause", restart ? { paused, resume_on_restart: true } : { paused });
      await refresh();
      setMessage(paused ? "Pause requested." : "Worker launches allowed.");
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setWorking(false);
    }
  }

  return (
    <Card
      id="worker-launches"
      title="Worker launches"
      titleId="worker-launches-title"
      titleAside={
        <Badge tone={status.paused ? "warning" : "neutral"}>
          {status.paused ? "Paused" : "Launches allowed"}
        </Badge>
      }
    >
      <div className="space-y-4">
        <p className={muted}>
          {status.paused
            ? "Allow launches to accept new inference requests again."
            : "Drain admitted requests before stopping the worker. Use Drain for restart to allow launches automatically after the gateway restarts."}
        </p>
        {!status.artifact_ready && (
          <p className={muted}>
            <a className={link} href="/settings?tab=nebius">
              Finish Nebius setup
            </a>{" "}
            to manage worker launches.
          </p>
        )}
        {error && <Notice tone="error">{error}</Notice>}
        {message && <Notice tone="success">{message}</Notice>}
        <Actions>
          <Button
            variant={status.paused ? "primary" : "secondary"}
            disabled={working || !status.artifact_ready}
            onClick={() => void changeLaunches(!status.paused)}
          >
            {status.paused ? "Allow launches" : "Drain and pause"}
          </Button>
          {!status.paused && (
            <Button
              disabled={working || !status.artifact_ready}
              onClick={() => void changeLaunches(true, true)}
            >
              Drain for restart
            </Button>
          )}
          {working && (
            <span className={muted} role="status">
              Updating launches…
            </span>
          )}
        </Actions>
      </div>
    </Card>
  );
}
