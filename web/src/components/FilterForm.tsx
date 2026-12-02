import { useState, type ReactNode } from "react";

import { formQuery } from "@/lib/forms";

import { Button } from "./Button";
import { Notice } from "./Notice";

interface FilterFormProps {
  names: readonly string[];
  apply: (filters: URLSearchParams) => void;
  validate: (filters: URLSearchParams) => string;
  children: ReactNode;
  readError?: string;
  onClear?: () => void;
  compact?: boolean;
}

export function FilterForm({
  names,
  apply,
  validate,
  children,
  readError,
  onClear,
  compact = false,
}: FilterFormProps) {
  const [error, setError] = useState("");

  return (
    <form
      className={compact ? "mb-4 space-y-3" : "space-y-4"}
      onSubmit={(event) => {
        event.preventDefault();
        const filters = formQuery(new FormData(event.currentTarget), names);
        const reason = validate(filters);
        setError(reason);
        if (!reason) apply(filters);
      }}
      onReset={() => {
        setError("");
        onClear?.();
        apply(new URLSearchParams());
      }}
    >
      {children}
      {(error || readError) && <Notice tone="error">{error || readError}</Notice>}
      <div className="flex flex-wrap items-center gap-2">
        <Button type="submit" compact={compact} variant={compact ? "secondary" : "primary"}>
          Apply filters
        </Button>
        <Button type="reset" compact={compact} variant="plain">
          Clear filters
        </Button>
      </div>
    </form>
  );
}
