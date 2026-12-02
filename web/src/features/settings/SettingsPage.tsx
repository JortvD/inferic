import { lazy, Suspense, useEffect } from "react";

import { Page } from "@/components/Page";
import { PageHeading } from "@/components/PageHeading";
import { muted } from "@/components/styles";
import { navigate, useLocation } from "@/lib/navigation";

import { resolveSection } from "./sections";
import { SettingsNavigation } from "./SettingsNavigation";

const BenchmarkDetail = lazy(() => import("@/features/benchmarks/BenchmarkDetail"));

export default function SettingsPage({ benchmarkId }: { benchmarkId: string | undefined }) {
  const { searchParams, hash } = useLocation();
  const requested = searchParams.get("tab");
  const legacyCosts = !benchmarkId && hash === "#cost-rates" && requested !== "costs";
  const section = resolveSection(benchmarkId ? "benchmarks" : legacyCosts ? "costs" : requested);
  const SectionPage = section.Page;

  useEffect(() => {
    if (legacyCosts) navigate("/settings?tab=costs#cost-rates", { replace: true });
  }, [legacyCosts]);

  return (
    <Page wide>
      <PageHeading title="Settings" />
      <div className="grid items-start gap-5 md:grid-cols-[12rem_minmax(0,1fr)] lg:grid-cols-[14rem_minmax(0,1fr)] lg:gap-8">
        <SettingsNavigation active={section.id} />
        <div className="min-w-0 space-y-4">
          {!benchmarkId && (
            <div>
              <h2 className="text-xl font-semibold tracking-tight text-slate-950 sm:text-2xl">
                {section.label}
              </h2>
              <p className={"mt-1 " + muted}>{section.description}</p>
            </div>
          )}
          <Suspense
            fallback={
              <p className={muted} role="status">
                Loading settings…
              </p>
            }
          >
            {benchmarkId ? (
              <BenchmarkDetail key={benchmarkId} id={benchmarkId} />
            ) : (
              <SectionPage key={section.id === "benchmarks" ? searchParams.get("before") : section.id} />
            )}
          </Suspense>
        </div>
      </div>
    </Page>
  );
}
