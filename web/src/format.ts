const usd = new Intl.NumberFormat("en-US", {
  style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 6,
});

export function formatPrice(microusd: number | null) {
  return microusd == null ? "—" : usd.format(microusd / 1_000_000);
}

export function elapsed(milliseconds: number) {
  const seconds = milliseconds / 1_000;
  return seconds < 60 ? `${seconds.toFixed(1)} s` : `${Math.floor(seconds / 60)}m ${Math.round(seconds % 60)}s`;
}

const keyCreated = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

export function keyLabel(key: { name: string; kind: string; created_at: number }) {
  return key.kind === "codex" ? `${key.name} · ${keyCreated.format(key.created_at * 1000)}` : key.name;
}

