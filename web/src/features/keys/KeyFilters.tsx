import type { ReactNode } from "react";

import { Actions } from "@/components/Actions";
import { Select } from "@/components/Select";

import { administratorOwner, readStatus, type StatusFilter } from "./filters";

interface KeyFiltersProps {
  admin: boolean;
  owner: string;
  owners: string[];
  status: StatusFilter;
  activeCount: number | undefined;
  onOwnerChange: (owner: string) => void;
  onStatusChange: (status: StatusFilter) => void;
  period: ReactNode;
}

export function KeyFilters({
  admin,
  owner,
  owners,
  status,
  activeCount,
  onOwnerChange,
  onStatusChange,
  period,
}: KeyFiltersProps) {
  return (
    <div className="mb-3 flex flex-wrap items-center justify-between gap-3">
      <Actions>
        {admin && (
          <Select
            compact
            aria-label="Filter keys by user"
            value={owner}
            onChange={(event) => onOwnerChange(event.currentTarget.value)}
          >
            <option value="">All users</option>
            <option value={administratorOwner}>Administrator</option>
            {owner && owner !== administratorOwner && !owners.includes(owner) && (
              <option value={owner}>{owner}</option>
            )}
            {owners.map((user) => (
              <option key={user} value={user}>
                {user}
              </option>
            ))}
          </Select>
        )}
        <Select
          compact
          aria-label="Filter keys by status"
          value={status}
          onChange={(event) => onStatusChange(readStatus(event.currentTarget.value))}
        >
          <option value="all">All statuses</option>
          <option value="active">Active</option>
          <option value="expired">Expired</option>
          <option value="revoked">Revoked</option>
        </Select>
        {activeCount !== undefined && (
          <span className="whitespace-nowrap text-xs text-slate-600">{activeCount} active</span>
        )}
      </Actions>
      {period}
    </div>
  );
}
