# Changelog

## Unreleased

## v0.4.0

- Let vLLM resolve the Qwen4 context from available KV cache, up to 1,048,576 tokens. Advertise the ready worker’s limit and keep the existing Codex context and compaction defaults.
- Add an optional tax percentage for cloud cost estimates and GPU spending limits. Historical estimates use the current rate, and placement continues to use before-tax quotes.
- Show request intake, capacity waits, worker startup, inference, and recovery in a selectable timeline grouped by attempt. Include first model token and first client output, with a keyboard-accessible chronological list.
- Keep request body reading and admission in chronological order, including for previously recorded requests. Let the first model token and generation stages be selected independently.
- Mark the first client output for JSON replies when the completed response is ready to send.

- Keep live inference requests and generated tokens in gateway memory, with a configurable 512 MiB default. Resume on a replacement worker without storing request data in Object Storage.
- Upload GPU checkpoints only for active inference during worker shutdown. Skip idle and completed-session exports, retry only failed deletes, and report GPU checkpoint operations in the dashboard.

## v0.3.0

- Pin Qwen4-35B-A3B-FP8 and its matching vLLM runtime. New workers download and verify this snapshot during startup, with up to 64 Hugging Face connections across 32 RAM-backed shard jobs.
- Serve inference through vLLM’s Rust API server, with token checkpoint replay for Responses, Chat Completions, and Messages.
- Use NVFP4 attention KV and FP8 index KV with Qwen4. Start with full decode and piecewise prefill CUDA graphs and verify both capture sets before serving. Start the graph readiness timeout after weight verification and allow up to 18 minutes for a cold worker to become ready.
- Remove the legacy Python tokenizer integration. The Rust frontend loads Qwen4’s native `tiktoken.model` with riptoken as its preferred backend.
- Size gateway concurrency and admission from measured KV capacity at 204,800 tokens per active coding request. Raise the automatic GPU memory target to 97% and default Codex compaction to 229,376 tokens at the full context window.

## v0.2.1

- Default to 16 active requests, 32 admitted requests, 16 worker sequences, and a 4,096-token worker batch. Favor warm prompts and limit large prefill chunks.
- Size the automatic GPU KV cache against a 95% engine memory target with a conservative fallback. Set the default B200 placement score to 2.30 and Codex auto-compaction to 131,072 tokens.
- Reserve time for an acknowledged GPU checkpoint handoff. Retry failed session registration before acknowledging it, preserve export time with older drain settings, and retain shutdown notices during control reconnects.
- Profile image memory when sizing the automatic KV cache and use the conservative budget after a confirmed CUDA out-of-memory exit.
- Carry structured vLLM failures through the worker connection and return request IDs on inference responses for support and diagnostics.
- Clarify Inferic’s spot inference goals and supported clients in the README, with separate guides for operations and API use.
- Accept leading plain-text developer instructions on the Responses endpoint so Codex can send project instructions with its requests.
- Reject unsupported tool and conversation layouts before starting inference. Report nested Messages content errors by position and label context overflow in the format Claude Code recognizes.
- Fix the dashboard launch command for OpenCode 2. Open the full-screen client with Inferic selected by default and a private server that can read the launch key.
- Let Claude Code retry inline system messages using its documented fallback. Identify unsupported roles and content by their position on both Messages endpoints.
- Combine consecutive unnamed plain-text instructions at the start of Chat Completions requests so Qwen can render them.

## v0.2.0

- Fix GPU worker startup on Linux by giving the checkpoint patch enough context for strict GNU patch application.
- Keep vLLM's breakable CUDA graphs from silently disabling the compiled Qwen serving profile on NVIDIA workers.
- Include cached prompt token counts in Chat Completions usage when the engine reports them.
- Allow Qwen's GPU checkpoint blocks to use a separate Object Storage size limit so large hybrid-cache blocks can survive worker replacement.
- Include the attention blocks of completed sessions in shutdown snapshots and publish only cache layouts with every group represented.
- Let session cache uploads retry through the configured export window and show incomplete block transfers in the worker timeline.
- Report checkpoint progress against the full cache layout.
- Finish a shutdown handoff promptly when the inference engine is still starting.
- Rank default GPU offers using memory-bandwidth scores. Keep operator overrides.
- Use FP8 attention KV by default and account for its smaller footprint when sizing the model context.
- Save available vLLM compilation and FlashInfer autotune artifacts in private Object Storage. Fall back to QuickDecode if the compiled profile fails to start.
- Include Triton and Inductor kernel artifacts in the runtime cache when they are generated outside vLLM's model compile cache.
- Offer Low, Medium, and Extra High reasoning in the Codex model picker. Extra High remains the default.
- Save compatible KV for up to two recent sessions when a worker reaches its idle timeout or drains for planned migration.
- Add Claude Code and OpenCode launch commands underneath Codex on the signed-in dashboard. Serve Claude Code through Anthropic-compatible Messages and token counting.
- Show API URLs, including Claude Messages, in a separate dashboard card from the CLI commands. Each card uses three equal-height columns on wide screens. CLI boxes show the harness name above a scrollable preview and its Copy button.
- Move inference to a better-value spot GPU once the replacement is ready. Planned migration is enabled by default with a 20% score-per-dollar improvement threshold, configurable in Worker settings.
- Warm a GPU in the background when the generated Codex command starts. Workers warmed this way wait five minutes after readiness for a first request by default.
- Set daily and monthly UTC spending limits for managed GPU time. Inferic blocks new inference at either limit, lets active requests finish, and releases its workers before accepting requests again.
- Configure multiple signed HTTPS webhooks with independent subscriptions to spending, worker lifecycle, checkpoint, and inference health events. Deliveries retry in the background and survive gateway restarts.
- Add OpenAI-compatible Chat Completions with streaming and JSON replies that recover after worker interruptions. Copy the full endpoint URL from the signed-in dashboard.
- Retry loading benchmark evidence after transient failures and disable Older while the next benchmark page loads.
- Show estimated inference costs in dashboard metric tiles and display GPU memory, spot penalties, scores, and hourly prices in compact Offers rows.
- Add owner filtering, pagination, creation and expiration dates, estimated cost, and single or bulk revocation to Keys. Codex quick-start keys show their creation timestamp in the displayed name.
- Add filterable, paginated worker history with controls for status, GPU, region, preemption, and start date.
- Reorganize Settings by operator task, with dedicated GPU placement and Costs pages and save feedback on each editable card.
- Added a public homepage for signed-out visitors with an interactive explanation of spot GPUs and request recovery and a link to sign in.
- Redesigned the admin homepage with nine charts for user experience, GPU work, and operational risk, including first useful output, per-request decode speed, prefix cache hits, checkpoint lag, and rolling GPU cost per million output tokens. Worker, vLLM, Checkpointing, and Gateway cards summarize live state and activity across the selected range.
- Added **Settings → Inference** for the context window and Codex auto-compaction. Automatic KV cache sizing defaults to a 262,144-token window and compaction at 229,376 tokens.
- Report prompts that exceed vLLM’s context window as `context_length_exceeded` so Codex can recognize the limit and handle compaction.
- Added **Settings → Worker → Shutdown handoff** for drain time, GPU export time, upload concurrency, and checkpoint staging cache size. New workers default to 25 seconds to drain and 30 seconds to export.
- Preserve recurrent cache state near the end of prefill, stage cache blocks in RAM when available, and upload newly discovered blocks concurrently while export continues.
- Check Nebius operation history after a worker shutdown notice and show confirmed spot preemptions in worker history.
- Expand the GPU checkpoint timeline with cache discovery, group coverage, read and upload progress, manifest assembly, and gateway registration. Worker timelines show only top-level phases until their subphases are expanded.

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
