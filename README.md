# Inferic

Inferic provides an OpenAI Responses endpoint for Codex and runs Qwen3.8-27B-FP8 on Nebius spot workers on demand. The worker writes in-flight checkpoints directly to private Object Storage. The Mac gateway holds the Codex stream open and retains the unacknowledged tail so a replacement can continue without repeating output. On shutdown notice, the outgoing worker can overlap briefly with its replacement and offer saved attention and recurrent state.

## Run the gateway

1. Copy `.env.example` to `.env`. Generate the configuration encryption key with `openssl rand -base64 32`. Keep the encryption key with any backup of the Compose volume.
2. Run `docker compose up --build -d gateway`. Compose builds the Mac-side gateway container and a Linux AMD64 worker binary.
3. Point the named Cloudflare Tunnel for `inferic.jortvd.com` at `http://127.0.0.1:8780` when running `cloudflared` on the Mac. For a remotely managed tunnel running in Compose, set `CLOUDFLARE_TUNNEL_TOKEN`, configure the origin as `http://gateway:8780`, and run `docker compose --profile tunnel up -d`. Use the named tunnel and bypass caching for `/v1/*` and `/worker/*`.
4. Open the dashboard at `http://127.0.0.1:8781` and follow **Set up Nebius**. The wizard guides you through creating a service account in the Nebius console, uploading an Inferic-generated public key there, and verifying project discovery. You can also connect with an existing authorized-key credentials JSON.

To serve the dashboard at `https://inferic.jortvd.com`, set `INFERIC_DASHBOARD_KEY` in `.env` to a separate password generated with `openssl rand -hex 32` and restart the gateway. Sign in with username `inferic` and that password. The same tunnel serves the dashboard, Codex, and the worker download and WebSocket routes. Workers use their own short-lived credentials.

The compute account needs permissions for project and subnet discovery, regional compute and spot-policy management, and bucket creation in the home project. Use an Object Storage key with list, read, write, delete, multipart, and lifecycle read/write permissions in the home project. The gateway keeps that key on the Mac and gives workers time-limited, object-specific request URLs. Nebius subnets need outbound HTTPS to the gateway and Object Storage. The CPU staging subnet also needs outbound HTTPS to Docker Hub, Hugging Face, and the Ubuntu package mirror.

Choose the Object Storage project and create an AWS-compatible access key in the Nebius console. Review the setup, check the public gateway routes, and set your maximum GPU hourly price. **Start artifact staging** creates or reuses a private Enhanced Throughput bucket and starts a temporary CPU VM when needed. The wizard shows model download and upload progress, manifest verification, and VM cleanup. If staging fails, **Retry artifact staging** uses the saved settings and reuses uploaded objects. The first Codex request selects an eligible H200, H100, or RTX PRO 6000 spot offer under the configured cap by performance score per dollar. Set scores in **Worker settings**. Each GPU defaults to 1, and equal value favors the higher score. Four simultaneous generations share the worker. Up to sixteen requests can wait in the queue.

Upgrading from Flash Next reuses the existing bucket and stages the 27B bundle under a new release prefix. Existing Flash Next artifacts remain in the bucket.

Use **Drain and pause** before shutting down Compose and wait until the dashboard shows **Paused**. This releases the GPU and leaves the staged bucket available for the next start. On restart, Inferic reconciles any previous VM, disk, and spot policy it still owns. Full transcripts expire after 24 hours. The dashboard exposes only timing and lifecycle data.

Open **Workers** in the dashboard to browse launch attempts, including released workers and failures. Each worker has a detail page with its GPU, project, launch quote, startup timings, and lifecycle log. Inferic starts recording this history on the first launch after the update.

Open **Benchmarks** when an inference worker is ready and idle. Simple and Deep target 30 and 120 minutes. A run reserves that VM, uses private vLLM, and restores the original profile before accepting Responses requests again. Engine restarts clear the warm prefix cache. Recommendations are informational and never change serving settings.

The run page links to the summary JSON, comparison CSV, and gzip-compressed JSON Lines evidence. The authenticated dashboard API uses `POST /api/benchmarks` with `{"mode":"simple"}` or `{"mode":"deep"}`, `GET /api/benchmarks?before=<cursor>`, `GET /api/benchmarks/{id}`, and `POST /api/benchmarks/{id}/cancel`. Read committed records at `GET /api/benchmarks/{id}/events?after=<cursor>&kind=<kind>` using the returned `next_cursor`. Export a fixed snapshot at `GET /api/benchmarks/{id}/export?format=evidence` or use `format=json` or `format=csv`. The evidence stream starts with the ranking schema and ends with an export marker. Interrupted runs retain committed records and flag a potentially missing worker tail.

## Configure Codex

Copy [inferic.config.toml](deploy/inferic.config.toml) and [inferic.models.json](deploy/inferic.models.json) to your Codex configuration directory, normally `~/.codex`. Set `model_catalog_json` in the profile to the absolute path of the catalog. Open **API keys** in the dashboard, generate a key for Codex, and copy it when it appears. Export it as `INFERIC_API_KEY` in the shell running Codex, then run `codex -p inferic` or `codex exec -p inferic "Describe this repository"`. The profile uses Codex's existing approval and sandbox settings.

Generate a separate named key for each person or client. Each key can have an expiry, be replaced, or be revoked. The dashboard shows accepted requests, completed and failed requests, output tokens, and when each key was last used for inference. The gateway stores only key hashes and display prefixes. Revocation rejects new requests immediately and allows accepted requests to finish.

When upgrading from the environment-configured key, generate a new key in the dashboard and update each client. The old gateway environment key is no longer accepted.

## Rust workspace

| Crate | Responsibility |
| --- | --- |
| `inferic-gateway` | Codex Responses API, dashboard, SQLite, worker connections, and worker lease recovery. Builds the `inferic` gateway executable. |
| `inferic-installer` | Provider setup, CPU staging coordination, worker bootstrap, and signed artifact access. |
| `inferic-worker` | Linux guest executable for artifact staging and vLLM inference. |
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

The gateway and worker are Rust. The worker stages a [patch against vLLM 0.34.0](worker/vllm-checkpoints.patch) to expose token checkpoints and restore its Responses parser. A replacement reconstructs the prompt and saved output prefix, uses a compatible GPU checkpoint when available, and samples the remaining suffix. Continuation depends on the original client connection surviving. The cold-start and replacement targets are three minutes and one minute respectively, measured to model output.

Before upgrading both images, drain active Codex requests. The gateway migration removes legacy response and prompt data from SQLite and retains request timings. Checkpoints are deleted on request completion, with a bucket expiry rule for crash leftovers.
