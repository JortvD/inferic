export function legacyPage(path: string) {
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

export type DashboardPath = "/" | "/requests" | "/workers" | "/keys" | "/settings";

export type DashboardRoute =
  { path: "/" | "/requests" | "/keys" } | { path: "/workers" | "/settings"; detail: string | undefined };

export function dashboardRoute(pathname: string): DashboardRoute {
  const workerId = /^\/workers\/([^/]+)$/.exec(pathname)?.[1];
  if (pathname === "/workers" || workerId) return { path: "/workers", detail: workerId };
  const benchmarkId = /^\/settings\/benchmarks\/([^/]+)$/.exec(pathname)?.[1];
  if (pathname === "/settings" || benchmarkId) return { path: "/settings", detail: benchmarkId };
  return { path: pathname === "/keys" || pathname === "/requests" ? pathname : "/" };
}
