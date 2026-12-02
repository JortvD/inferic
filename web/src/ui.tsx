import { cloneElement, useId, type ButtonHTMLAttributes, type ComponentPropsWithRef, type ReactElement,
  type ReactNode, type SelectHTMLAttributes } from "react";

export const container = "mx-auto w-full max-w-[72rem] px-4 sm:px-7 lg:px-10";
export const link = "font-medium text-accent underline-offset-4 hover:underline";
export const muted = "text-sm leading-relaxed text-slate-600";
const surface = "min-w-0 rounded-xl border border-slate-200/90 bg-white shadow-xs";
const control = "min-w-0 rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 shadow-xs placeholder:text-slate-500 disabled:bg-slate-50 disabled:text-slate-600";

export function Page({ children, wide = false }: { children: ReactNode; wide?: boolean }) {
  return <main className={(wide ? "mx-auto w-full max-w-[96rem] px-4 sm:px-7 lg:px-10" : container) + " space-y-5 py-6 sm:py-8"}>{children}</main>;
}

export function PageHeading({ title, description, action, level = 1 }: {
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  level?: 1 | 2;
}) {
  const Heading = level === 1 ? "h1" : "h2";
  return <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-3">
    <div className="min-w-0">
      <Heading className={"font-semibold tracking-tight text-slate-950 " +
        (level === 1 ? "text-3xl sm:text-[2rem]" : "text-xl sm:text-2xl")}>{title}</Heading>
      {description && <p className={"mt-1 " + muted}>{description}</p>}
    </div>
    {action}
  </div>;
}

export function Card({ title, children, action, titleAside, id, titleId, compact = false }: {
  title?: string;
  children: ReactNode;
  action?: ReactNode;
  titleAside?: ReactNode;
  id?: string;
  titleId?: string;
  compact?: boolean;
}) {
  return <section id={id} className={surface + (compact ? " p-3 sm:p-4" : " p-4 sm:p-6")} aria-labelledby={titleId}>
    {title && <div className={"flex items-center justify-between gap-x-1.5 gap-y-2 sm:gap-x-3 " + (compact ? "mb-2 " : "mb-4 ") + (titleAside ? "" : "flex-wrap")}>
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <h2 id={titleId} className="text-base font-semibold leading-tight tracking-tight text-slate-950">{title}</h2>
        {titleAside}
      </div>
      {action && <div className={"ml-auto min-w-0 " + (titleAside ? "shrink-0" : "")}>{action}</div>}
    </div>}
    {children}
  </section>;
}

const buttonStyles = {
  primary: "border-transparent bg-accent text-white shadow-xs hover:bg-accent-strong",
  secondary: "border-slate-300 bg-white text-slate-800 shadow-xs hover:bg-slate-50",
  plain: "border-transparent text-accent hover:bg-blue-50",
};

export function Button({ variant = "secondary", type = "button", compact = false, className = "", ...props }:
  ButtonHTMLAttributes<HTMLButtonElement> & { variant?: keyof typeof buttonStyles; compact?: boolean }) {
  return <button type={type}
    className={"inline-flex cursor-pointer items-center justify-center rounded-lg border text-center font-semibold transition-colors disabled:cursor-default disabled:opacity-55 " +
      (compact ? "h-8 whitespace-nowrap px-2.5 text-xs " : "min-h-9 px-3 py-1.5 text-sm ") + buttonStyles[variant] + " " + className}
    {...props} />;
}

export function Actions({ children }: { children: ReactNode }) {
  return <div className="flex flex-wrap items-center gap-2.5">{children}</div>;
}

export function Input({ className = "", ...props }: ComponentPropsWithRef<"input">) {
  return <input className={control + " " + className} {...props} />;
}

export function Select({ compact = false, className = "", ...props }:
  SelectHTMLAttributes<HTMLSelectElement> & { compact?: boolean }) {
  const size = compact ? "h-8 min-w-0 rounded-lg border border-slate-300 bg-white px-2.5 text-xs font-semibold text-slate-800 shadow-xs hover:bg-slate-50" : control;
  return <select {...props} className={size + " " + className} />;
}

export function Field({ label, hint, children }: {
  label: string;
  hint?: ReactNode;
  children: ReactElement<{ id?: string; "aria-describedby"?: string }>;
}) {
  const id = useId();
  const hintId = id + "-hint";
  return <div className="grid min-w-0 content-start gap-1.5">
    <label htmlFor={id} className="text-sm font-medium text-slate-800">{label}</label>
    {cloneElement(children, { id, "aria-describedby": hint ? hintId : undefined })}
    {hint && <p id={hintId} className="text-xs leading-relaxed text-slate-600 [overflow-wrap:anywhere]">{hint}</p>}
  </div>;
}

const badgeStyles = {
  neutral: "border-slate-200 bg-slate-50 text-slate-700",
  active: "border-blue-200 bg-blue-50 text-blue-800",
  success: "border-emerald-200 bg-emerald-50 text-emerald-800",
  warning: "border-amber-200 bg-amber-50 text-amber-900",
  error: "border-rose-200 bg-rose-50 text-rose-800",
};

export function Badge({ tone = "neutral", children }: { tone?: keyof typeof badgeStyles; children: ReactNode }) {
  return <span className={"inline-flex w-fit items-center rounded-full border px-2.5 py-0.5 text-xs font-semibold whitespace-nowrap " + badgeStyles[tone]}>{children}</span>;
}

export function Notice({ tone = "info", title, children }: {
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
  return <div role={tone === "error" ? "alert" : tone === "info" ? undefined : "status"}
    className={"space-y-2 rounded-lg border px-3.5 py-3 text-sm leading-relaxed [overflow-wrap:anywhere] " + styles[tone]}>
    {title && <p className="font-semibold">{title}</p>}
    {children}
  </div>;
}

export function Facts({ rows }: { rows: readonly (readonly [string, ReactNode])[] }) {
  return <dl className="divide-y divide-slate-100 text-sm">
    {rows.map(([label, value], index) => <div key={label + "-" + index}
      className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] items-baseline gap-3 py-2.5 first:pt-0 last:pb-0">
      <dt className="text-slate-600">{label}</dt>
      <dd className="text-right font-medium text-slate-800 tabular-nums [overflow-wrap:anywhere]">{value}</dd>
    </div>)}
  </dl>;
}

export function MetricTiles({ stats }: { stats: readonly (readonly [string, ReactNode])[] }) {
  return <dl className="grid gap-2 min-[375px]:grid-cols-2 lg:grid-cols-3">
    {stats.map(([label, value]) => <div key={label} className="min-w-0 rounded-lg bg-slate-50 px-3 py-2.5 ring-1 ring-inset ring-slate-200">
      <dt className="text-xs text-slate-600">{label}</dt>
      <dd className="mt-1 text-sm font-medium leading-snug tabular-nums text-slate-950">{value}</dd>
    </div>)}
  </dl>;
}

export function DataTable({ label, columns, children, compact = false }: {
  label: string; columns: readonly (string | { label: string; content: ReactNode })[]; children: ReactNode; compact?: boolean;
}) {
  return <div className="relative overflow-x-auto rounded-lg border border-slate-200" tabIndex={0} role="region" aria-label={label}>
    <table className="w-full border-collapse text-left text-sm tabular-nums">
      <thead className="bg-slate-50 text-xs font-medium whitespace-nowrap text-slate-700">
        <tr>{columns.map(column => <th key={typeof column === "string" ? column : column.label} scope="col"
          className={compact ? "px-3 py-2 font-semibold" : "px-3.5 py-2.5 font-semibold"}>
          {typeof column === "string" ? column : column.content}
        </th>)}</tr>
      </thead>
      <tbody className={"divide-y divide-slate-100 border-t border-slate-200 [&_tr:hover]:bg-slate-50/80 " +
        (compact ? "[&_td]:px-3 [&_td]:py-1.5" : "[&_td]:px-3.5 [&_td]:py-2.5")}>{children}</tbody>
    </table>
  </div>;
}
