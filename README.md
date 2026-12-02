# Inferic

Inferic provides an OpenAI Responses endpoint for Codex and runs Qwen3.8-27B-FP8 on Nebius spot workers on demand. The worker writes in-flight checkpoints directly to private Object Storage. The Mac gateway holds the Codex stream open and retains the unacknowledged tail so a replacement can continue without repeating output. On shutdown notice, the outgoing worker can overlap briefly with its replacement and offer saved attention and recurrent state.

## Run the gateway

1. Copy `.env.example` to `.env`. Generate the configuration encryption key with `openssl rand -base64 32`. Keep the encryption key with any backup of the Compose volume. Generate the required dashboard password with `openssl rand -hex 32` and set `INFERIC_DASHBOARD_KEY`.
2. Run `docker compose up --build -d gateway`. Compose builds the Mac-side gateway container and a Linux AMD64 worker binary.
3. Point the named Cloudflare Tunnel for `inferic.jortvd.com` at `http://127.0.0.1:8780` when running `cloudflared` on the Mac. For a remotely managed tunnel running in Compose, set `CLOUDFLARE_TUNNEL_TOKEN`, configure the origin as `http://gateway:8780`, and run `docker compose --profile tunnel up -d`. Use the named tunnel and bypass caching for `/v1/*` and `/worker/*`.
4. Open the dashboard at `http://127.0.0.1:8781`, sign in as `inferic`, and open **Settings → Nebius**. The wizard guides you through creating a service account in the Nebius console, uploading an Inferic-generated public key there, and verifying project discovery. You can also connect with an existing authorized-key credentials JSON.

Set `INFERIC_PUBLIC_DASHBOARD=true` to serve the dashboard on the configured HTTPS origin. Existing remote installations must set this switch on upgrade. The same tunnel serves Codex and the worker download and WebSocket routes. Restarting the gateway signs users out. Existing inference API keys continue to work.

To onboard someone, open **Settings → Users**, create an invitation, and send them the signup link. Each link expires after seven days and can be used once. Generate links from a publicly accessible dashboard origin for recipients on other machines. Invited users can copy the inference URL, see timing history for their keys in **Requests**, and manage those keys in **Keys**. Disabling an account signs it out and revokes its keys for new requests.

The compute account needs permissions for project and subnet discovery, regional compute and spot-policy management, and bucket creation in the home project. Use an Object Storage key with read, write, delete, and lifecycle read/write permissions for the worker bootstrap and inference checkpoints. The gateway keeps the key on the Mac and issues time-limited, object-specific URLs. Worker subnets need outbound HTTPS to the gateway, Object Storage, Docker Hub, Hugging Face, and the Ubuntu package mirror.

**Complete setup** prepares the private checkpoint bucket. GPU workers download the pinned Qwen weights, configuration, and tokenizer directly from Hugging Face on cold startup. RAM-backed staging uses eight file jobs, up to 32 simultaneous connections, and up to 12 ranges per file. The worker verifies every file before vLLM loads the weights. If the RAM budget cannot fit the pinned snapshot, the worker reports the boot-disk fallback. Previously staged model objects are retained in the bucket.

The first Codex request selects an eligible B300, B200, H200, H100, or RTX PRO 6000 spot offer under the configured cap by performance score per dollar. Each failed or preempted worker subtracts 5% of its offer’s base score for 24 hours by default. Penalties add up to a maximum of 100% and expire individually. Set scores, penalty size and duration, the hourly GPU price cap, and allowed regions in **Settings → Worker**. The dashboard also lists excluded spot quotes with their eligibility reason. Each GPU defaults to 1, and equal value favors the higher score. The default gateway capacity is 160 active requests and 192 admitted requests, which leaves 32 queued slots at full load. The default worker has 160 vLLM sequence slots and an 8192-token batch budget. Set these limits and the worker KV cache budget in **Settings → Worker**. Gateway limits update when saved, and worker limits apply on the next launch. Actual parallel generation depends on the worker GPU and the combined context lengths that fit in its KV cache.

Enable **Warm schedule** in Worker Settings to keep one eligible spot worker warm on selected days. The default form uses weekdays from 08:00 to 18:00 in Europe/Amsterdam. Outside the window, active turns can finish and the idle timeout resumes. Manual pause overrides the schedule.

Use **Settings → Worker → Drain and pause** before shutting down Compose. Inferic stops accepting new requests and lets admitted requests finish. Wait until the dashboard shows **Paused** to confirm the GPU VM has stopped. The checkpoint bucket remains available for the next start. On restart, Inferic reconciles any previous VM, disk, and spot policy it still owns. Full transcripts expire after 24 hours. The dashboard exposes only timing and lifecycle data.

Open **Workers** in the dashboard to browse launch attempts, including released workers and failures. Each worker has a detail page with its GPU, project, launch quote, startup timings, and lifecycle log. Inferic starts recording this history on the first launch after the update.

Open **Settings → Benchmarks** when an inference worker is ready and idle. Simple and Deep target 30 and 120 minutes. A run reserves that VM, uses private vLLM, and restores the original profile before accepting Responses requests again. Engine restarts clear the warm prefix cache. Recommendations are informational and never change serving settings.

The run page links to the summary JSON, comparison CSV, and gzip-compressed JSON Lines evidence. The authenticated dashboard API uses `POST /api/benchmarks` with `{"mode":"simple"}` or `{"mode":"deep"}`, `GET /api/benchmarks?before=<cursor>`, `GET /api/benchmarks/{id}`, and `POST /api/benchmarks/{id}/cancel`. Read committed records at `GET /api/benchmarks/{id}/events?after=<cursor>&kind=<kind>` using the returned `next_cursor`. Export a fixed snapshot at `GET /api/benchmarks/{id}/export?format=evidence` or use `format=json` or `format=csv`. The evidence stream starts with the ranking schema and ends with an export marker. Interrupted runs retain committed records and flag a potentially missing worker tail.

## Configure Codex

Use **Copy** beside the Codex command on the dashboard to run Codex in a Bash or Zsh terminal with a one-time display of a new API key. The command uses the dashboard’s inference URL and supplies the provider and model configuration for that session. The key expires after 30 days or is revoked after 24 hours without an accepted inference request.

For a persistent profile, copy [inferic.config.toml](deploy/inferic.config.toml) and [inferic.models.json](deploy/inferic.models.json) to your Codex configuration directory, normally `~/.codex`. Set `model_catalog_json` in the profile to the absolute path of the catalog. Open **Keys**, generate a key for Codex, and copy it when it appears. Export it as `INFERIC_API_KEY` in the shell running Codex, then run `codex -p inferic` or `codex exec -p inferic "Describe this repository"`. The profile uses Codex's existing approval and sandbox settings.

Configure optional rates under **Settings → Worker → Cloud cost rates**. The cost dashboard combines recorded spot GPU time, boot disk time and checkpoint storage activity. It shares idle and unsuccessful work across completed turns for each UTC day, and keeps benchmark spend separate. Totals list missing rates and provider-side usage that the gateway has not measured.

Generate a separate named key for each person or client. Each key can have an expiry, be replaced, or be revoked. Regular keys can opt into revocation after 24 hours without an accepted inference request. The dashboard shows accepted requests, completed and failed requests, output tokens, and when each key was last used for inference. The gateway stores only key hashes and display prefixes. Revocation rejects new requests immediately and allows accepted requests to finish.

When upgrading from the environment-configured key, generate a new key in the dashboard and update each client. The old gateway environment key is no longer accepted.

## Rust workspace

| Crate | Responsibility |
| --- | --- |
| `inferic-gateway` | Codex Responses API, dashboard, SQLite, worker connections, and worker lease recovery. Builds the `inferic` gateway executable. |
| `inferic-installer` | Provider setup, CPU staging coordination, worker bootstrap, and signed artifact access. |
| `inferic-worker` | Linux guest executable for model download and vLLM inference. |
| `inferic-provider` | Provider and project interfaces, normalized spot offers, launch plans, and instance status. |
| `inferic-nebius` | Nebius authentication, tenant discovery, pricing, and compute and storage APIs. |
| `inferic-protocol` | Worker bootstrap config and gateway-to-worker messages. |
| `inferic-artifacts` | Release manifests, artifact validation, and Object Storage error decoding. |

To add a provider, implement `Provider` and `ComputeProject` in a separate adapter crate. The installer connects that adapter and configures the artifact endpoint. The gateway uses the same worker lifecycle, and the worker receives the same bootstrap config and signed artifact URLs.

## Verify

- `cargo test --workspace --locked` runs the local Rust test suite. The Nebius public-price test is opt-in.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` checks the workspace.
- `cargo test --locked real_codex_exec_recovers_with_inline_image_input -- --ignored` exercises a real local Codex CLI and two simulated worker connections.
- `npm ci --prefix web && npm run build --prefix web` builds and type-checks the dashboard.
- The [live qualification checklist](deploy/qualification.md) covers the named tunnel, real Codex, and Nebius timing and cross-region recovery.

The gateway and worker are Rust. The worker stages a [patch against vLLM 0.34.0](worker/vllm-checkpoints.patch) to expose token checkpoints and restore its Responses parser. A replacement reconstructs the prompt and saved output prefix, uses a compatible GPU checkpoint when available, and samples the remaining suffix. Opted-in clients can reconnect to the same response using the gateway's SSE replay. The cold-start and replacement targets are three minutes and one minute respectively, measured to model output.

### Reconnect an SSE client

Send `Inferic-Resume: true` on the Responses POST. Save the `Inferic-Response-Id` header and the SSE `id:` from each fully received event. If the connection ends, use the same API key to attach to the same response.

```bash
curl -N -H "Authorization: Bearer ${INFERIC_API_KEY}" \
  -H 'Content-Type: application/json' -H 'Inferic-Resume: true' \
  -D inferic-headers.txt https://inferic.jortvd.com/v1/responses \
  -d '{"model":"inferic","stream":true,"input":"List three uses for a notebook."}'
```

For example, after receiving all of event 4, reconnect with its cursor.

```bash
response_id=$(awk 'tolower($1) == "inferic-response-id:" {sub("\r$", "", $2); print $2}' inferic-headers.txt)
curl -N -H "Authorization: Bearer ${INFERIC_API_KEY}" -H 'Last-Event-ID: 4' \
  "https://inferic.jortvd.com/v1/responses/${response_id}/events"
```

The gateway keeps a detached turn running for up to two minutes and retains terminal events for ten minutes, within its replay buffer limits. The reconnect endpoint returns `409` while a subscriber is active, `410` if the cursor is older than the retained events, and `404` if the response is unavailable. Event IDs start at 1. Omit the cursor or use 0 to ask for the first event.

### Checkpoint policy

Set `Inferic-Checkpoint-Policy` to `auto`, `recompute`, or `import` on a Responses POST. Auto uses observations from the same GPU platform and model revision to compare predicted import and prefill times. The import override collects timing and cache reuse measurements for qualification. Failed or incompatible imports fall back to prefix recomputation.

Before upgrading both images, drain active Codex requests. The gateway migration removes legacy response and prompt data from SQLite and retains request timings. Checkpoints are deleted on request completion, with a bucket expiry rule for crash leftovers.
