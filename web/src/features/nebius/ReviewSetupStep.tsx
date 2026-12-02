import { Facts } from "@/components/Facts";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { muted } from "@/components/styles";

import { GatewayCheck } from "./GatewayCheck";
import { StepActions } from "./StepActions";
import type { Discovery } from "./types";
import type { useNebiusSetup } from "./useNebiusSetup";

interface ReviewSetupStepProps {
  discovery: Discovery;
  gateway: string;
  working: boolean;
  onBack: () => void;
  review: ReturnType<typeof useNebiusSetup>["review"];
}

export function ReviewSetupStep({ discovery, gateway, working, onBack, review }: ReviewSetupStepProps) {
  const { projectLabel, gatewayCheck, checkError, checking, checkGateway, cap, setCap, install } = review;
  return (
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        void install();
      }}
    >
      <Facts
        rows={[
          ["Service account", <code>{discovery.service_account_id}</code>],
          ["Projects discovered", discovery.projects.length],
          ["Checkpoint storage", projectLabel],
        ]}
      />
      <GatewayCheck
        gateway={gateway}
        result={gatewayCheck}
        error={checkError}
        checking={checking}
        disabled={working}
        check={() => void checkGateway()}
      />
      <fieldset disabled={working} className="min-w-0 space-y-4">
        <div className="max-w-lg">
          <Field
            label="Maximum spot price (USD per GPU-hour)"
            hint="When Codex sends its first request, Inferic ranks eligible spot GPUs by performance per dollar within this limit."
          >
            <Input
              value={cap}
              onChange={(event) => setCap(event.target.value)}
              type="number"
              min="0.01"
              max="100"
              step="0.01"
              placeholder="0.50"
              required
            />
          </Field>
        </div>
        <p className={muted}>
          Setup creates or reuses a private checkpoint bucket. GPU workers fetch the pinned model from Hugging
          Face when they start.
        </p>
        <StepActions back={onBack} submit={working ? "Starting setup…" : "Complete setup"} />
      </fieldset>
    </form>
  );
}
