import { Badge } from "@/components/Badge";

import { active, label } from "./format";
import type { Run } from "./types";

export function RunBadge({ run }: { run: Run }) {
  return (
    <Badge
      tone={
        active(run)
          ? "active"
          : run.status === "completed"
            ? "success"
            : run.status === "failed"
              ? "error"
              : "warning"
      }
    >
      {label(run.status)}
    </Badge>
  );
}
