import { usePolling } from "@/hooks/usePolling";

export function useWorkerHistory<T>(endpoint: string) {
  return usePolling<T>(endpoint, {
    description: "Could not load worker history",
    notFound: "Worker not found.",
    interval: 3_000,
  });
}
