import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { SettingsForm } from "@/components/SettingsForm";
import { useGatewayStatus } from "@/features/gateway/useGatewayStatus";

import { HandoffForm } from "./HandoffForm";
import { Loading } from "./SettingsLoading";
import { WarmScheduleForm } from "./WarmScheduleForm";
import { WorkerLaunches } from "./WorkerLaunches";

export default function WorkerSettings() {
  const { status, loadError, refresh } = useGatewayStatus();
  if (!status) return <Loading error={loadError} />;
  return (
    <>
      {loadError && <Notice tone="warning">{loadError}</Notice>}
      <WorkerLaunches status={status} refresh={refresh} />
      <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
        <SettingsForm
          id="idle-timeout"
          title="Idle timeout"
          endpoint="/api/worker/settings"
          version={String(status.idle_seconds)}
          refresh={refresh}
          description="How long a ready worker stays online without requests."
          payload={(values) => ({ idle_seconds: Number(values.get("idle")) })}
        >
          <Field label="Idle timeout (seconds)">
            <Input
              type="number"
              name="idle"
              min={30}
              max={3600}
              step={1}
              defaultValue={status.idle_seconds}
              required
            />
          </Field>
        </SettingsForm>
        <SettingsForm
          id="startup-warm-timeout"
          title="Startup warm timeout"
          endpoint="/api/worker/startup-warm"
          version={String(status.startup_warm_timeout_seconds)}
          refresh={refresh}
          description="How long a worker warmed by Codex waits for its first request after becoming ready."
          payload={(values) => ({ startup_warm_timeout_seconds: Number(values.get("warm")) })}
        >
          <Field label="Startup warm timeout (seconds)">
            <Input
              type="number"
              name="warm"
              min={1}
              max={3600}
              step={1}
              defaultValue={status.startup_warm_timeout_seconds}
              required
            />
          </Field>
        </SettingsForm>
        <SettingsForm
          id="allocation-timeout"
          title="Allocation timeout"
          endpoint="/api/worker/allocation-timeout"
          version={String(status.allocation_timeout_seconds)}
          refresh={refresh}
          description="How long a spot GPU allocation can take."
          payload={(values) => ({ allocation_timeout_seconds: Number(values.get("allocation")) })}
        >
          <Field label="Allocation timeout (seconds)">
            <Input
              type="number"
              name="allocation"
              min={1}
              max={540}
              step={1}
              defaultValue={status.allocation_timeout_seconds}
              required
            />
          </Field>
        </SettingsForm>
      </div>
      <WarmScheduleForm schedule={status.schedule} refresh={refresh} />
      <HandoffForm settings={status.handoff} refresh={refresh} />
    </>
  );
}
