import { lazy, Suspense, useState } from "react";

import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { container } from "@/components/styles";
import type { Session } from "@/features/auth/session";

import { DashboardHeader } from "./DashboardHeader";
import { dashboardRoute, type DashboardRoute } from "./routes";

const Dashboard = lazy(() => import("@/features/dashboard/Dashboard"));

const WorkerDetails = lazy(() => import("@/features/workers/WorkerDetails"));

const WorkerHistory = lazy(() => import("@/features/workers/WorkersPage"));

const ApiKeys = lazy(() => import("@/features/keys/KeysPage"));

const Settings = lazy(() => import("@/features/settings/SettingsPage"));

const Requests = lazy(() => import("@/features/requests/RequestsPage"));

export function SignedInApp({
  pathname,
  session,
  sessionError,
}: {
  pathname: string;
  session: Session;
  sessionError: string;
}) {
  const [hideIneligible, setHideIneligible] = useState(false);
  const admin = session.role === "admin";
  const route = dashboardRoute(pathname);

  function content(route: DashboardRoute) {
    switch (route.path) {
      case "/workers":
        if (!admin) return <AccessRequired />;
        return route.detail ? <WorkerDetails key={route.detail} id={route.detail} /> : <WorkerHistory />;
      case "/settings":
        return admin ? <Settings benchmarkId={route.detail} /> : <AccessRequired />;
      case "/requests":
        return <Requests admin={admin} />;
      case "/keys":
        return <ApiKeys admin={admin} />;
      case "/":
        return (
          <Dashboard
            gateway={session.gateway}
            admin={admin}
            hideIneligible={hideIneligible}
            setHideIneligible={setHideIneligible}
          />
        );
    }
  }

  return (
    <>
      <DashboardHeader session={session} sessionError={sessionError} active={route.path} />
      <Suspense fallback={<main className={container + " py-8"}>Loading…</main>}>{content(route)}</Suspense>
    </>
  );
}

function AccessRequired() {
  return (
    <Page>
      <Notice tone="warning">Administrator access is required.</Notice>
    </Page>
  );
}
