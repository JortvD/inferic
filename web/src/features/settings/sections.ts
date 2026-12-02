import { lazy } from "react";

const Benchmarks = lazy(() => import("@/features/benchmarks/BenchmarksPage"));

const WorkerSettings = lazy(() => import("./WorkerSettings"));

const InferenceSettings = lazy(() => import("./InferenceSettings"));

const GpuPlacementSettings = lazy(() => import("./GpuPlacementSettings"));

const NebiusSettings = lazy(() => import("./NebiusSettings"));

const CostRates = lazy(() => import("./CostRates"));

const WebhookSettings = lazy(() => import("./WebhookSettings"));

const Users = lazy(() => import("@/features/users/UsersPage"));

export const settingsGroups = [
  {
    title: "Runtime",
    entries: [
      {
        id: "worker",
        Page: WorkerSettings,
        label: "Worker",
        description: "Manage launches, idle time, and shutdown.",
      },
      {
        id: "inference",
        Page: InferenceSettings,
        label: "Inference",
        description: "Set model context, Codex compaction, and request capacity.",
      },
      {
        id: "benchmarks",
        Page: Benchmarks,
        label: "Benchmarks",
        description: "Compare inference profiles using the same GPU and pinned Qwen model.",
      },
    ],
  },
  {
    title: "Cloud",
    entries: [
      {
        id: "nebius",
        Page: NebiusSettings,
        label: "Nebius",
        description: "Connect a Nebius service account and configure private checkpoint storage.",
      },
      {
        id: "placement",
        Page: GpuPlacementSettings,
        label: "GPU placement",
        description: "Set where workers can launch and how Inferic ranks spot offers.",
      },
      {
        id: "costs",
        Page: CostRates,
        label: "Costs",
        description: "Set GPU spending limits and the cloud rates used in cost estimates.",
      },
    ],
  },
  {
    title: "Notifications",
    entries: [
      {
        id: "webhooks",
        Page: WebhookSettings,
        label: "Webhooks",
        description: "Send signed notifications to public HTTPS endpoints.",
      },
    ],
  },
  {
    title: "Access",
    entries: [
      {
        id: "users",
        Page: Users,
        label: "Users",
        description: "Invite people to the dashboard and manage existing accounts.",
      },
    ],
  },
] as const;

export type SettingsSectionId = (typeof settingsGroups)[number]["entries"][number]["id"];

export function resolveSection(requested: string | null) {
  return (
    settingsGroups.flatMap((group) => [...group.entries]).find((entry) => entry.id === requested) ??
    settingsGroups[0].entries[0]
  );
}
