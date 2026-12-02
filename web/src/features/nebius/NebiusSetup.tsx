import { useEffect, useRef } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";

import { CredentialsStep } from "./CredentialsStep";
import { ObjectStorageStep } from "./ObjectStorageStep";
import { ReviewSetupStep } from "./ReviewSetupStep";
import { ServiceAccountStep } from "./ServiceAccountStep";
import { SetupProgress, setupSteps } from "./SetupProgress";
import type { StagingStatus } from "./staging/types";
import { StagingStep } from "./StagingStep";
import { useNebiusSetup } from "./useNebiusSetup";

export function NebiusSetup({
  busy,
  configured,
  bucketProject,
  artifactReady,
  storageSetupRequired,
  staging,
  detail,
  gateway,
  refresh,
}: {
  busy: boolean;
  configured: boolean;
  bucketProject: string | null;
  artifactReady: boolean;
  storageSetupRequired: boolean;
  staging: StagingStatus | null;
  detail: string | null;
  gateway: string;
  refresh: () => Promise<void>;
}) {
  const setup = useNebiusSetup({ busy, configured, bucketProject, artifactReady, refresh });
  const { active, working, goTo } = setup;
  const discovery = setup.storage.discovery;
  const previousStep = useRef(active);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (previousStep.current !== active) heading.current?.focus();
    previousStep.current = active;
  }, [active]);

  return (
    <Card title="Set up Nebius" titleId="setup-title">
      <SetupProgress active={active} complete={artifactReady} />
      <div className="space-y-4 border-t border-slate-200 pt-4">
        <h3 tabIndex={-1} ref={heading} className="text-lg font-semibold tracking-tight text-slate-950">
          {artifactReady ? "Nebius is ready" : setupSteps[active]}
        </h3>
        {active === 0 && <ServiceAccountStep onNext={() => goTo(1)} />}
        {active === 1 && (
          <CredentialsStep draft={setup.credentials} working={working} onBack={() => goTo(0)} />
        )}
        {active === 2 && discovery && (
          <ObjectStorageStep
            draft={setup.storage}
            discovery={discovery}
            bucketProject={bucketProject}
            onBack={() => goTo(1)}
            onNext={() => goTo(3)}
          />
        )}
        {active === 3 && discovery && (
          <ReviewSetupStep
            review={setup.review}
            discovery={discovery}
            gateway={gateway}
            working={working}
            onBack={() => goTo(2)}
          />
        )}
        {active === 4 && (
          <StagingStep
            artifactReady={artifactReady}
            staging={staging}
            detail={detail}
            storageSetupRequired={storageSetupRequired}
            busy={busy}
            working={working}
            canStartStaging={setup.canStartStaging}
            retry={() => {
              void setup.retry();
            }}
            edit={setup.edit}
          />
        )}
        {setup.editing && !artifactReady && (
          <Button variant="plain" disabled={working} onClick={setup.cancelEdit}>
            Cancel changes
          </Button>
        )}
        {setup.error && <Notice tone="error">{setup.error}</Notice>}
      </div>
    </Card>
  );
}
