import { isDashboardPath } from "@/lib/navigation";

export interface Session {
  username: string;
  role: "admin" | "user";
  gateway: string;
}

export function loginUrl() {
  const { pathname, search, hash } = window.location;
  if (pathname === "/" && !search && !hash) return "/login";
  return `/login?${new URLSearchParams({ next: pathname + search + hash })}`;
}

export function afterLogin() {
  const target = new URLSearchParams(window.location.search).get("next");
  if (target?.startsWith("/")) {
    try {
      const url = new URL(target, window.location.origin);
      if (url.origin === window.location.origin && isDashboardPath(url.pathname)) {
        return url.pathname + url.search + url.hash;
      }
    } catch {
      return "/";
    }
  }
  return "/";
}
