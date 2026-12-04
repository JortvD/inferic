# Nebius qualification

Use the normal operator install form and the Codex profile supplied with the repository. Keep the gateway and named Cloudflare Tunnel running for the entire test. Run in a disposable checkout so Codex can make a small edit without affecting active work.

## Runtime patch preflight

Pull the AMD64 digest declared in `crates/artifacts/src/lib.rs`, then run `python3 deploy/check-vllm-patches.py` where Docker can run AMD64 containers and GNU patch 2.7 or later is available. The check copies the installed Python files out of the pinned image and applies the worker's patch stack with fuzz disabled. It runs without a GPU.

The Compose build builds a checksum-pinned Rust frontend from the Qwen4 vLLM source revision in `Dockerfile` and applies `crates/worker/vllm-rust-checkpoints.patch`. On the worker, vLLM launches that frontend over its local engine connection. During qualification, confirm the frontend serves Responses, Chat Completions, and Messages, including after process interruption.

## Connectivity

- Check that an unauthenticated `GET /v1/models` on the public hostname returns 401. Confirm that signed-out visitors see the homepage at `/` and that a protected page such as `/requests` redirects to sign-in and returns there after login. Confirm that `/api/status` returns 200 after signing in as an admin. The public dashboard should be unavailable by default. If you enable it, repeat the homepage and sign-in checks over HTTPS.
- Confirm setup prepares the private checkpoint bucket. On the first inference request, confirm the GPU worker connects through the public hostname and progresses through model download and verification.
- Run a Codex text prompt and an inline PNG prompt through the named tunnel. Ask Codex to read a local file and apply a small change. Confirm the edit happens once and the result is included in the next inference request. Use `/compact` from an interactive Codex session and confirm the session can continue.
- During a controlled worker outage, confirm that SSE heartbeat comments reach the client every ten seconds and the original stream stays open.

## Client compatibility without a GPU

- With Codex, Claude Code, OpenCode 2, and the OpenAI Python SDK installed, run `cargo test -p inferic-gateway --locked real_ -- --ignored`. Set `INFERIC_TEST_PYTHON` to the Python executable with the SDK installed if it differs from `python3`. These tests use a loopback gateway and mock worker for tool rounds, worker recovery, and client errors.
- Install the dashboard dependencies with `npm ci --prefix web`, then run `python3 tests/opencode_launch.py` on macOS or Linux with Node and OpenCode 2 on `PATH`. The test generates the dashboard command, starts the full-screen client on a pseudo-terminal, and verifies a streamed fixture reply.
- Set `INFERIC_QWEN_ENCODER` to the pinned model's `encoding_qwen4.py` and use Python 3.10 or later via `INFERIC_TEST_PYTHON`. Run `cargo test -p inferic-gateway --locked client_requests_render_with_pinned_qwen_encoder -- --ignored`. The check verifies the encoder digest from the artifact manifest and renders synthetic requests after gateway preparation, including a resumed tool round with a compaction summary.

## Placement and cold startup

- With no ready worker, verify that `/v1/models` advertises the configured agent context. Confirm that generated Codex settings use 262,144 context tokens and a 229,376-token compaction threshold by default, and verify a saved override.
- Cold-start the smallest supported GPU and a GPU with enough KV cache for the native window. Record the vLLM model endpoint, `/v1/models`, and the active worker limit in **Settings → Inference**. Verify that they agree and that the larger worker reaches 1,048,576 tokens. Test a request near each resolved limit, then restart vLLM and compare all three readings again. Repeat with a smaller explicit KV budget to exercise a KV-limited worker. Run a benchmark and verify that candidates share its resolved context and the restored engine uses automatic context.
- During a replacement on a smaller worker, confirm that a request exhausting its context reports a context error. Repeat with an explicit output cap reached before the worker’s context limit.
- Record the eligible offers before each launch and check the chosen hourly price against the dashboard. Confirm the GPU remains stopped before the first inference request and is deleted after the idle timeout.
- Run at least three cold starts with empty guest disks on each supported GPU family. Compare time to first output with the previous build in the same region and on the same preset. Repeat with the bucket in another region. Record placement and capacity waits separately.
- In Workers, compare **Download and verify model weights** and **Pull and unpack the pinned vLLM image**. These phases overlap. Record their combined wall time, the Docker preparation time, and whether the pull used the containerd Transfer Service. Compare the zstd image with eight concurrent unpacks against the previous gzip image on the same preset.
- Record the vLLM forward-pass, sampler, synchronization, weight-loading, and readiness timings. Compare sustained output throughput and the first long prompt after boot. Verify four in-flight requests and text, tool, and inline image responses on each GPU family. [vLLM 0.34 CUDA graph design](https://docs.vllm.ai/en/v0.34.0/design/cuda_graphs/)
- Verify over-cap and unavailable offers fall through to the next eligible project or produce a capacity wait. Let one capacity wait run to the request’s worker-wait deadline.
- On a B200 and the smallest eligible GPU, cold-start with automatic KV sizing, confirm the resolved cache capacity, and run text and image requests. On the B200, hold 16 concurrent long-context turns through a burst of cold prompts. Record aggregate output throughput, p95 time to first useful output, and stream gaps. Confirm an explicit KV budget still takes precedence.

## Tax and spending

- Compare measured GPU, disk, object storage, operation, and transfer charges with tax unset, at 0%, and at a fractional rate. Reopen an earlier period and verify that request, token, live, and benchmark estimates reflect the current rate. Confirm that missing usage remains visible and that spot quotes and placement still use before-tax values.
- Use measured GPU time to reach exactly 80% and 100% of daily and monthly limits after tax. Save a rate that crosses a threshold in the current period and verify warning or blocking behavior without waiting for another GPU allocation.

## Preemption and recovery

- While Codex is streaming, stop the active GPU VM from the Nebius console. Repeat before first output, mid-text, mid-reasoning, during streamed tool arguments, and with multiple turns in flight.
- Where multiple GPU types or regions qualify, arrange a price or capacity difference that causes the replacement to use a different GPU or region. Confirm the second worker reads the same manifest, the original Codex stream continues, and the client receives each text fragment or completed tool call once.
- Record at least three time-to-resume measurements using the dashboard’s recovery timing. Compare warm requests, cold starts, capacity waits, worker loss, GPU import and fallback, cancellation, and historical requests in the timeline. Check desktop and mobile layouts, zoom, fit, stage details, and keyboard selection in **Chronological steps**.

- Run the copied Codex command and wait for readiness before sending a prompt. Verify the default five-minute startup warm timeout, then repeat with a shorter custom timeout. Send a prompt on a separate run and verify the standard idle timeout takes over.
- With a worker serving requests, configure GPU scores so an eligible alternate offer clears the planned migration threshold. Verify that new requests continue to reach the original worker throughout replacement startup and move to the replacement at cutover. Confirm active streams finish or recover through checkpoint handoff, the migration appears in both workers’ history, and the original VM is released. Repeat with an unavailable replacement and verify the original worker continues serving.
- Exercise Nebius-managed preemption as well as a hard disconnect. Verify that the old and new workers overlap only during handoff, the replacement starts under the existing per-worker cap, and deletion of the old VM can retry independently. Verify the default 20-second drain and 30-second export windows, with eight seconds reserved for registration. Repeat with saved settings that request more than 50 seconds of drain and export, and confirm the worker shortens the drain to preserve export time. Confirm output continues during the drain and short requests can finish there. Compare Inferic's shutdown cause with the Nebius VM operation history for manual stops and preemptions.
- Complete and cancel ordinary requests while Object Storage is unavailable. Verify zero checkpoint operations, continuous streaming, and replay memory returning to baseline. Lower the replay memory limit and verify a retryable admission error and an active stream that continues after losing recovery eligibility. Verify recovery after a hard disconnect with Object Storage still unavailable.
- Check that idle shutdown publishes without uploading GPU cache. For an active shutdown, compare PUT and DELETE attempts and outcomes with the storage bill. Confirm that successful deletes are attempted once and abandoned objects expire.
- On the same GPU type, verify a long Qwen request produces files for both attention and recurrent groups and that the replacement actually reuses the imported prefix. Repeat with inline images and multiple active streams. Test cross-region import and a layout mismatch or interrupted export that must fall back to recomputation. Record export time, bytes, imported blocks, the vLLM `vllm:external_prefix_cache_hits_total` counter, and time from engine readiness to resumed output.

## Chat Completions

- Copy the inference base URL and full Chat Completions URL from the signed-in dashboard. Use the base URL in an OpenAI SDK and the full URL in a direct POST. Check both JSON and SSE replies with model `inferic`, including function-tool history, inline PNG input, and JSON Schema output.
- Interrupt generation before the first token, during text and reasoning, during tool arguments, inside a JSON value, and across a stop-string boundary. Confirm the original request continues with one stable completion ID, each delta appears once, usage includes the recovered token prefix once, and SSE ends with one `[DONE]`. Repeat recovery for a JSON reply and confirm the result parses.
- Exercise `Inferic-Checkpoint-Policy: import` and `recompute` with Chat, including an inline image. Verify external prefix-cache hits for compatible GPU state and successful fallback after an incompatible checkpoint. Check cleanup after completion and client cancellation.

## Cold-start changes in this build

- The pinned FP8 snapshot has 56.03 GiB of weights across 33 shards and the largest shard is 3.71 GiB. The AMD64 vLLM image is 9.03 GiB compressed. The worker starts the largest weight shard first and uses 32 MiB GET ranges. RAM-backed downloads can use up to 64 simultaneous Hugging Face connections. [Pinned Qwen snapshot](https://huggingface.co/Qwen/Qwen4-35B-A3B-FP8/tree/4d35041fcd017a5608bd83bb65388757919d029c) · [Nebius Object Storage performance](https://docs.nebius.com/object-storage/performance-cost-best-practices)
- A worker with enough available RAM keeps both weights and Docker layers on size-limited tmpfs mounts. It leaves 32 GiB available for the engine and other work at planning time. The worker prioritizes the weights if only one fits and reports boot-disk fallback in its startup history.
- After the text, tool, and image probes pass, check for **Reclaim staged model memory** and the freed byte count in Workers. The worker retains the shards if a vLLM process still holds an open file or mapping. The running Docker container continues to use its image layers.
- Workers download a checksum-pinned containerd release from GitHub and use its Transfer Service to pull the vLLM image from Docker Hub with eight concurrent unpacks. Docker uses the same image store and mounts the Inferic patches read-only. If the parallel store is unavailable, Docker can pull the same digest through its classic store. The gateway selects the new manifest on startup and each worker downloads the pinned files directly from Hugging Face. [Qwen4 vLLM recipe](https://recipes.vllm.ai/Qwen/Qwen4-35B-A3B)

## Checkpoint pressure measurements

The local acknowledgement fixture sends sixteen 1 MiB frames per stream at controlled acknowledgement latencies. It compares the current 4 MiB credit window with an 8 MiB candidate. These numbers measure simulated acknowledgement pressure on a paused Tokio clock.

| Streams | Acknowledgement delay | Credit wait at 4 MiB | Credit wait at 8 MiB | Peak credits in use |
| --- | ---: | ---: | ---: | --- |
| 1 | 1 ms | 3 ms | 1 ms | 4 / 8 MiB |
| 1 | 100 ms | 300 ms | 100 ms | 4 / 8 MiB |
| 1 | 5 s | 15 s | 5 s | 4 / 8 MiB |
| 4 | 1 ms | 12 ms | 4 ms | 16 / 32 MiB |
| 4 | 100 ms | 1.2 s | 0.4 s | 16 / 32 MiB |
| 4 | 5 s | 60 s | 20 s | 16 / 32 MiB |

Wait times sum across streams. Keep the 4 MiB acknowledgement window until long-generation measurements justify a change. Compare worker buffer peaks, gateway replay memory, shutdown upload time, and time to resumed output. Use `Inferic-Checkpoint-Policy: import` for import qualification and `recompute` for the matching comparison. Verify cached tokens and the external-prefix hit counter separately from transfer completion.
