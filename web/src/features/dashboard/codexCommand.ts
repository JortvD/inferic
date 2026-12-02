import type { InferenceLimits } from "@/features/gateway/types";

import catalog from "../../../../deploy/inferic.models.json";

export function shellQuote(value: string) {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

export function codexCommand(gateway: string, key: string, limits: InferenceLimits) {
  const provider = `model_providers.inferic={name="Inferic",base_url=${JSON.stringify(gateway)},env_key="INFERIC_API_KEY",wire_api="responses",supports_websockets=false,stream_idle_timeout_ms=660000}`;
  const models = catalog.models.map((model) => ({
    ...model,
    context_window: limits.context_window,
    max_context_window: limits.context_window,
  }));
  return [
    "(",
    "  inferic_catalog=$(mktemp /tmp/inferic-models.XXXXXX) || exit 1",
    "  trap 'rm -f \"$inferic_catalog\"' EXIT",
    `  printf '%s\\n' ${shellQuote(JSON.stringify({ models }))} > "$inferic_catalog" || exit 1`,
    `  export INFERIC_API_KEY=${shellQuote(key)}`,
    "  (printf 'Authorization: Bearer %s\\n' \"$INFERIC_API_KEY\" |",
    `    curl --disable --silent --fail --max-time 5 --output /dev/null --request POST --header @- -- ${shellQuote(gateway.replace(/\/$/, "") + "/warm")}) </dev/null >/dev/null 2>&1 &`,
    "  codex -m inferic \\",
    "    -c 'model_provider=\"inferic\"' \\",
    `    -c ${shellQuote(provider)} \\`,
    '    -c "model_catalog_json=\\"$inferic_catalog\\"" \\',
    `    -c model_context_window=${limits.context_window} -c model_auto_compact_token_limit=${limits.auto_compact_token_limit} \\`,
    "    -c 'web_search=\"disabled\"' -c features.apps=false \\",
    "    -c features.image_generation=false -c features.in_app_browser=false",
    ")",
  ].join("\n");
}
