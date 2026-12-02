import type { ButtonHTMLAttributes } from "react";

const buttonStyles = {
  primary: "border-transparent bg-accent text-white shadow-xs hover:bg-accent-strong",
  secondary: "border-slate-300 bg-white text-slate-800 shadow-xs hover:bg-slate-50",
  plain: "border-transparent text-accent hover:bg-blue-50",
  danger: "border-transparent bg-rose-700 text-white shadow-xs hover:bg-rose-800",
  "danger-plain": "border-transparent text-rose-700 hover:bg-rose-50",
};

export function Button({
  variant = "secondary",
  type = "button",
  compact = false,
  className = "",
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { variant?: keyof typeof buttonStyles; compact?: boolean }) {
  return (
    <button
      type={type}
      className={
        "inline-flex cursor-pointer items-center justify-center rounded-lg border text-center font-semibold transition-colors disabled:cursor-default disabled:opacity-55 " +
        (compact ? "h-8 whitespace-nowrap px-2.5 text-xs " : "min-h-9 px-3 py-1.5 text-sm ") +
        buttonStyles[variant] +
        " " +
        className
      }
      {...props}
    />
  );
}
