import { useState } from "react";

import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClock } from "@/hooks/useClock";
import { errorMessage, post, readJson } from "@/lib/api";
import { formatDateTime } from "@/lib/format";

import { InviteLink } from "./InviteLink";
import type { Invite } from "./types";

function inviteStatus(invite: Invite, now: number) {
  if (invite.redeemed_by) return "Redeemed";
  if (invite.revoked_at) return "Revoked";
  return invite.expires_at * 1000 <= now ? "Expired" : "Pending";
}

const tones = { Redeemed: "success", Pending: "active", Revoked: "neutral", Expired: "neutral" } as const;

export function InvitationsCard({
  invites,
  refresh,
}: {
  invites: Invite[] | undefined;
  refresh: () => Promise<void>;
}) {
  const [url, setUrl] = useState("");
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const now = useClock(15_000);

  async function act(invite?: Invite) {
    if (invite && !window.confirm("Revoke this signup link?")) return;
    setWorking(true);
    setError("");
    try {
      if (invite) await post(`/api/invites/${invite.id}/revoke`, {});
      else {
        const response = await post("/api/invites", {});
        setUrl((await readJson<{ url: string }>(response)).url);
      }
      await refresh();
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setWorking(false);
    }
  }

  return (
    <Card
      title="Invitations"
      titleId="invitations-title"
      action={
        <Button
          compact
          variant="primary"
          disabled={working || !!url}
          onClick={() => {
            void act();
          }}
        >
          Create invite link
        </Button>
      }
    >
      {error && (
        <div className="mb-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
      {url && <InviteLink url={url} onDone={() => setUrl("")} />}
      {invites?.length ? (
        <DataTable label="Invitations" columns={["Created", "Expires", "Status", "Redeemed by", "Actions"]}>
          {invites.map((invite) => {
            const status = inviteStatus(invite, now);
            return (
              <tr key={invite.id}>
                <td className="whitespace-nowrap">{formatDateTime(invite.created_at * 1000)}</td>
                <td className="whitespace-nowrap">{formatDateTime(invite.expires_at * 1000)}</td>
                <td>
                  <Badge tone={tones[status]}>{status}</Badge>
                </td>
                <td>{invite.redeemed_by ?? "—"}</td>
                <td>
                  {status === "Pending" && (
                    <Button
                      compact
                      variant="danger-plain"
                      disabled={working}
                      onClick={() => {
                        void act(invite);
                      }}
                    >
                      Revoke link
                    </Button>
                  )}
                </td>
              </tr>
            );
          })}
        </DataTable>
      ) : (
        <p className={muted}>{invites ? "No invitations yet." : "Loading invitations…"}</p>
      )}
    </Card>
  );
}
