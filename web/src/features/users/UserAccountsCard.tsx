import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { formatDateTime } from "@/lib/format";

import type { User } from "./types";

interface UserAccountsCardProps {
  users: User[] | undefined;
  working: boolean;
  error: string;
  onDisable: (username: string) => void;
}

export function UserAccountsCard({ users, working, error, onDisable }: UserAccountsCardProps) {
  return (
    <Card title="User accounts" titleId="users-title">
      {error && (
        <div className="mb-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
      {users?.length ? (
        <DataTable label="User accounts" columns={["Username", "Created", "Status", "Actions"]}>
          {users.map((user) => (
            <tr key={user.username}>
              <td className="font-medium">{user.username}</td>
              <td className="whitespace-nowrap">{formatDateTime(user.created_at * 1000)}</td>
              <td>
                <Badge tone={user.disabled_at ? "neutral" : "success"}>
                  {user.disabled_at ? "Disabled" : "Active"}
                </Badge>
              </td>
              <td>
                {!user.disabled_at && (
                  <Button
                    compact
                    variant="danger-plain"
                    disabled={working}
                    onClick={() => {
                      if (window.confirm(`Disable ${user.username} and revoke their API keys?`))
                        onDisable(user.username);
                    }}
                  >
                    Disable account
                  </Button>
                )}
              </td>
            </tr>
          ))}
        </DataTable>
      ) : (
        <p className={muted}>{users ? "No invited users yet." : "Loading accounts…"}</p>
      )}
    </Card>
  );
}
