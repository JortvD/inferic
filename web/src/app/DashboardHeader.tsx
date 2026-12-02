import { useState } from "react";

import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { container } from "@/components/styles";
import type { Session } from "@/features/auth/session";
import { apiFetch, errorMessage, post } from "@/lib/api";

import type { DashboardPath } from "./routes";

const dashboardNav: { href: DashboardPath; label: string; adminOnly?: boolean }[] = [
  { href: "/", label: "Dashboard" },
  { href: "/requests", label: "Requests" },
  { href: "/workers", label: "Workers", adminOnly: true },
  { href: "/keys", label: "Keys" },
  { href: "/settings", label: "Settings", adminOnly: true },
];

export function DashboardHeader({
  session,
  sessionError,
  active,
}: {
  session: Session;
  sessionError: string;
  active: DashboardPath;
}) {
  const [logoutError, setLogoutError] = useState("");
  const [signingOut, setSigningOut] = useState(false);

  async function signOut() {
    setSigningOut(true);
    setLogoutError("");
    try {
      await post("/api/auth/logout", {});
      window.location.replace("/");
    } catch (error) {
      if ((await apiFetch("/api/auth/session").catch(() => null))?.status === 401)
        window.location.replace("/");
      else {
        setLogoutError(errorMessage(error));
        setSigningOut(false);
      }
    }
  }

  return (
    <>
      <header className="border-b border-slate-200 bg-white">
        <div
          className={container + " flex min-h-16 flex-wrap items-center gap-x-4 gap-y-2 py-2.5 sm:gap-x-8"}
        >
          <a
            href="/"
            className="inline-flex items-center gap-2.5 text-lg font-semibold tracking-tight text-slate-950"
          >
            <span
              aria-hidden="true"
              className="grid size-8 place-items-center rounded-lg bg-slate-950 font-mono text-base text-white"
            >
              I
            </span>
            Inferic
          </a>
          <nav
            aria-label="Main navigation"
            className="order-3 flex w-full flex-wrap gap-1 sm:order-none sm:w-auto"
          >
            {dashboardNav
              .filter((entry) => session.role === "admin" || !entry.adminOnly)
              .map(({ href, label }) => (
                <a
                  key={href}
                  href={href}
                  aria-current={active === href ? "page" : undefined}
                  className="rounded-lg px-3 py-2 text-sm font-medium text-slate-600 hover:bg-slate-100 hover:text-slate-950 aria-[current=page]:bg-blue-50 aria-[current=page]:text-accent"
                >
                  {label}
                </a>
              ))}
          </nav>
          <div className="ml-auto flex items-center gap-3">
            <span className="max-w-24 truncate text-sm text-slate-600 sm:max-w-48" title={session.username}>
              {session.username}
            </span>
            <Button
              variant="plain"
              disabled={signingOut}
              onClick={() => {
                void signOut();
              }}
            >
              Sign out
            </Button>
          </div>
        </div>
      </header>
      {(logoutError || sessionError) && (
        <div className={container + " pt-4"}>
          <Notice tone="error">{logoutError || sessionError}</Notice>
        </div>
      )}
    </>
  );
}
