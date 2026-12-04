import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { link } from "@/components/styles";

import { ArtifactStaging } from "./staging/ArtifactStaging";
import type { StagingStatus } from "./staging/types";

interface StagingStepProps {
  artifactReady: boolean;
  staging: StagingStatus | null;
  detail: string | null;
  storageSetupRequired: boolean;
  busy: boolean;
  working: boolean;
  canStartStaging: boolean;
  retry: () => void;
  edit: () => void;
}

export function StagingStep({
  artifactReady,
  staging,
  detail,
  storageSetupRequired,
  busy,
  working,
  canStartStaging,
  retry,
  edit,
}: StagingStepProps) {
  return artifactReady ? (
    <>
      <Notice tone="success">
        The checkpoint bucket is ready. The next Codex request can start a worker and download the pinned
        Qwen4-35B-A3B-FP8 model from Hugging Face.
      </Notice>
      {staging?.step === "ready" && <ArtifactStaging staging={staging} busy={false} detail={null} />}
      <a href="/#response-gateway" className={link + " text-sm"}>
        Go to Response gateway
      </a>
    </>
  ) : (
    <>
      {storageSetupRequired && !busy ? (
        <Notice>
          Nebius is connected. Set up Object Storage for GPU handoff checkpoints. GPU workers fetch the model from
          Hugging Face.
        </Notice>
      ) : (
        <ArtifactStaging staging={staging} busy={busy || working || !canStartStaging} detail={detail} />
      )}
      {canStartStaging && (
        <Actions>
          <Button variant="primary" onClick={retry} disabled={working}>
            {storageSetupRequired ? "Set up Object Storage" : "Retry Object Storage setup"}
          </Button>
          <Button onClick={edit} disabled={working}>
            Change credentials or price limit
          </Button>
        </Actions>
      )}
    </>
  );
}
