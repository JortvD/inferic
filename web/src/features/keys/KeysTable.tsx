import { Fragment, useState } from "react";

import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { DataTable } from "@/components/DataTable";
import { CostValue } from "@/features/costs/CostValue";
import type { Cost } from "@/features/costs/types";

import { formatTime, keyLabel } from "./format";
import { KeyDetails } from "./KeyDetails";
import type { ApiKey } from "./types";

const statusTone = { active: "success", expired: "warning", revoked: "neutral" } as const;

interface KeysTableProps {
  rows: ApiKey[];
  admin: boolean;
  selectedIds: ReadonlySet<string>;
  costs: Record<string, Cost> | undefined;
  toggle: (ids: string[], checked: boolean) => void;
  onRevoke: (key: ApiKey) => void;
}

export function KeysTable({ rows, admin, selectedIds, costs, toggle, onRevoke }: KeysTableProps) {
  const [expanded, setExpanded] = useState<string | null>(null);
  const selectable = rows.filter((key) => key.status !== "revoked").map((key) => key.id);
  const checked = selectable.filter((id) => selectedIds.has(id)).length;

  const columns = [
    {
      label: "Select",
      content: (
        <input
          type="checkbox"
          className="size-4 align-middle accent-accent"
          aria-label="Select revocable keys on this page"
          ref={(input) => {
            if (input) input.indeterminate = checked > 0 && checked < selectable.length;
          }}
          checked={selectable.length > 0 && checked === selectable.length}
          disabled={selectable.length === 0}
          onChange={(event) => toggle(selectable, event.currentTarget.checked)}
        />
      ),
    },
    "Key",
    ...(admin ? ["Owner"] : []),
    "Status",
    "Created",
    "Expires",
    "Estimated cost",
    "Actions",
  ];

  return (
    <DataTable label="API keys" columns={columns} compact>
      {rows.map((key) => {
        const open = expanded === key.id;
        const detailsId = `key-details-${key.id}`;
        const label = keyLabel(key);
        const revocable = key.status !== "revoked";
        const cost = costs?.[key.id];
        return (
          <Fragment key={key.id}>
            <tr>
              <td className="w-0">
                {revocable && (
                  <input
                    type="checkbox"
                    className="size-4 align-middle accent-accent"
                    aria-label={`Select ${label} (${key.prefix}…)`}
                    checked={selectedIds.has(key.id)}
                    onChange={(event) => toggle([key.id], event.currentTarget.checked)}
                  />
                )}
              </td>
              <th scope="row" className="min-w-52 font-normal">
                <button
                  type="button"
                  aria-expanded={open}
                  aria-controls={detailsId}
                  onClick={() => setExpanded(open ? null : key.id)}
                  className="flex w-full cursor-pointer items-center gap-3 rounded-sm px-3 py-2 text-left focus-visible:outline-offset-[-2px]"
                >
                  <span
                    aria-hidden="true"
                    className={
                      "size-1.5 shrink-0 border-b border-r border-slate-500 " +
                      (open ? "rotate-45" : "-rotate-45")
                    }
                  />
                  <span className="min-w-0 flex-1">
                    <span className="block font-semibold text-slate-900 [overflow-wrap:anywhere]">
                      {label}
                    </span>
                    <code className="block text-xs text-slate-600">{key.prefix}…</code>
                  </span>
                </button>
              </th>
              {admin && <td className="whitespace-nowrap">{key.owner ?? "Administrator"}</td>}
              <td className="w-0 whitespace-nowrap">
                <Badge tone={statusTone[key.status]}>
                  <span className="capitalize">{key.status}</span>
                </Badge>
              </td>
              <td className="whitespace-nowrap">{formatTime(key.created_at)}</td>
              <td className="whitespace-nowrap">{formatTime(key.expires_at)}</td>
              <td>
                {cost ? (
                  <CostValue value={cost} />
                ) : (
                  <>
                    <span aria-hidden="true">—</span>
                    <span className="sr-only">No estimate for the selected period</span>
                  </>
                )}
              </td>
              <td>
                {revocable ? (
                  <Button
                    compact
                    variant="danger-plain"
                    aria-label={`Revoke ${label} (${key.prefix}…)`}
                    onClick={() => onRevoke(key)}
                  >
                    Revoke
                  </Button>
                ) : null}
              </td>
            </tr>
            <tr id={detailsId} hidden={!open}>
              <td colSpan={columns.length} className="bg-slate-50 !p-0">
                {open && <KeyDetails apiKey={key} cost={cost} />}
              </td>
            </tr>
          </Fragment>
        );
      })}
    </DataTable>
  );
}
