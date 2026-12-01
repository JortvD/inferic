import { lazy, Suspense } from "react";
import { createRoot } from "react-dom/client";
import { Dashboard } from "./dashboard";
import { ApiKeys } from "./api-keys";
import { container } from "./ui";
import { WorkerDetails, WorkerHistory } from "./worker-history";
import "./style.css";

const Benchmarks = lazy(() => import("./benchmarks").then(module => ({ default: module.Benchmarks })));
const BenchmarkDetail = lazy(() => import("./benchmarks").then(module => ({ default: module.BenchmarkDetail })));

const nav = [
  { href: "/", label: "Dashboard" },
  { href: "/workers", label: "Workers" },
  { href: "/benchmarks", label: "Benchmarks" },
  { href: "/keys", label: "API keys" },
];

function App() {
  const pathname = window.location.pathname.replace(/\/$/, "");
  const workerId = /^\/workers\/([^/]+)$/.exec(pathname)?.[1];
  const benchmarkId = /^\/benchmarks\/([^/]+)$/.exec(pathname)?.[1];
  const activeNav = pathname === "/benchmarks" || benchmarkId ? "/benchmarks" : pathname === "/workers" || workerId ? "/workers" : pathname === "/keys" ? "/keys" : "/";
  return <>
    <header className="border-b border-slate-200 bg-white">
      <div className={container + " flex min-h-16 flex-wrap items-center justify-between gap-x-3 gap-y-2 py-2 sm:justify-start sm:gap-x-10"}>
        <a href="/" className="inline-flex items-center gap-2.5 text-lg font-semibold tracking-tight text-slate-950">
          <span aria-hidden="true" className="grid size-8 place-items-center rounded-lg bg-slate-950 font-mono text-base text-white">I</span>
          Inferic
        </a>
        <nav aria-label="Main navigation" className="flex flex-wrap items-center gap-1">
          {nav.map(({ href, label }) => <a key={href} href={href} aria-current={activeNav === href ? "page" : undefined}
            className="rounded-lg px-3 py-2 text-sm font-medium text-slate-600 hover:bg-slate-100 hover:text-slate-950 aria-[current=page]:bg-blue-50 aria-[current=page]:text-accent">
            {label}
          </a>)}
        </nav>
      </div>
    </header>
    <Suspense fallback={<main className={container + " py-8"}>Loading…</main>}>
      {benchmarkId ? <BenchmarkDetail key={benchmarkId} id={benchmarkId} /> :
        pathname === "/benchmarks" ? <Benchmarks /> : workerId ? <WorkerDetails id={workerId} /> :
          pathname === "/workers" ? <WorkerHistory /> : pathname === "/keys" ? <ApiKeys /> : <Dashboard />}
    </Suspense>
  </>;
}

createRoot(document.getElementById("root")!).render(<App />);
