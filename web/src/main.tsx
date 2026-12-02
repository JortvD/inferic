import { lazy, Suspense, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { apiFetch, errorMessage, post } from "./api";
import { loginUrl, SignIn, type Session } from "./sign-in";
import { Button, container, muted, Notice, Page } from "./ui";
import { followDashboardLink, navigate, scrollToLocation, useLocation } from "./navigation";
import "./style.css";

const Home = lazy(() => import("./home"));
const Dashboard = lazy(() => import("./dashboard").then(module => ({ default: module.Dashboard })));
const WorkerDetails = lazy(() => import("./worker-history").then(module => ({ default: module.WorkerDetails })));
const WorkerHistory = lazy(() => import("./worker-history").then(module => ({ default: module.WorkerHistory })));
const ApiKeys = lazy(() => import("./api-keys").then(module => ({ default: module.ApiKeys })));
const Settings = lazy(() => import("./settings").then(module => ({ default: module.Settings })));

const Requests = lazy(() => import("./requests").then(module => ({ default: module.Requests })));

const nav = [
  { href: "/", label: "Dashboard" },
  { href: "/requests", label: "Requests" },
  { href: "/workers", label: "Workers" },
  { href: "/keys", label: "Keys" },
  { href: "/settings", label: "Settings" },
];

function legacyPage(path: string) {
  const params = new URLSearchParams(window.location.search);
  const benchmarkId = /^\/benchmarks\/([^/]+)$/.exec(path)?.[1];
  let target: string;
  if (path === "/settings" && params.get("tab") === "keys") {
    params.delete("tab");
    target = "/keys";
  } else if (benchmarkId) {
    target = `/settings/benchmarks/${benchmarkId}`;
  } else if (path === "/benchmarks") {
    params.set("tab", "benchmarks");
    target = "/settings";
  } else {
    return null;
  }
  const query = params.toString();
  return target + (query ? "?" + query : "") + window.location.hash;
}

function App() {
  const location = useLocation();
  useEffect(() => {
    scrollToLocation();
    window.addEventListener("popstate", scrollToLocation);
    return () => window.removeEventListener("popstate", scrollToLocation);
  }, []);
  const pathname = location.pathname.replace(/\/$/, "") || "/";
  const legacy = legacyPage(pathname);
  if (legacy) return <LegacyRedirect target={legacy} />;
  if (pathname === "/signup") return <SignIn signup />;
  if (pathname === "/login") return <SignIn />;
  return <SessionApp pathname={pathname} />;
}

function LegacyRedirect({ target }: { target: string }) {
  useEffect(() => navigate(target, { replace: true }), [target]);
  return null;
}

function SessionApp({ pathname }: { pathname: string }) {
  const [session, setSession] = useState<Session | null>();
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    let pending: AbortController | undefined;
    function expired() {
      pending?.abort();
      pending = undefined;
      setSession(null);
      setError("");
    }

    async function refresh() {
      if (pending) return;
      const request = new AbortController();
      pending = request;
      try {
        const response = await apiFetch("/api/auth/session", { signal: request.signal });
        if (request.signal.aborted) return;
        if (response.status === 401) { expired(); return; }
        if (!response.ok) throw new Error(`Could not check your session (HTTP ${response.status}).`);
        const user: Session = await response.json();
        if (!request.signal.aborted) {
          setSession(user);
          setError("");
        }
      } catch (error) {
        if (!request.signal.aborted) setError(errorMessage(error));
      } finally {
        if (pending === request) pending = undefined;
      }
    }
    void refresh();
    const timer = window.setInterval(refresh, 30_000);
    window.addEventListener("focus", refresh);
    window.addEventListener("inferic-session-expired", expired);
    return () => {
      pending?.abort();
      window.clearInterval(timer);
      window.removeEventListener("focus", refresh);
      window.removeEventListener("inferic-session-expired", expired);
    };
  }, [retry]);

  useEffect(() => {
    if (session === null && pathname !== "/") window.location.replace(loginUrl());
  }, [pathname, session]);

  if (session) return <SignedInApp pathname={pathname} session={session} sessionError={error} />;
  if (session === null && pathname === "/") {
    return <Suspense fallback={<Page><p className={muted}>Loading Inferic…</p></Page>}><Home /></Suspense>;
  }
  if (error) return <Page>
    <Notice tone="error">{error}</Notice>
    <Button onClick={() => { setError(""); setRetry(retry + 1); }}>Retry</Button>
  </Page>;
  return <Page><p className={muted} role="status">{session === null ? "Opening sign in…" : "Checking your session…"}</p></Page>;
}

function SignedInApp({ pathname, session, sessionError }: {
  pathname: string;
  session: Session;
  sessionError: string;
}) {
  const [logoutError, setLogoutError] = useState("");
  const [signingOut, setSigningOut] = useState(false);
  const [hideIneligible, setHideIneligible] = useState(false);

  const admin = session.role === "admin";
  const workerId = /^\/workers\/([^/]+)$/.exec(pathname)?.[1];
  const benchmarkId = /^\/settings\/benchmarks\/([^/]+)$/.exec(pathname)?.[1];
  const activeNav = pathname === "/settings" || benchmarkId ? "/settings" : pathname === "/workers" || workerId ? "/workers" : pathname === "/keys" || pathname === "/requests" ? pathname : "/";
  const canAccess = admin || (activeNav !== "/workers" && activeNav !== "/settings");
  return <>
    <header className="border-b border-slate-200 bg-white">
      <div className={container + " flex min-h-16 flex-wrap items-center gap-x-4 gap-y-2 py-2.5 sm:gap-x-8"}>
        <a href="/" className="inline-flex items-center gap-2.5 text-lg font-semibold tracking-tight text-slate-950">
          <span aria-hidden="true" className="grid size-8 place-items-center rounded-lg bg-slate-950 font-mono text-base text-white">I</span>
          Inferic
        </a>
        <nav aria-label="Main navigation" className="order-3 flex w-full flex-wrap gap-1 sm:order-none sm:w-auto">
          {nav.filter(entry => admin || entry.href === "/" || entry.href === "/keys" || entry.href === "/requests").map(({ href, label }) => <a key={href} href={href}
            aria-current={activeNav === href ? "page" : undefined}
            className="rounded-lg px-3 py-2 text-sm font-medium text-slate-600 hover:bg-slate-100 hover:text-slate-950 aria-[current=page]:bg-blue-50 aria-[current=page]:text-accent">
            {label}
          </a>)}
        </nav>
        <div className="ml-auto flex items-center gap-3">
          <span className="max-w-24 truncate text-sm text-slate-600 sm:max-w-48" title={session.username}>{session.username}</span>
          <Button variant="plain" disabled={signingOut} onClick={async () => {
            setSigningOut(true);
            setLogoutError("");
            try {
              await post("/api/auth/logout", {});
              window.location.replace("/");
            } catch (error) {
              if ((await apiFetch("/api/auth/session").catch(() => null))?.status === 401) window.location.replace("/");
              else { setLogoutError(errorMessage(error)); setSigningOut(false); }
            }
          }}>Sign out</Button>
        </div>
      </div>
    </header>
    {(logoutError || sessionError) && <div className={container + " pt-4"}><Notice tone="error">{logoutError || sessionError}</Notice></div>}
    <Suspense fallback={<main className={container + " py-8"}>Loading…</main>}>
      {!canAccess ? <Page><Notice tone="warning">Administrator access is required.</Notice></Page> :
        activeNav === "/settings" ? <Settings benchmarkId={benchmarkId} /> :
        activeNav === "/requests" ? <Requests admin={admin} /> :
        activeNav === "/keys" ? <ApiKeys admin={admin} /> :
          workerId ? <WorkerDetails key={workerId} id={workerId} /> :
            activeNav === "/workers" ? <WorkerHistory /> : <Dashboard gateway={session.gateway} admin={admin} hideIneligible={hideIneligible} setHideIneligible={setHideIneligible} />}
    </Suspense>
  </>;
}

document.addEventListener("click", followDashboardLink);
createRoot(document.getElementById("root")!).render(<App />);
