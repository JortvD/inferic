import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";

import type { GatewayResult } from "./types";

export function GatewayCheck({
  gateway,
  result,
  error,
  checking,
  disabled,
  check,
}: {
  gateway: string;
  result: GatewayResult | null;
  error: string;
  checking: boolean;
  disabled: boolean;
  check: () => void;
}) {
  return (
    <Notice title="Check the public gateway before completing setup">
      <p>
        Nebius workers connect through <code>{gateway.replace(/\/v1$/, "")}</code>. Point your HTTPS tunnel at{" "}
        <code>http://127.0.0.1:8780</code> for a tunnel running on the Mac, or{" "}
        <code>http://gateway:8780</code> for Compose. Forward <code>/v1/*</code> and <code>/worker/*</code>{" "}
        and allow WebSocket upgrades.
      </p>
      <Button onClick={check} disabled={checking || disabled}>
        {checking ? "Checking…" : "Check gateway"}
      </Button>
      {result &&
        (result.codex || result.worker ? (
          <Notice tone="error">
            {result.codex && (
              <p>
                <strong>Codex route.</strong> {result.codex}
              </p>
            )}
            {result.worker && (
              <p>
                <strong>Worker route.</strong> {result.worker}
              </p>
            )}
            <p>Check the tunnel hostname and origin port, then run the check again.</p>
          </Notice>
        ) : (
          <p role="status" className="text-sm font-medium text-emerald-800">
            The public Codex and worker HTTP routes both responded.
          </p>
        ))}
      {error && <Notice tone="error">{error}</Notice>}
    </Notice>
  );
}
