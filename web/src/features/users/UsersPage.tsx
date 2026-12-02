import { useState } from "react";

import { Notice } from "@/components/Notice";
import { useAsyncAction } from "@/hooks/useAsyncAction";
import { usePolling } from "@/hooks/usePolling";
import { post, postJson } from "@/lib/api";

import { InvitationsCard } from "./InvitationsCard";
import type { Directory } from "./types";
import { UserAccountsCard } from "./UserAccountsCard";

type DirectoryAction =
  { kind: "createInvite" } | { kind: "revokeInvite"; id: string } | { kind: "disableUser"; username: string };

export default function UsersPage() {
  const { data, error, refresh } = usePolling<Directory>("/api/users", {
    description: "Could not load users",
    interval: 15_000,
  });
  const action = useAsyncAction();
  const [section, setSection] = useState<"invites" | "users">("invites");
  const [inviteUrl, setInviteUrl] = useState("");

  function changeDirectory(operation: DirectoryAction) {
    void action.run(async () => {
      setSection(operation.kind === "disableUser" ? "users" : "invites");
      switch (operation.kind) {
        case "createInvite": {
          const { url } = await postJson<{ url: string }>("/api/invites", {});
          setInviteUrl(url);
          break;
        }
        case "revokeInvite":
          await post(`/api/invites/${operation.id}/revoke`, {});
          break;
        case "disableUser":
          await post(`/api/users/${encodeURIComponent(operation.username)}/disable`, {});
      }
      await refresh();
    });
  }

  return (
    <>
      {error && <Notice tone="error">{error}</Notice>}
      <InvitationsCard
        invites={data?.invites}
        url={inviteUrl}
        working={action.pending}
        error={section === "invites" ? action.error : ""}
        onCreate={() => changeDirectory({ kind: "createInvite" })}
        onRevoke={(id) => changeDirectory({ kind: "revokeInvite", id })}
        onCloseLink={() => setInviteUrl("")}
      />
      <UserAccountsCard
        users={data?.users}
        working={action.pending}
        error={section === "users" ? action.error : ""}
        onDisable={(username) => changeDirectory({ kind: "disableUser", username })}
      />
    </>
  );
}
