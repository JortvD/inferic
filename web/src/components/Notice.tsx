import type { ReactNode } from "react";

export function Notice({
  tone = "info",
  title,
  children,
}: {
  tone?: "info" | "success" | "warning" | "error";
  title?: string;
  children: ReactNode;
}) {
  const styles = {
    info: "border-slate-200 bg-slate-50 text-slate-700",
    success: "border-emerald-200 bg-emerald-50 text-emerald-900",
    warning: "border-amber-200 bg-amber-50 text-amber-950",
    error: "border-rose-200 bg-rose-50 text-rose-900",
  };
  return (
    <div
      role={tone === "error" ? "alert" : tone === "info" ? undefined : "status"}
      className={
        "space-y-2 rounded-lg border px-3.5 py-3 text-sm leading-relaxed [overflow-wrap:anywhere] " +
        styles[tone]
      }
    >
      {title && <p className="font-semibold">{title}</p>}
      {children}
    </div>
  );
}
