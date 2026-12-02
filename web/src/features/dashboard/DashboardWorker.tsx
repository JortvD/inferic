import { lazy, Suspense } from "react";

import { Badge } from "@/components/Badge";
import { link, muted } from "@/components/styles";
import type { GatewayStatus } from "@/features/gateway/types";

import { SpotRetry } from "./SpotRetry";

const LiveOverview = lazy(() => import("@/features/telemetry/LiveOverview"));

const labels: Record<string, string> = {
  unconfigured: "Setup required",
  idle: "Scaled to zero",
  looking_for_spot: "Comparing spot offers",
  spending_limit_draining: "Finishing requests before budget shutdown",
  spending_limit: "Spending limit reached",
  waiting_for_capacity: "Waiting for spot capacity",
  allocating: "Allocating worker",
  booting: "Starting worker",
  reconnecting: "Reconnecting worker",
  engine_recovering: "Restarting the inference engine",
  waiting_for_vm_stop: "Waiting for previous VM to stop",
  ready: "Worker ready",
  staging: "Preparing Object Storage",
  object_storage_setup_required: "Object Storage setup required",
  cleaning_up: "Releasing worker",
  install_failed: "Setup failed",
  paused: "Paused",
  error: "Needs attention",
};

export function DashboardWorker({ status }: { status: GatewayStatus }) {
  const { worker, current_worker: current } = status;
  const draining = status.paused && status.requests > 0;
  const tone =
    worker.state === "ready"
      ? "success"
      : ["install_failed", "error"].includes(worker.state)
        ? "error"
        : ["unconfigured", "paused"].includes(worker.state)
          ? "warning"
          : worker.state === "idle"
            ? "neutral"
            : "active";
  const details = (
    <>
      {(!status.artifact_ready || worker.state === "object_storage_setup_required") && (
        <p className="mt-3 text-sm">
          <a className={link} href="/settings?tab=nebius">
            Open Nebius setup
          </a>
        </p>
      )}
      {status.paused && (
        <p className="mt-3 text-sm">
          <a className={link} href="/settings?tab=worker">
            Manage the pause in Worker settings
          </a>
        </p>
      )}
      {worker.detail && <p className={"mt-3 " + muted}>{worker.detail}</p>}
      {worker.retry_at_ms != null && <SpotRetry at={worker.retry_at_ms} />}
      {status.schedule.enabled && (
        <p className={"mt-1 " + muted}>
          {status.paused
            ? "Warm schedule paused"
            : status.schedule_status.active
              ? "Warm window active"
              : "Outside warm hours"}
          {!status.paused &&
            status.schedule_status.next_change_ms != null &&
            ` · ${status.schedule_status.active ? "Closes" : "Opens"} ${new Date(
              status.schedule_status.next_change_ms,
            ).toLocaleString(undefined, {
              timeZone: status.schedule.timezone,
              weekday: "short",
              hour: "numeric",
              minute: "2-digit",
              timeZoneName: "short",
            })}`}
        </p>
      )}
    </>
  );
  return (
    <Suspense fallback={<p className={muted}>Loading live overview…</p>}>
      <LiveOverview
        status={status}
        details={details}
        state={
          <Badge tone={draining ? "active" : tone}>
            {draining
              ? "Draining requests"
              : current?.state === "draining"
                ? "Worker draining"
                : (labels[worker.state] ?? "Connecting")}
          </Badge>
        }
      />
    </Suspense>
  );
}
