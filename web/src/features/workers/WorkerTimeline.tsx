import { Badge } from "@/components/Badge";
import { Card } from "@/components/Card";
import { muted } from "@/components/styles";
import { useClock } from "@/hooks/useClock";

import { PhaseList } from "./PhaseList";
import type { Phase, PhaseNode } from "./types";

function phaseTree(phases: Phase[]): PhaseNode[] {
  const byKey = new Map(phases.map((phase) => [phase.key, phase]));
  const children = new Map<string, Set<string>>();
  function add(key: string) {
    if (!key) return;
    const parent = key.slice(0, Math.max(0, key.lastIndexOf("/")));
    const siblings = children.get(parent) ?? new Set<string>();
    if (siblings.has(key)) return;
    siblings.add(key);
    children.set(parent, siblings);
    if (parent) add(parent);
  }
  for (const phase of phases) add(phase.key);

  function branch(parent: string): PhaseNode[] {
    return [...(children.get(parent) ?? [])]
      .map((key): PhaseNode => {
        const descendants = branch(key);
        const phase = byKey.get(key);
        if (phase) return { phase, children: descendants };
        const start = Math.min(...descendants.map(({ phase }) => phase.started_at_ms));
        const end = Math.max(...descendants.map(({ phase }) => phase.started_at_ms + phase.elapsed_ms));
        const statuses = descendants.map(({ phase }) => phase.status);
        const status =
          (["running", "failed", "interrupted"] as const).find((status) => statuses.includes(status)) ??
          (statuses.every((status) => status === "skipped") ? "skipped" : "done");
        const title = key.endsWith("/timing")
          ? "Measured vLLM timings"
          : key === "gpu_import"
            ? "Restore GPU checkpoints"
            : key === "request_restore"
              ? "Recover request checkpoints"
              : key.slice(key.lastIndexOf("/") + 1).replaceAll("_", " ");
        return {
          phase: {
            key,
            title,
            status,
            started_at_ms: start,
            elapsed_ms: end - start,
            detail: null,
            transfer: null,
          },
          children: descendants,
        };
      })
      .sort((a, b) => a.phase.started_at_ms - b.phase.started_at_ms);
  }
  return branch("");
}

export function WorkerTimeline({ phases }: { phases: Phase[] }) {
  const active = phases.filter((phase) => phase.status === "running").length;
  const now = useClock(active > 0 ? 1_000 : null);
  return (
    <Card
      title="Worker timeline"
      titleId="worker-timeline-title"
      action={
        active > 0 ? (
          <Badge tone="active">{active === 1 ? "1 phase active" : active + " phases active"}</Badge>
        ) : undefined
      }
    >
      {phases.length === 0 ? (
        <p className={muted}>
          This worker was recorded before phase tracking. Its events are available below.
        </p>
      ) : (
        <PhaseList now={now} nodes={phaseTree(phases)} label="Worker phases in start order" />
      )}
    </Card>
  );
}
