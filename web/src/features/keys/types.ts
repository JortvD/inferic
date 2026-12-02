export type KeyStatus = "active" | "expired" | "revoked";

export interface ApiKey {
  id: string;
  prefix: string;
  name: string;
  owner: string | null;
  status: KeyStatus;
  created_at: number;
  expires_at: number | null;
  revoked_at: number | null;
  last_used_at: number | null;
  kind: "standard" | "codex";
  revoke_on_inactive: boolean;
  requests: number;
  completed: number;
  failed: number;
  output_tokens: number;
}

export type Secret = { name: string; value: string };

export type KeyOption = Pick<ApiKey, "id" | "name" | "kind" | "created_at">;
