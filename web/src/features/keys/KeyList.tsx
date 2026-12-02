import { useEffect, type ReactNode } from "react";

import { Card } from "@/components/Card";
import { Pagination } from "@/components/Pagination";
import type { Cost } from "@/features/costs/types";
import { navigate } from "@/lib/navigation";

import { administratorOwner, keysUrl, type StatusFilter } from "./filters";
import { KeyFilters } from "./KeyFilters";
import { KeyResults } from "./KeyResults";
import type { ApiKey } from "./types";

interface KeyListProps {
  admin: boolean;
  keys: ApiKey[] | undefined;
  readError: string;
  costs: Record<string, Cost> | undefined;
  costError: string;
  period: ReactNode;
  owner: string;
  status: StatusFilter;
  requestedPage: number;
  pageSize: number;
  onRevoked: (ids: string[]) => void;
}

export function KeyList({
  admin,
  keys,
  readError,
  costs,
  costError,
  period,
  owner,
  status,
  requestedPage,
  pageSize,
  onRevoked,
}: KeyListProps) {
  const owners = Array.from(new Set(keys?.flatMap((key) => (key.owner == null ? [] : [key.owner])))).sort(
    (a, b) => a.localeCompare(b),
  );
  const owned = keys?.filter((key) => !owner || (key.owner ?? administratorOwner) === owner);
  const matching = owned?.filter((key) => status === "all" || key.status === status);
  const activeCount = owned?.filter((key) => key.status === "active").length;
  const page = Math.min(requestedPage, Math.max(1, Math.ceil((matching?.length ?? 0) / pageSize)));
  const visible = matching?.slice((page - 1) * pageSize, page * pageSize);
  useEffect(() => {
    if (keys && requestedPage !== page) {
      navigate(keysUrl(owner, status, page, pageSize), { scroll: false, replace: true });
    }
  }, [keys, owner, page, pageSize, requestedPage, status]);

  return (
    <Card>
      <KeyFilters
        admin={admin}
        owner={owner}
        owners={owners}
        status={status}
        activeCount={activeCount}
        onOwnerChange={(user) => navigate(keysUrl(user, status, 1, pageSize), { scroll: false })}
        onStatusChange={(filter) => navigate(keysUrl(owner, filter, 1, pageSize), { scroll: false })}
        period={period}
      />
      <KeyResults
        key={JSON.stringify([admin, owner, status])}
        tableKey={`${page}/${pageSize}`}
        admin={admin}
        keys={keys}
        visible={visible}
        readError={readError}
        costs={costs}
        costError={costError}
        onRevoked={onRevoked}
      />
      <Pagination
        label="API key pages"
        item="keys"
        page={page}
        pageSize={pageSize}
        total={matching?.length}
        onPage={(next) => navigate(keysUrl(owner, status, next, pageSize), { scroll: false })}
        onPageSize={(size) => navigate(keysUrl(owner, status, 1, size), { scroll: false })}
      />
    </Card>
  );
}
