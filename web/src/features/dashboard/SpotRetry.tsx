import { muted } from "@/components/styles";
import { useClock } from "@/hooks/useClock";

export function SpotRetry({ at }: { at: number }) {
  const now = useClock(250);
  const seconds = Math.ceil((at - now) / 1000);
  return (
    <p className={"mt-1 tabular-nums " + muted}>
      {seconds > 0 ? `Next spot retry in ${seconds}s` : "Retrying spot placement…"}
    </p>
  );
}
