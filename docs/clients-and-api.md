# Clients and APIs

For a first connection, see [Connect a client](../README.md#connect-a-client).

## Dashboard launch commands

The signed-in dashboard lists Codex, Claude Code, and OpenCode under **CLI quick start**. Install your client and select **Copy** beside its command. Each copy creates a key that expires after 30 days or 24 hours without an accepted inference request, whichever comes first.

Claude Code uses Inferic's Anthropic-compatible `/v1/messages` and `/v1/messages/count_tokens` routes. OpenCode uses Inferic's Chat Completions API.

The **OpenCode 2** launch command starts the full-screen client with a private local server. It selects Inferic as the default model for new sessions and reads the key from the launch environment. The v0.2.0 dashboard shows **OpenCode** and generates a command with an explicit model argument.

## Persistent Codex profile

The dashboard’s copied Codex command calls `POST /v1/warm` with its API key using `curl` in the background. Codex opens immediately and can send a prompt while the worker is still starting. Once the first prompt is accepted, the standard idle timeout applies.

For repeated use or `codex exec`, copy [`inferic.config.toml`](../deploy/inferic.config.toml) and [`inferic.models.json`](../deploy/inferic.models.json) into your Codex configuration directory, normally `~/.codex`. In the profile, set `model_catalog_json` to the catalog’s absolute path and `base_url` to the inference URL from your dashboard.

With automatic KV cache sizing, Inferic defaults to a 262,144-token context and a 229,376-token Codex compaction threshold. A smaller manually configured KV cache can lower the automatic values. Copy a fresh command from the dashboard after saving changes. For a persistent profile, match the effective values shown under **Settings → Inference** and set both context fields in the copied model catalog to the configured context window.

Generate a named key under **Keys**, set it as `INFERIC_API_KEY` in the shell, and run `codex -p inferic` or `codex exec -p inferic "Describe this repository"`. Regular keys can opt into revocation after 24 hours of inactivity. Revoking a key prevents new requests and lets accepted requests finish.

Select **Low**, **Medium**, or **Extra High** in Codex’s `/model` picker. Existing persistent profiles can copy the updated model catalog to see these options. Extra High is Qwen’s default.

## Chat Completions

Use an Inferic API key from **Keys** with model `inferic`. For an OpenAI SDK, copy **Inference base URL** (ending in `/v1`) into `base_url`. To run the example below, set `INFERIC_CHAT_URL` to **Chat Completions URL** from the signed-in dashboard and set `INFERIC_API_KEY` to your key.

```bash
curl -N "$INFERIC_CHAT_URL" \
  -H "Authorization: Bearer ${INFERIC_API_KEY}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"inferic","messages":[{"role":"user","content":"List three uses for a notebook."}],"stream":true,"stream_options":{"include_usage":true}}'
```

Omit `stream` for one JSON reply. Chat supports one choice, self-contained message history, function tools, inline images, JSON and JSON Schema output, and common generation controls. Send the tool result and prior assistant message in the next request when using tools. See [Choose a checkpoint policy](#choose-a-checkpoint-policy) to request GPU import or recomputation for testing.

Inferic resumes generation within the original request when a worker disappears. Allow enough time for a replacement GPU to start. Streaming requests receive keepalive comments while waiting. A closed client connection cancels Chat generation.

Inference responses include `X-Request-Id` and `Request-Id` with the same Inferic-generated identifier. Messages and token-count errors also include it as `request_id`. For an admitted request, this ID identifies its request timeline and stays stable if inference moves to another worker. Successful Responses stream reconnects return the original request ID and `Inferic-Response-Id`.

When [upgrading](operations.md#update-inferic), drain the gateway for restart and deploy the gateway with its matching worker build.

## Responses API options

### Reconnect to a response

Send `Inferic-Resume: true` on the Responses POST. Save the `Inferic-Response-Id` header and the SSE `id:` from each fully received event. If the connection ends, use the same API key to attach to that response. Set `INFERIC_URL` to the inference URL from your dashboard, including `/v1`.

```bash
curl -N -H "Authorization: Bearer ${INFERIC_API_KEY}" \
  -H 'Content-Type: application/json' -H 'Inferic-Resume: true' \
  -D inferic-headers.txt "${INFERIC_URL}/responses" \
  -d '{"model":"inferic","stream":true,"input":"List three uses for a notebook."}'
```

After fully receiving event 4, reconnect using its cursor.

```bash
response_id=$(awk 'tolower($1) == "inferic-response-id:" {sub("\r$", "", $2); print $2}' inferic-headers.txt)
curl -N -H "Authorization: Bearer ${INFERIC_API_KEY}" -H 'Last-Event-ID: 4' \
  "${INFERIC_URL}/responses/${response_id}/events"
```

A detached turn can run for up to two minutes. Terminal events are retained for ten minutes within replay buffer limits. The reconnect endpoint returns `409` while a subscriber is active, `410` if the cursor is too old, and `404` if the response is unavailable. Omit the cursor or use 0 to start at event 1.

### Choose a checkpoint policy

Send `Inferic-Checkpoint-Policy: auto`, `recompute`, or `import` on a Responses, Chat Completions, or Messages POST. Auto uses observations from the same GPU platform and model revision to compare predicted import and prefill times. Failed or incompatible GPU checkpoint imports fall back to prefix recomputation.

Prompts and generation prefixes remain in gateway memory for the life of the request. A replacement can resume after worker loss while the gateway is running. GPU cache uploads occur during shutdown for requests that are still active after the drain period. Codex supplies session metadata automatically. Other clients can send a stable `Inferic-Session-Id` with the same API key on each turn to scope prefix reuse on the serving worker.

`GET /v1/models` advertises the ready worker’s resolved `max_model_len`. vLLM selects the limit at startup and after an engine restart, up to Qwen4’s native 1,048,576-token window. During worker unavailability the endpoint reports the configured agent context as its fallback. Codex and generated client profiles use the saved agent settings, which default to 262,144 context tokens and a 229,376-token Codex compaction threshold with automatic KV sizing.

Serving defaults to NVFP4 attention KV, FP8 index KV, full decode and piecewise prefill CUDA graphs, and automatic GDN prefill kernel selection. Successful startup saves available runtime caches to the installation’s bucket. If the mixed graph profile fails startup checks, the worker falls back to QuickDecode. Explicit GPU score overrides continue to apply.
