import { useLocation } from "./navigation";
import { lazy, Suspense } from "react";
import { muted, Page, PageHeading } from "./ui";

const Benchmarks = lazy(() => import("./benchmarks").then(module => ({ default: module.Benchmarks })));
const BenchmarkDetail = lazy(() => import("./benchmarks").then(module => ({ default: module.BenchmarkDetail })));
const WorkerSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.WorkerSettings })));
const InferenceSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.InferenceSettings })));
const NebiusSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.NebiusSettings })));
const Users = lazy(() => import("./users").then(module => ({ default: module.Users })));

const tabs = [
  ["worker", "Worker"],
  ["inference", "Inference"],
  ["nebius", "Nebius"],
  ["benchmarks", "Benchmarks"],
  ["users", "Users"],
] as const;

export function Settings({ benchmarkId }: { benchmarkId?: string }) {
  const { searchParams } = useLocation();
  const requested = benchmarkId ? "benchmarks" : searchParams.get("tab");
  const active = tabs.find(([id]) => id === requested)?.[0] ?? "worker";
  return <Page>
    <PageHeading title="Settings" />
    <nav aria-label="Settings" className="flex flex-wrap gap-1 border-b border-slate-200">
      {tabs.map(([id, label]) => <a key={id} href={`/settings?tab=${id}`}
        aria-current={active === id ? "page" : undefined}
        className="mb-[-1px] border-b-2 border-transparent px-3 py-2.5 text-sm font-medium text-slate-600 hover:text-slate-950 aria-[current=page]:border-accent aria-[current=page]:text-accent">
        {label}
      </a>)}
    </nav>
    <Suspense fallback={<p className={muted}>Loading settings…</p>}>
      {active === "worker" ? <WorkerSettings /> :
        active === "inference" ? <InferenceSettings /> :
        active === "nebius" ? <NebiusSettings /> :
        active === "benchmarks" ? benchmarkId ? <BenchmarkDetail key={benchmarkId} id={benchmarkId} /> : <Benchmarks key={searchParams.get("before")} /> :
        <Users />}
    </Suspense>
  </Page>;
}
