# Changelog

## Unreleased

- Added a public homepage for signed-out visitors with an interactive explanation of spot GPUs and request recovery and a link to sign in.
- The live dashboard now shows first model token latency at p50, p95, and p99, combines live and queued requests, and charts vLLM KV cache utilization. Chart headlines summarize the selected time window.
- Added **Settings → Inference** for the context window and Codex auto-compaction. Automatic KV cache sizing defaults to a 262,144-token window and compaction at 229,376 tokens.

## v0.1.1

- Made the spot GPU allocation timeout configurable under **Settings → Worker**, with a default of 120 seconds.
- Started the configured worker idle timeout once the worker is ready to serve inference. The default is 15 minutes.
- Added Qwen compatibility for more Codex reasoning effort values. Inferic maps `minimal` to `low` and both `high` and `max` to `xhigh`.
- Sent inference failures as `response.failed` events so Codex can display the underlying error. Included validation details from vLLM client errors when available.
- Distinguished context exhaustion from an explicit output limit and moved Codex auto-compaction earlier to leave more room for generation.
- Added **Drain for restart** so the gateway automatically accepts new requests after a planned update.
- Documented how to update an existing Docker Compose installation and how to configure HTTPS forwarding with a reverse proxy.

## v0.1.0

- Run Codex against Qwen3.8-27B-FP8 through a self-hosted Responses API gateway.
- Start Nebius spot GPU workers on demand, with configurable price limits, placement rules, warm schedules, and idle shutdown.
- Recover from worker interruptions with checkpoints in private Object Storage. Reconnect to an interrupted response stream and replay missed events.
- Manage inference keys and user invites, inspect worker and request timelines, and track usage and estimated costs in the dashboard.
- Benchmark inference and recovery with built-in Simple and Deep runs.
