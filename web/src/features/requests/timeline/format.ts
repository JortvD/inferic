export function elapsed(ms: number) {
  if (ms < 1000) return Math.round(ms) + " ms";
  if (ms < 60_000) return (ms / 1000).toLocaleString(undefined, { maximumFractionDigits: 2 }) + " s";
  return Math.floor(ms / 60_000) + "m " + (Math.floor(ms / 1000) % 60) + "s";
}
