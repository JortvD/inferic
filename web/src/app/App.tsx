import { useEffect } from "react";

import { SignIn } from "@/features/auth/SignIn";
import { followDashboardLink, navigate, scrollToLocation, useLocation } from "@/lib/navigation";

import { legacyPage } from "./routes";
import { SessionApp } from "./SessionApp";

export function App() {
  const location = useLocation();
  useEffect(() => {
    scrollToLocation();
    document.addEventListener("click", followDashboardLink);
    window.addEventListener("popstate", scrollToLocation);
    return () => {
      document.removeEventListener("click", followDashboardLink);
      window.removeEventListener("popstate", scrollToLocation);
    };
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
