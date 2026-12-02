import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";

export function Loading({ error }: { error: string }) {
  return error ? <Notice tone="error">{error}</Notice> : <p className={muted}>Loading settings…</p>;
}
