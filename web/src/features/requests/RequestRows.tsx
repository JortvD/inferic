import { Badge } from "@/components/Badge";
import { DataTable } from "@/components/DataTable";
import { link } from "@/components/styles";
import { CostValue } from "@/features/costs/CostValue";
import { taxLabel, type Cost } from "@/features/costs/types";

import { duration, formatResponseId } from "./format";
import type { RequestTiming } from "./types";

const date = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
  second: "2-digit",
});

function requestHref(id: string) {
  return `/requests?response_id=${formatResponseId(id)}#request-detail`;
}

export function RequestRows({
  rows,
  turnCosts,
  taxPercent,
  onSelect,
  selected,
}: {
  rows: RequestTiming[];
  turnCosts: Record<string, Cost> | undefined;
  taxPercent: number | null | undefined;
  onSelect?: (id: string) => void;
  selected?: string | null | undefined;
}) {
  const columns = ["Started", "API key", "First model token", "First useful output", "End of turn"];
  if (onSelect) columns.push("Last recovery");
  columns.push(turnCosts ? `Estimated cost (${taxLabel(taxPercent)})` : "Estimated cost", "Status");
  return (
    <DataTable label={onSelect ? "Requests" : "Recent request table"} columns={columns} compact>
      {rows.map((request) => (
        <tr key={request.id} className={selected === request.id ? "bg-blue-50/60" : undefined}>
          <td className="whitespace-nowrap">
            {onSelect ? (
              <button
                type="button"
                className={link}
                aria-expanded={selected === request.id}
                aria-controls={selected === request.id ? "request-detail" : undefined}
                onClick={() => onSelect(request.id)}
              >
                {date.format(request.started * 1000)}
              </button>
            ) : (
              <a className={link} href={requestHref(request.id)}>
                {date.format(request.started * 1000)}
              </a>
            )}
          </td>
          <td>
            <span
              className="block max-w-[10rem] truncate xl:max-w-52"
              title={request.api_key_name ?? undefined}
            >
              {request.api_key_name ?? "—"}
            </span>
          </td>
          <td className="whitespace-nowrap">{duration(request.timing?.first_model_token_ms)}</td>
          <td className="whitespace-nowrap">
            {duration(request.timing?.first_useful_output_ms ?? request.first_output_ms)}
          </td>
          <td className="whitespace-nowrap">{duration(request.timing?.terminal_ms)}</td>
          {onSelect && (
            <td className="whitespace-nowrap">
              {request.recovery_ms === null
                ? "—"
                : `${duration(request.recovery_ms)} · ${request.recoveries}`}
            </td>
          )}
          <td className="whitespace-nowrap">
            <CostValue value={turnCosts?.[request.id]} />
          </td>
          <td className="whitespace-nowrap">
            <Badge
              tone={
                !request.outcome
                  ? "active"
                  : request.outcome === "Completed"
                    ? "success"
                    : request.outcome === "Failed"
                      ? "error"
                      : "neutral"
              }
            >
              {request.outcome ?? "Running"}
            </Badge>
          </td>
        </tr>
      ))}
    </DataTable>
  );
}
