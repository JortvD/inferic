export interface User {
  username: string;
  created_at: number;
  disabled_at: number | null;
}

export interface Invite {
  id: string;
  created_at: number;
  expires_at: number;
  revoked_at: number | null;
  redeemed_by: string | null;
}

export interface Directory {
  users: User[];
  invites: Invite[];
}
