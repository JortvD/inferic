import { lazy, Suspense, useEffect } from "react";

import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { Page } from "@/components/Page";
import { muted } from "@/components/styles";
import { loginUrl } from "@/features/auth/session";
import { useSession } from "@/features/auth/useSession";

import { SignedInApp } from "./DashboardShell";

const Home = lazy(() => import("@/features/home/Home"));

export function SessionApp({ pathname }: { pathname: string }) {
  const { session, error, retry } = useSession();

  useEffect(() => {
    if (session === null && pathname !== "/") window.location.replace(loginUrl());
  }, [pathname, session]);

  if (session) return <SignedInApp pathname={pathname} session={session} sessionError={error} />;
  if (session === null && pathname === "/") {
    return (
      <Suspense
        fallback={
          <Page>
            <p className={muted}>Loading Inferic…</p>
          </Page>
        }
      >
        <Home />
      </Suspense>
    );
  }
  if (error)
    return (
      <Page>
        <Notice tone="error">{error}</Notice>
        <Button onClick={retry}>Retry</Button>
      </Page>
    );
  return (
    <Page>
      <p className={muted} role="status">
        {session === null ? "Opening sign in…" : "Checking your session…"}
      </p>
    </Page>
  );
}
