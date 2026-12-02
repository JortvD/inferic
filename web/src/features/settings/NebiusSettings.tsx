import { Badge } from "@/components/Badge";
import { Card } from "@/components/Card";
import { Facts } from "@/components/Facts";
import { Notice } from "@/components/Notice";
import { useGatewayStatus } from "@/features/gateway/useGatewayStatus";
import { NebiusSetup } from "@/features/nebius/NebiusSetup";

import { Loading } from "./SettingsLoading";

export default function NebiusSettings() {
  const { status, loadError, refresh } = useGatewayStatus();
  if (!status) return <Loading error={loadError} />;
  const { worker } = status;
  return (
    <>
      {loadError && <Notice tone="warning">{loadError}</Notice>}
      {(!status.artifact_ready || worker.staging) && (
        <NebiusSetup
          busy={status.installing}
          configured={status.configured}
          bucketProject={status.bucket_project}
          artifactReady={status.artifact_ready}
          staging={worker.staging}
          detail={worker.detail}
          storageSetupRequired={worker.state === "object_storage_setup_required"}
          gateway={status.gateway}
          refresh={refresh}
        />
      )}
      {status.artifact_ready && !worker.staging && (
        <Card
          title="Cloud connection"
          titleId="cloud-connection-title"
          titleAside={<Badge tone="success">Ready</Badge>}
        >
          <Facts
            rows={[
              ["Nebius", "Connected"],
              ["Object Storage", status.bucket_project ? <code>{status.bucket_project}</code> : "Ready"],
            ]}
          />
        </Card>
      )}
    </>
  );
}
