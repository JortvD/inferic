import { lazy, Suspense, useEffect } from "react";
import { navigate, useLocation } from "./navigation";
import { muted, Page, PageHeading, Select } from "./ui";

const Benchmarks = lazy(() => import("./benchmarks").then(module => ({ default: module.Benchmarks })));
const BenchmarkDetail = lazy(() => import("./benchmarks").then(module => ({ default: module.BenchmarkDetail })));
const WorkerSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.WorkerSettings })));
const InferenceSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.InferenceSettings })));
const GpuPlacementSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.GpuPlacementSettings })));
const NebiusSettings = lazy(() => import("./infrastructure-settings").then(module => ({ default: module.NebiusSettings })));
const CostRates = lazy(() => import("./costs").then(module => ({ default: module.CostRates })));
const Users = lazy(() => import("./users").then(module => ({ default: module.Users })));

const groups = [
  { title: "Runtime", entries: [
    { id: "worker", label: "Worker", description: "Manage launches, idle time, and shutdown." },
    { id: "inference", label: "Inference", description: "Set model context, Codex compaction, and request capacity." },
    { id: "benchmarks", label: "Benchmarks", description: "Compare inference profiles using the same GPU and pinned Qwen model." },
  ] },
  { title: "Cloud", entries: [
    { id: "nebius", label: "Nebius", description: "Connect a Nebius service account and configure private checkpoint storage." },
    { id: "placement", label: "GPU placement", description: "Set where workers can launch and how Inferic ranks spot offers." },
    { id: "costs", label: "Costs", description: "Set the cloud rates used in inference cost estimates." },
  ] },
  { title: "Access", entries: [
    { id: "users", label: "Users", description: "Invite people to the dashboard and manage existing accounts." },
  ] },
] as const;
const destinations = groups.flatMap(group => [...group.entries]);

export function Settings({ benchmarkId }: { benchmarkId?: string }) {
  const { searchParams, hash } = useLocation();
  const requested = searchParams.get("tab");
  const legacyCosts = !benchmarkId && hash === "#cost-rates" && requested !== "costs";
  const active = benchmarkId ? "benchmarks" : legacyCosts ? "costs" : requested;
  const section = destinations.find(entry => entry.id === active) ?? destinations[0];

  useEffect(() => {
    if (legacyCosts) navigate("/settings?tab=costs#cost-rates", { replace: true });
  }, [legacyCosts]);

  return <Page wide>
    <PageHeading title="Settings" />
    <div className="grid items-start gap-5 md:grid-cols-[12rem_minmax(0,1fr)] lg:grid-cols-[14rem_minmax(0,1fr)] lg:gap-8">
      <label className="grid gap-1.5 text-sm font-medium text-slate-800 md:hidden">
        Settings section
        <Select value={section.id} onChange={event => navigate(`/settings?tab=${event.currentTarget.value}`)}>
          {groups.map(group => <optgroup key={group.title} label={group.title}>
            {group.entries.map(entry => <option key={entry.id} value={entry.id}>{entry.label}</option>)}
          </optgroup>)}
        </Select>
      </label>
      <nav aria-label="Settings" className="hidden space-y-4 rounded-xl border border-slate-200 bg-white p-3 shadow-xs md:block">
        {groups.map(group => <div key={group.title}>
          <div className="px-2.5 pb-1 text-xs font-semibold text-slate-500">{group.title}</div>
          <ul className="space-y-0.5">
            {group.entries.map(entry => <li key={entry.id}>
              <a href={`/settings?tab=${entry.id}`} aria-current={section.id === entry.id ? "page" : undefined}
                className="block rounded-lg px-2.5 py-2 text-sm font-medium text-slate-700 hover:bg-slate-100 aria-[current=page]:bg-blue-50 aria-[current=page]:font-semibold aria-[current=page]:text-accent">
                {entry.label}
              </a>
            </li>)}
          </ul>
        </div>)}
      </nav>
      <div className="min-w-0 space-y-4">
        {!benchmarkId && <div>
          <h2 className="text-xl font-semibold tracking-tight text-slate-950 sm:text-2xl">{section.label}</h2>
          <p className={"mt-1 " + muted}>{section.description}</p>
        </div>}
        <Suspense fallback={<p className={muted} role="status">Loading settings…</p>}>
          {section.id === "worker" ? <WorkerSettings /> :
            section.id === "inference" ? <InferenceSettings /> :
            section.id === "nebius" ? <NebiusSettings /> :
            section.id === "placement" ? <GpuPlacementSettings /> :
            section.id === "costs" ? <CostRates /> :
            section.id === "benchmarks" ? benchmarkId ? <BenchmarkDetail key={benchmarkId} id={benchmarkId} /> :
              <Benchmarks key={searchParams.get("before")} /> :
            <Users />}
        </Suspense>
      </div>
    </div>
  </Page>;
}
