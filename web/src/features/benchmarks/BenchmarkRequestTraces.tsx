import { useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { link, muted } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { evidenceFields } from "./evidenceFields";
import { decimal, duration, label, number, readable } from "./format";
import type { Evidence } from "./types";

export function BenchmarkRequestTraces({
  requests,
  clearTime,
}: {
  requests: Evidence[];
  clearTime: (() => void) | undefined;
}) {
  const [limit, setLimit] = useState(20);
  const [show, setShow] = useState<number | null>(null);
  return (
    <Card
      title="Request traces"
      titleId="benchmark-traces"
      action={
        clearTime ? (
          <Button compact onClick={clearTime}>
            Clear time filter
          </Button>
        ) : undefined
      }
    >
      {requests.length ? (
        <DataTable
          label="Request traces"
          columns={["Offset", "Fixture", "First useful", "Output", "Cached", "Status", "Trace"]}
        >
          {requests.slice(0, limit).map((event) => {
            const sample = evidenceFields(event.data["sample"]);
            return (
              <tr key={event.cursor}>
                <td>{elapsed(number(sample["start_ms"]) ?? event.offset_ms)}</td>
                <td>
                  {label(readable(event.data["fixture"]))}
                  {event.data["cache_warmup"] ? " · warmup" : ""}
                </td>
                <td>{duration(number(sample["first_useful_ms"]))}</td>
                <td>{decimal(number(sample["output_tokens"]))}</td>
                <td>{decimal(number(sample["cached_tokens"]))}</td>
                <td>{sample["correct"] === true ? "Passed" : label(readable(sample["status"]))}</td>
                <td>
                  <button
                    type="button"
                    className={link}
                    onClick={() => setShow((previous) => (previous === event.cursor ? null : event.cursor))}
                    aria-expanded={show === event.cursor}
                  >
                    Details
                  </button>
                </td>
              </tr>
            );
          })}
        </DataTable>
      ) : (
        <p className={muted}>No requests match this selection.</p>
      )}
      {show !== null && (
        <pre className="mt-4 max-h-72 overflow-auto rounded-lg bg-slate-50 p-3 text-xs">
          {JSON.stringify(requests.find((event) => event.cursor === show)?.data, null, 2)}
        </pre>
      )}
      {requests.length > limit && (
        <Button className="mt-3" onClick={() => setLimit((n) => n + 20)}>
          More requests
        </Button>
      )}
    </Card>
  );
}
