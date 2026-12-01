import { lazy, Suspense } from "react";
import { muted, Page, PageHeading } from "./ui";

const Benchmarks = lazy(() => import("./benchmarks").then(module => ({ default: module.Benchmarks })));
const BenchmarkDetail = lazy(() => import("./benchmarks").then(module => ({ default: module.BenchmarkDetail })));
const ApiKeys = lazy(() => import("./api-keys").then(module => ({ default: module.ApiKeys })));
const WorkerSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.WorkerSettings })));
const NebiusSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.NebiusSettings })));
const Users = lazy(() => import("./users").then(module => ({ default: module.Users })));

const tabs = [
  ["worker", "Worker"],
  ["nebius", "Nebius"],
  ["benchmarks", "Benchmarks"],
  ["keys", "API keys"],
  ["users", "Users"],
] as const;

export function Settings({ admin, benchmarkId }: { admin: boolean; benchmarkId?: string }) {
  const visible = admin ? tabs : tabs.filter(([id]) => id === "keys");
  const requested = benchmarkId ? "benchmarks" : new URLSearchParams(window.location.search).get("tab");
  const active = visible.find(([id]) => id === requested)?.[0] ?? (admin ? "worker" : "keys");
  return <Page>
    <PageHeading title="Settings" />
    <nav aria-label="Settings" className="flex flex-wrap gap-1 border-b border-slate-200">
      {visible.map(([id, label]) => <a key={id} href={`/settings?tab=${id}`}
        aria-current={active === id ? "page" : undefined}
        className="mb-[-1px] border-b-2 border-transparent px-3 py-2.5 text-sm font-medium text-slate-600 hover:text-slate-950 aria-[current=page]:border-accent aria-[current=page]:text-accent">
        {label}
      </a>)}
    </nav>
    <Suspense fallback={<p className={muted}>Loading settings…</p>}>
      {active === "worker" ? <WorkerSettings /> :
        active === "nebius" ? <NebiusSettings /> :
        active === "benchmarks" ? benchmarkId ? <BenchmarkDetail key={benchmarkId} id={benchmarkId} /> : <Benchmarks /> :
        active === "users" ? <Users /> : <ApiKeys admin={admin} />}
    </Suspense>
  </Page>;
}
