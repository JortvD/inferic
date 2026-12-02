import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClock } from "@/hooks/useClock";
import { formatDateTime } from "@/lib/format";

import { InviteLink } from "./InviteLink";
import type { Invite } from "./types";

function inviteStatus(invite: Invite, now: number) {
  if (invite.redeemed_by) return "Redeemed";
  if (invite.revoked_at) return "Revoked";
  return invite.expires_at * 1000 <= now ? "Expired" : "Pending";
}

const tones = { Redeemed: "success", Pending: "active", Revoked: "neutral", Expired: "neutral" } as const;

interface InvitationsCardProps {
  invites: Invite[] | undefined;
  url: string;
  working: boolean;
  error: string;
  onCreate: () => void;
  onRevoke: (id: string) => void;
  onCloseLink: () => void;
}

export function InvitationsCard({
  invites,
  url,
  working,
  error,
  onCreate,
  onRevoke,
  onCloseLink,
}: InvitationsCardProps) {
  const now = useClock(15_000);

  return (
    <Card
      title="Invitations"
      titleId="invitations-title"
      action={
        <Button compact variant="primary" disabled={working || !!url} onClick={onCreate}>
          Create invite link
        </Button>
      }
    >
      {error && (
        <div className="mb-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
      {url && <InviteLink url={url} onDone={onCloseLink} />}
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
                        if (window.confirm("Revoke this signup link?")) onRevoke(invite.id);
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
