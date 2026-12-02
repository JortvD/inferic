import { Notice } from "@/components/Notice";
import { usePolling } from "@/hooks/usePolling";

import { InvitationsCard } from "./InvitationsCard";
import type { Directory } from "./types";
import { UserAccountsCard } from "./UserAccountsCard";

export default function UsersPage() {
  const { data, error, refresh } = usePolling<Directory>("/api/users", {
    description: "Could not load users",
    interval: 15_000,
  });

  return (
    <>
      {error && <Notice tone="error">{error}</Notice>}
      <InvitationsCard invites={data?.invites} refresh={refresh} />
      <UserAccountsCard users={data?.users} refresh={refresh} />
    </>
  );
}
