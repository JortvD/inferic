# Inferic

Run Codex against Qwen3.8-27B-FP8 on Nebius spot GPUs. Inferic runs the gateway and dashboard on your machine, starts a GPU worker when needed, and uses private Object Storage for checkpoints so interrupted requests can recover.

## Quick start

If someone already runs Inferic for you, open their Inferic URL, select **Sign in**, and skip to [Run Codex](#4-run-codex).

### 1. Create your gateway configuration

You’ll need Docker Compose and OpenSSL on the gateway host, a Nebius tenant with a GPU-capable project, and a public hostname that Nebius workers can reach over HTTPS. [Docker Compose installation](https://docs.docker.com/compose/install/)

Clone the release and create your configuration.

```bash
git clone --branch v0.2.0 https://github.com/JortvD/inferic.git
cd inferic
./setup.sh https://inferic.example.com
```

Replace the example hostname with yours. The script creates a private `.env` file with a dashboard password and configuration encryption key. It preserves any existing `.env`. You can also configure these values manually using [`.env.example`](.env.example).

### 2. Start the gateway and connect it to HTTPS

Start the gateway from the Inferic checkout. The first build can take several minutes.

```bash
docker compose up --build -d gateway
```

Route the public HTTPS URL in `INFERIC_ORIGIN` to the gateway at `http://127.0.0.1:8780`. Preserve the request host and path, allow WebSocket upgrades for `/worker/*`, and disable response buffering and caching for `/v1/*` and `/worker/*`. Route all paths if you enable the public dashboard.

Open [the local Inferic homepage](http://127.0.0.1:8781), select **Sign in**, and sign in as **inferic**. Use the value of `INFERIC_DASHBOARD_KEY` in `.env` as the password.

### 3. Connect Nebius

In the dashboard, open **Settings → Nebius** and follow the wizard.

1. Create or choose a service account. It needs to discover projects and subnets, manage VMs, disks, and spot policies in the selected projects, and create the checkpoint bucket in the storage project. [Nebius service accounts](https://docs.nebius.com/iam/service-accounts/manage)
2. Generate an authorized key in the wizard and upload its public key to the service account, or import an existing authorized-key credentials JSON. Enter a discovery project ID and select **Find my projects**. [Nebius authorized keys](https://docs.nebius.com/iam/service-accounts/authorized-keys)
3. Choose an Object Storage project and enter its access key ID and secret. The key needs read, write, delete, and bucket lifecycle read/write access. [Nebius Object Storage access keys](https://docs.nebius.com/iam/service-accounts/access-keys)
4. Set a maximum spot price per GPU hour. Select **Check gateway** to verify the HTTPS routes, then **Complete setup**. Inferic prepares the private checkpoint bucket.

### 4. Run Codex

1. Install the Codex CLI on the machine where you work. [Codex CLI installation](https://learn.chatgpt.com/docs/codex/cli)
2. On the Inferic dashboard, click **Copy** beside the Codex command below the inference URL.
3. Paste the command into Bash or Zsh in your project directory. It includes a fresh inference key and the full session configuration. The key expires after 30 days or 24 hours without an accepted inference request, whichever comes first.
4. Send a prompt. The first request starts a spot worker and downloads the model. Follow its progress on **Workers**.

To use the dashboard from other machines or invite users, set `INFERIC_PUBLIC_DASHBOARD=true` in `.env` and rerun `docker compose up -d gateway`. Create invitations under **Settings → Users** from the public dashboard. Each invite works once and expires in seven days.

### If setup gets stuck

- If **Check gateway** fails, verify DNS and HTTPS, check that `INFERIC_ORIGIN` matches the public URL, and confirm the proxy reaches the gateway. An unauthenticated request to `https://inferic.example.com/v1/models` should return HTTP 401. Use `docker compose logs gateway` to see gateway startup errors.
- If the dashboard shows **No eligible spot offers**, check **Offers** for the reason and review your GPU hourly cap and allowed regions under **Settings → GPU placement**.

## Update Inferic

See the [changelog](CHANGELOG.md) for what changed in each release.

Run the update from your existing Inferic checkout on the gateway host. Keep your `.env` and the existing Compose volume. The volume holds the gateway database and encrypted Nebius configuration. If you back up the volume, keep a copy of the configuration encryption key with the backup.

1. In the dashboard, select **Settings → Worker → Drain for restart** and wait for **Paused**. On older releases, use **Drain and pause**.
2. Replace `vX.Y.Z` with the release tag you want to install, then run these commands from the checkout.

   ```bash
   git fetch origin --tags &&
     git switch --detach vX.Y.Z &&
     docker compose up --build -d gateway
   ```

3. When the dashboard is back, sign in again. If you used **Drain and pause**, select **Settings → Worker → Allow launches**. Send a test prompt from Codex to verify the update.

## Daily use

| I want to… | Where to go |
| --- | --- |
| See whether a worker is serving or starting | **Dashboard** for live charts and spot offers, **Workers** for GPU details and startup progress |
| Stop the current worker | **Workers → Current worker → Stop worker**. Active requests may be interrupted. Pending demand or a warm schedule can launch a replacement. |
| Find past workers | **Workers → Worker history**. Filter by status, GPU, region, spot preemption, and UTC start date. |
| Tune automatic GPU swaps | **Settings → Worker → Planned migration**. Enabled by default with a 20% minimum score-per-dollar improvement. |
| Tune shutdown handoff | **Settings → Worker → Shutdown handoff**. New workers default to 25 seconds to drain, 30 seconds to export, 32 concurrent uploads, and an 8 GiB staging cache. Drain and export can total up to 55 seconds. |
| Diagnose a slow or interrupted request | **Requests** for timing across worker attempts and checkpoint activity |
| Keep a worker ready during office hours | **Settings → Worker → Warm schedule** |
| Change how long a worker warmed by Codex waits for its first prompt | **Settings → Worker → Startup warm timeout**. Defaults to five minutes after readiness. |
| Set price and placement rules | **Settings → GPU placement** for the GPU price cap, allowed regions, performance scores, and temporary offer penalties |
| Change how long a new GPU allocation can take | **Settings → Worker → Allocation timeout**. Defaults to 120 seconds. |
| Change how long a ready worker stays online without requests | **Settings → Worker → Idle timeout**. Defaults to 15 minutes. |
| Set the model context window and when Codex compacts | **Settings → Inference**. Automatic values use the worker KV cache budget. |
| Limit GPU spending | **Settings → Costs → GPU spending limits** |
| Send operational notifications | **Settings → Webhooks** |
| Improve cost estimates | **Settings → Costs → Cloud cost rates** for disk, object storage, and transfer rates |
| Manage credentials for a client | **Keys** to generate a key, check its usage and estimated cost, or select keys and choose **Revoke selected**. Administrators can filter by owner. |

Eligible spot offers are ranked by performance score per dollar. Each failed or preempted worker lowers its offer’s base score by 5% for 24 hours by default. Penalties add up and expire independently. Configure gateway admission and worker capacity under **Settings → Inference → Request capacity**.

Planned migration compares fresh spot quotes for the serving GPU and eligible replacements. A faster GPU can qualify at a higher hourly price. Inferic may pay for both GPUs briefly while the replacement starts and the old worker drains. New requests start reaching the replacement at readiness. Active streams can finish on the old worker, and unfinished requests use existing checkpoint recovery.

Before a planned restart, select **Settings → Worker → Drain for restart** and wait for **Paused**. Use **Drain and pause** to keep requests paused across restarts until you select **Allow launches**.

## GPU spending limits

Set either limit in **Settings → Costs → GPU spending limits**. Daily and monthly periods reset at midnight UTC at the start of the next day and month, respectively. Operators can leave either field blank to disable its limit. Estimates count recorded GPU allocation time, including idle time and shutdown, from the start of the current period. The dashboard identifies gaps in the estimate. Limits use known GPU spend and exclude disk, object storage, transfer, and other provider charges.

At either limit, Inferic rejects new inference with HTTP 503 and code `inferic_spending_limit`. It releases queued requests from the queue, lets requests already running on the worker finish, and stops managed GPU workers. Spend can exceed the limit while requests finish or Nebius releases resources. When both limits allow inference again and cleanup is complete, the next request or active warm schedule can start a worker. Manual pause continues to apply.

## Webhook notifications

Add a destination in **Settings → Webhooks**, enter a public HTTPS URL, select its events, and save the signing secret in the receiver. Each destination can be enabled independently. You can rotate its secret at any time. Disabling, deleting, or changing the URL discards pending deliveries for that destination.

Select spending warnings at 80%, limit hits, unblocking, changes to limits, or estimate coverage changes. Worker events include readiness, stop, confirmed spot interruption, exhausted provisioning attempts, unexpected loss, serving capacity and its recovery, and cleanup delayed for two minutes. Cleanup keeps retrying after an alert. Checkpoint events cover failed saves and restores that trigger fallback or fail a request. Aggregate inference health uses completed five-minute UTC windows with at least 20 eligible request outcomes. A 20% failure rate opens an incident, and two consecutive eligible windows below 10% close it. Client cancellations, invalid requests, and spending-limit rejections are excluded.

The gateway sends an HTTPS POST with a JSON body containing `version` (currently `1`), `id`, `type`, `timestamp` (UTC), and `data`. Incident and recovery events share `data.incident_id`. To verify delivery:

1. Read the Unix timestamp in seconds from `Inferic-Timestamp` and reject timestamps outside your replay tolerance.
2. Compute HMAC-SHA256 with the signing secret as literal UTF-8 bytes over the timestamp as sent, a period, and the raw body bytes. Compare `sha256=<hex digest>` to `Inferic-Signature` using a constant-time comparison.
3. Deduplicate using `Inferic-Event-Id`, which matches the body’s `id` and stays the same across retry attempts. Return a 2xx status after accepting the event.

Delivery runs concurrently across destinations with a five-second timeout per attempt. Connection errors, timeouts, HTTP 408, 429, and 5xx retry for up to 24 hours with backoff and applicable `Retry-After` headers. The gateway supports 32 destinations and queues up to 128 events per destination. Delivery status appears in Settings and queue overflow or expiry appears in gateway diagnostics.

## Persistent Codex profile

The dashboard’s copied Codex command calls `POST /v1/warm` with its API key using `curl` in the background. Codex opens immediately and can send a prompt while the worker is still starting. Once the first prompt is accepted, the standard idle timeout applies.

For repeated use or `codex exec`, copy [`inferic.config.toml`](deploy/inferic.config.toml) and [`inferic.models.json`](deploy/inferic.models.json) into your Codex configuration directory, normally `~/.codex`. In the profile, set `model_catalog_json` to the catalog’s absolute path and `base_url` to the inference URL from your dashboard.

With automatic KV cache sizing, Inferic defaults to a 262,144-token context and a 229,376-token Codex compaction threshold. A smaller manually configured KV cache can lower the automatic values. Copy a fresh command from the dashboard after saving changes. For a persistent profile, match the effective values shown under **Settings → Inference** and set both context fields in the copied model catalog to the configured context window.

Generate a named key under **Keys**, set it as `INFERIC_API_KEY` in the shell, and run `codex -p inferic` or `codex exec -p inferic "Describe this repository"`. Regular keys can opt into revocation after 24 hours of inactivity. Revoking a key prevents new requests and lets accepted requests finish.

Select **Low**, **Medium**, or **Extra High** in Codex’s `/model` picker. Existing persistent profiles can copy the updated model catalog to see these options. Extra High is Qwen’s default.

## Claude Code and OpenCode

Install Claude Code or OpenCode 2, sign in to the Inferic dashboard, and copy its launch command from below the Codex command. Each copy creates an Inferic key that expires after 30 days or 24 hours of inactivity. The Claude Code command runs Qwen through Inferic’s Anthropic-compatible `/v1/messages` and `/v1/messages/count_tokens` routes. OpenCode uses Inferic’s Chat Completions API.

The OpenCode 2 command starts the full-screen client with a private local OpenCode server for that launch. It selects Inferic as the default model for new sessions and reads the key from the launch environment.

## Benchmarks

Open **Settings → Benchmarks** while a worker is idle and ready. Simple and Deep runs target 30 and 120 minutes, respectively. A run reserves the worker and restores the original serving profile after testing. The run page offers JSON summaries, CSV comparisons, and compressed JSON Lines evidence.

The authenticated dashboard API uses `POST /api/benchmarks` with `{"mode":"simple"}` or `{"mode":"deep"}`. Use `GET /api/benchmarks` to list runs, `GET /api/benchmarks/{id}` for details, and `POST /api/benchmarks/{id}/cancel` to cancel a run. Read committed events from `GET /api/benchmarks/{id}/events?after=<cursor>&kind=<kind>` and advance to the returned `next_cursor`. Use `GET /api/benchmarks/{id}/export?format=evidence` to export a fixed evidence snapshot. The export also accepts `json` and `csv`.

## Chat Completions

Use an Inferic API key from **Keys** with model `inferic`. For an OpenAI SDK, copy **Inference base URL** (ending in `/v1`) into `base_url`. For a direct POST, copy **Chat Completions URL** from the signed-in dashboard.

```bash
curl -N "$INFERIC_CHAT_URL" \
  -H "Authorization: Bearer ${INFERIC_API_KEY}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"inferic","messages":[{"role":"user","content":"List three uses for a notebook."}],"stream":true,"stream_options":{"include_usage":true}}'
```

Omit `stream` for one JSON reply. Chat supports one choice, self-contained message history, function tools, inline images, JSON and JSON Schema output, and common generation controls. Send the tool result and prior assistant message in the next request when using tools. See `Inferic-Checkpoint-Policy` below to force GPU import or recomputation for testing.

Inferic resumes generation within the original request when a worker disappears. Allow enough time for a replacement GPU to start. Streaming requests receive keepalive comments while waiting. A closed client connection cancels Chat generation.

When upgrading, drain the gateway for restart and deploy the gateway with its matching worker build.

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

At the idle timeout or during planned migration, Inferic can save up to two recent sessions’ resident GPU state in the private checkpoint bucket. Exports share the configured handoff budget and are limited to 16 GiB per departing worker. Snapshots expire after 24 hours. Codex supplies its session metadata automatically. Other clients can send a stable `Inferic-Session-Id` along with the same API key on each turn. The replacement reuses compatible blocks when available and recomputes missing context.

Serving defaults to FP8 attention KV, compiled decode, and FlashInfer autotuning. Successful startup on a new runtime and GPU profile saves its compile and tuning cache to the installation’s bucket. A failed compiled startup falls back to QuickDecode. Explicit GPU score overrides and context settings continue to apply.

## Development

- Gateway and worker code live in [`crates/gateway`](crates/gateway) and [`crates/worker`](crates/worker). Nebius support is in [`crates/nebius`](crates/nebius), and provider interfaces are in [`crates/provider`](crates/provider).
- The worker uses a [patch against vLLM 0.34.0](crates/worker/vllm-checkpoints.patch) for token checkpoints and recovery in Responses and Chat Completions.
- `cargo test --workspace --locked` runs the Rust test suite. `cargo clippy --workspace --all-targets --locked -- -D warnings` checks the workspace.
- Dashboard routing lives in `web/src/app`. Feature screens live in `web/src/features`, shared UI in `web/src/components`, and reusable data hooks in `web/src/hooks`.
- Run `npm ci --prefix web` to install dashboard dependencies, `npm run check --prefix web` for strict TypeScript, ESLint, and Prettier, and `npm run build --prefix web` for the production bundle. Use `npm run format --prefix web` to apply the formatting rules.
- `cargo test --locked real_codex_exec_recovers_with_inline_image_input -- --ignored` runs the local Codex CLI with simulated workers.
- See the [live qualification checklist](deploy/qualification.md) for GPU and recovery checks.

## License

Inferic is licensed under the [Apache License 2.0](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md) for the vLLM patches and bundled tokenizer.
