import { useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { muted } from "@/components/styles";
import { elapsed } from "@/lib/format";

import { label, readable } from "./format";
import type { Evidence } from "./types";

export function BenchmarkLogs({ logs }: { logs: Evidence[] }) {
  const [limit, setLimit] = useState(30);
  return (
    <Card title="Worker and engine logs" titleId="benchmark-logs">
      {logs.length ? (
        <ul className="max-h-96 space-y-2 overflow-y-auto font-mono text-xs">
          {logs.slice(0, limit).map((event) => (
            <li
              key={event.cursor}
              className="grid gap-1 rounded bg-slate-50 p-2 sm:grid-cols-[5.5rem_7rem_1fr]"
            >
              <span>{elapsed(event.offset_ms)}</span>
              <span>{readable(event.data["source"] ?? event.kind)}</span>
              <span className="[overflow-wrap:anywhere]">
                {event.candidate && `[${label(event.candidate)}] `}
                {readable(event.data["excerpt"] ?? event.data["graph"] ?? event.data)}
              </span>
            </li>
          ))}
        </ul>
      ) : (
        <p className={muted}>No logs match this selection.</p>
      )}
      {logs.length > limit && (
        <Button className="mt-3" onClick={() => setLimit((n) => n + 30)}>
          More logs
        </Button>
      )}
    </Card>
  );
}
