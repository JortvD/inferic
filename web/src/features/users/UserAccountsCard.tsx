import { useState } from "react";

import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { errorMessage, post } from "@/lib/api";
import { formatDateTime } from "@/lib/format";

import type { User } from "./types";

export function UserAccountsCard({
  users,
  refresh,
}: {
  users: User[] | undefined;
  refresh: () => Promise<void>;
}) {
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");

  async function disable(username: string) {
    if (!window.confirm(`Disable ${username} and revoke their API keys?`)) return;
    setWorking(true);
    setError("");
    try {
      await post(`/api/users/${encodeURIComponent(username)}/disable`, {});
      await refresh();
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setWorking(false);
    }
  }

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
                      void disable(user.username);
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
