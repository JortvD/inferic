export interface Discovery {
  service_account_id: string;
  anchor_project: string;
  projects: { id: string; name: string; region: string }[];
}

export type SetupStep = 0 | 1 | 2 | 3 | 4;
export type GatewayResult = { codex: string | null; worker: string | null };
