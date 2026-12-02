import { useCallback, useEffect, useRef, useState } from "react";
import { apiFetch, errorMessage, post } from "./api";
import { Actions, Badge, Button, Card, DataTable, Field, Input, muted, Notice } from "./ui";

interface User {
  username: string;
  created_at: number;
  disabled_at: number | null;
}

interface Invite {
  id: string;
  created_at: number;
  expires_at: number;
  revoked_at: number | null;
  redeemed_by: string | null;
}

interface Directory { users: User[]; invites: Invite[] }

const date = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

function inviteStatus(invite: Invite) {
  if (invite.redeemed_by) return "Redeemed";
  if (invite.revoked_at) return "Revoked";
  return invite.expires_at * 1000 <= Date.now() ? "Expired" : "Pending";
}

export function Users() {
  const [data, setData] = useState<Directory | null>(null);
  const [url, setUrl] = useState("");
  const [copyStatus, setCopyStatus] = useState("");
  const [working, setWorking] = useState(false);
  const [readError, setReadError] = useState("");
  const [actionError, setActionError] = useState<{ section: "invites" | "users"; message: string }>();
  const input = useRef<HTMLInputElement>(null);

  const refresh = useCallback(async (signal?: AbortSignal) => {
    const response = await apiFetch("/api/users", { signal });
    if (!response.ok) throw new Error(`Could not load users (HTTP ${response.status}).`);
    const directory: Directory = await response.json();
    if (!signal?.aborted) { setData(directory); setReadError(""); }
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    async function poll() {
      try {
        await refresh(controller.signal);
      } catch (error) {
        if (!controller.signal.aborted) setReadError(errorMessage(error));
      }
    }
    void poll();
    const timer = window.setInterval(poll, 15_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [refresh]);

  async function act(path: string, created = false) {
    setWorking(true);
    setActionError(undefined);
    try {
      const response = await post(path, {});
      if (created) {
        const { url } = await response.json() as { url: string };
        setCopyStatus("");
        setUrl(url);
      }
      await refresh();
    } catch (error) {
      setActionError({ section: path.startsWith("/api/invites") ? "invites" : "users", message: errorMessage(error) });
    } finally {
      setWorking(false);
    }
  }

  return <>
    {readError && <Notice tone="error">{readError}</Notice>}
    <Card title="Invitations" titleId="invitations-title"
      action={<Button compact variant="primary" disabled={working || !!url} onClick={() => void act("/api/invites", true)}>Create invite link</Button>}>
      {actionError?.section === "invites" && <div className="mb-3"><Notice tone="error">{actionError.message}</Notice></div>}
      {url && <div className="mb-4 space-y-3 rounded-lg bg-blue-50 p-4">
        <Field label="Signup link" hint="Send this link to one person. It expires in seven days and can be used once.">
          <Input ref={input} value={url} readOnly onFocus={event => event.currentTarget.select()} className="w-full font-mono" />
        </Field>
        <Actions>
          <Button onClick={async () => {
            try {
              await navigator.clipboard.writeText(url);
              setCopyStatus("Link copied.");
            } catch {
              input.current?.focus();
              input.current?.select();
              setCopyStatus("The link is selected. Copy it using your keyboard.");
            }
          }}>{copyStatus === "Link copied." ? "Copied" : "Copy invite link"}</Button>
          <Button onClick={() => { setUrl(""); setCopyStatus(""); }}>Done</Button>
          <span role="status" className={muted}>{copyStatus}</span>
        </Actions>
      </div>}
      {data?.invites.length ? <DataTable label="Invitations" columns={["Created", "Expires", "Status", "Redeemed by", "Actions"]}>
        {data.invites.map(invite => {
          const status = inviteStatus(invite);
          return <tr key={invite.id}>
            <td className="whitespace-nowrap">{date.format(invite.created_at * 1000)}</td>
            <td className="whitespace-nowrap">{date.format(invite.expires_at * 1000)}</td>
            <td><Badge tone={status === "Pending" ? "active" : status === "Redeemed" ? "success" : "neutral"}>{status}</Badge></td>
            <td>{invite.redeemed_by ?? "—"}</td>
            <td>{status === "Pending" && <Button compact variant="plain" className="text-rose-700 hover:bg-rose-50" disabled={working} onClick={() => {
              if (window.confirm("Revoke this signup link?")) void act(`/api/invites/${invite.id}/revoke`);
            }}>Revoke link</Button>}</td>
          </tr>;
        })}
      </DataTable> : <p className={muted}>{data ? "No invitations yet." : "Loading invitations…"}</p>}
    </Card>
    <Card title="User accounts" titleId="users-title">
      {actionError?.section === "users" && <div className="mb-3"><Notice tone="error">{actionError.message}</Notice></div>}
      {data?.users.length ? <DataTable label="User accounts" columns={["Username", "Created", "Status", "Actions"]}>
        {data.users.map(user => <tr key={user.username}>
          <td className="font-medium">{user.username}</td>
          <td className="whitespace-nowrap">{date.format(user.created_at * 1000)}</td>
          <td><Badge tone={user.disabled_at ? "neutral" : "success"}>{user.disabled_at ? "Disabled" : "Active"}</Badge></td>
          <td>{!user.disabled_at && <Button compact variant="plain" className="text-rose-700 hover:bg-rose-50" disabled={working} onClick={() => {
            if (window.confirm(`Disable ${user.username} and revoke their API keys?`)) {
              void act(`/api/users/${encodeURIComponent(user.username)}/disable`);
            }
          }}>Disable account</Button>}</td>
        </tr>)}
      </DataTable> : <p className={muted}>{data ? "No invited users yet." : "Loading accounts…"}</p>}
    </Card>
  </>;
}
