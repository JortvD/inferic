import catalog from "../../deploy/inferic.models.json";

function shellQuote(value: string) {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

export function codexCommand(gateway: string, key: string) {
  const provider = `model_providers.inferic={name="Inferic",base_url=${JSON.stringify(gateway)},env_key="INFERIC_API_KEY",wire_api="responses",supports_websockets=false,stream_idle_timeout_ms=660000}`;
  return [
    "(",
    "  inferic_catalog=$(mktemp /tmp/inferic-models.XXXXXX) || exit 1",
    '  trap \'rm -f "$inferic_catalog"\' EXIT',
    `  printf '%s\\n' ${shellQuote(JSON.stringify(catalog))} > "$inferic_catalog" || exit 1`,
    `  INFERIC_API_KEY=${shellQuote(key)} codex -m inferic \\`,
    '    -c \'model_provider="inferic"\' \\',
    `    -c ${shellQuote(provider)} \\`,
    '    -c "model_catalog_json=\\"$inferic_catalog\\"" \\',
    '    -c model_context_window=65536 -c model_auto_compact_token_limit=32768 \\',
    '    -c \'web_search="disabled"\' -c features.apps=false \\',
    '    -c features.image_generation=false -c features.in_app_browser=false',
    ")",
  ].join("\n");
}
