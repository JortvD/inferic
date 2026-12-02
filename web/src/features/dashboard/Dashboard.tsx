import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { muted } from "@/components/styles";
import { useGatewayStatus } from "@/features/gateway/useGatewayStatus";

import { DashboardCosts } from "./DashboardCosts";
import { DashboardWorker } from "./DashboardWorker";
import { InferenceUrl } from "./InferenceUrl";
import { OffersTable, type OfferFilter } from "./OffersTable";

interface DashboardProps extends OfferFilter {
  gateway: string;
  admin: boolean;
}

export default function Dashboard({ gateway, admin, ...filter }: DashboardProps) {
  return admin ? (
    <AdminDashboard gateway={gateway} {...filter} />
  ) : (
    <Page>
      <InferenceUrl gateway={gateway} />
      <DashboardCosts admin={false} />
    </Page>
  );
}

function AdminDashboard({ gateway, ...filter }: Omit<DashboardProps, "admin">) {
  const { status, loadError } = useGatewayStatus();
  return (
    <Page>
      <InferenceUrl gateway={gateway} />
      {status ? (
        <>
          {loadError && <Notice tone="warning">{loadError} Showing the last available status.</Notice>}
          <DashboardWorker status={status} />
          <DashboardCosts admin />
          <OffersTable worker={status.worker} scores={status.gpu_scores} {...filter} />
        </>
      ) : loadError ? (
        <Notice tone="error">{loadError}</Notice>
      ) : (
        <p className={muted}>Connecting to the gateway…</p>
      )}
    </Page>
  );
}
