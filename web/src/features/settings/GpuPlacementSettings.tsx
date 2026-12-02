import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { SettingsForm } from "@/components/SettingsForm";
import { useGatewayStatus } from "@/features/gateway/useGatewayStatus";

import { PlacementSettings } from "./PlacementSettings";
import { Loading } from "./SettingsLoading";
import { SpotPenaltyForm } from "./SpotPenaltyForm";

const gpuNames: Record<string, string> = {
  "gpu-b200-sxm": "B200",
  "gpu-b200-sxm-a": "B200 (A)",
  "gpu-b300-sxm": "B300",
  "gpu-h100-sxm": "H100",
  "gpu-h200-sxm": "H200",
  "gpu-rtx6000": "RTX PRO 6000",
  "gpu-rtx6000-a": "RTX PRO 6000 (A)",
};

export default function GpuPlacementSettings() {
  const { status, loadError, refresh } = useGatewayStatus();
  if (!status) return <Loading error={loadError} />;
  return (
    <>
      {loadError && <Notice tone="warning">{loadError}</Notice>}
      <PlacementSettings key={String(status.configured)} configured={status.configured} />
      <SettingsForm
        id="gpu-scores"
        title="GPU performance scores"
        endpoint="/api/worker/gpu-scores"
        version={JSON.stringify(status.gpu_scores)}
        refresh={refresh}
        description="Inferic tries the highest score per dollar first. Equal value favors the higher score. Every GPU starts at 1."
        payload={(values) => ({
          scores: Object.fromEntries([...values].map(([platform, score]) => [platform, Number(score)])),
        })}
      >
        <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
          {Object.entries(status.gpu_scores).map(([platform, score]) => (
            <Field key={platform} label={gpuNames[platform] ?? platform}>
              <Input
                type="number"
                name={platform}
                min="0.001"
                max="1000000"
                step="0.001"
                defaultValue={score}
                required
              />
            </Field>
          ))}
        </div>
      </SettingsForm>
      <SpotPenaltyForm settings={status.spot_penalty} refresh={refresh} />
    </>
  );
}
