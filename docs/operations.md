# Operate Inferic

Follow the [quick start](../README.md#quick-start) to deploy the gateway and connect Nebius.

## Troubleshoot setup

- If **Check gateway** fails, verify DNS and HTTPS, check that `INFERIC_ORIGIN` matches the public URL, and confirm the proxy reaches the gateway. An unauthenticated request to `https://inferic.example.com/v1/models` should return HTTP 401. Use `docker compose logs gateway` to see gateway startup errors.
- If the dashboard shows **No eligible spot offers**, check **Offers** for the reason and review your GPU hourly cap and allowed regions under **Settings → GPU placement**.

## Invite users

To use the dashboard from other machines or invite users, set `INFERIC_PUBLIC_DASHBOARD=true` in `.env` and rerun `docker compose up -d gateway`. Create invitations under **Settings → Users** from the public dashboard. Each invite works once and expires in seven days.

## Tune gateway replay memory

Under **Settings → Inference → Request capacity**, set **Replay memory (MiB)** for queued prompts and active request replay. The default is 512 MiB. The limit applies immediately to new allocations. If you lower it below current use, existing allocations drain as turns finish.

When an incoming prompt cannot fit, Inferic returns a retryable HTTP 429. If a running turn exhausts the remaining memory, it keeps streaming and its request timeline records that worker recovery is unavailable. The live dashboard shows replay usage, affected streams, and checkpoint PUT, GET, and DELETE attempts and outcomes. Compare PUT and DELETE attempts with the count of requests and worker shutdowns before and after the upgrade.

## Update Inferic

See the [changelog](../CHANGELOG.md) for what changed in each release.

Run the update from your existing Inferic checkout on the gateway host. Keep your `.env` and the existing Compose volume. The volume holds the gateway database and encrypted Nebius configuration. If you back up the volume, keep a copy of the configuration encryption key with the backup.

1. In the dashboard, select **Settings → Worker → Drain for restart** and wait for **Paused**. On older releases, use **Drain and pause**.
2. Replace `vX.Y.Z` with the release tag you want to install, then run these commands from the checkout.

   ```bash
   git fetch origin --tags &&
     git switch --detach vX.Y.Z &&
     docker compose up --build -d gateway
   ```

3. When the dashboard is back, sign in again. If you used **Drain and pause**, select **Settings → Worker → Allow launches**. Send a test prompt from your client to verify the update.

## Daily use

| I want to… | Where to go |
| --- | --- |
| See whether a worker is serving or starting | **Dashboard** for live charts and spot offers, **Workers** for GPU details and startup progress |
| Stop the current worker | **Workers → Current worker → Stop worker**. Active requests may be interrupted. Pending demand or a warm schedule can launch a replacement. |
| Find past workers | **Workers → Worker history**. Filter by status, GPU, region, spot preemption, and UTC start date. |
| Tune automatic GPU swaps | **Settings → Worker → Planned migration**. Enabled by default with a 20% minimum score-per-dollar improvement. |
| Tune shutdown handoff | **Settings → Worker → Shutdown handoff**. New workers default to 20 seconds to drain, 30 seconds to export, 32 concurrent uploads, and an 8 GiB staging cache. The worker reserves the final eight seconds for gateway registration. When saved settings request more than 50 seconds of drain and export, the worker shortens the drain first. |
| Diagnose a slow or interrupted request | **Requests** for gateway, startup, inference, and recovery timing by worker attempt |
| Keep a worker ready during office hours | **Settings → Worker → Warm schedule** |
| Change how long a worker warmed by Codex waits for its first prompt | **Settings → Worker → Startup warm timeout**. Defaults to five minutes after readiness. |
| Set price and placement rules | **Settings → GPU placement** for the GPU price cap, allowed regions, performance scores, and temporary offer penalties |
| Change how long a new GPU allocation can take | **Settings → Worker → Allocation timeout**. Defaults to 120 seconds. |
| Change how long a ready worker stays online without requests | **Settings → Worker → Idle timeout**. Defaults to 15 minutes. |
| Set the agent context window and when Codex compacts | **Settings → Inference**, which also shows the active worker’s resolved limit |
| Limit GPU spending | **Settings → Costs → GPU spending limits** |
| Send operational notifications | **Settings → Webhooks** |
| Improve cost estimates | **Settings → Costs → Cloud cost rates** for before-tax disk, object storage, and transfer rates and an optional tax percentage |
| Manage credentials for a client | **Keys** to generate a key, check its usage and estimated cost, or select keys and choose **Revoke selected**. Administrators can filter by owner. |

Eligible spot offers are ranked by performance score per dollar. Each failed or preempted worker lowers its offer’s base score by 5% for 24 hours by default. Penalties add up and expire independently. Configure gateway admission and worker capacity under **Settings → Inference → Request capacity**. Automatic request capacity reserves 20% of vLLM’s measured KV capacity and budgets 204,800 tokens per active coding request. The admission limit is five-thirds of the active limit, rounded up. While capacity is unknown, the gateway allows up to four active and seven admitted requests. Saved manual settings remain available. A worker KV cache setting of 0 lets vLLM size its pool against a 97% GPU memory target, with a conservative fixed-budget fallback. Codex auto-compaction defaults to 229,376 tokens with a 262,144-token context. Recopy the dashboard command or update a saved Codex profile to apply the new threshold.

Planned migration compares fresh spot quotes for the serving GPU and eligible replacements. A faster GPU can qualify at a higher hourly price. Inferic may pay for both GPUs briefly while the replacement starts and the old worker drains. New requests start reaching the replacement at readiness. Active streams can finish on the old worker, and unfinished requests resume from gateway memory, with GPU cache import when available.

Before a planned restart, select **Settings → Worker → Drain for restart** and wait for **Paused**. Use **Drain and pause** to keep requests paused across restarts until you select **Allow launches**.

The worker starts with `--max-model-len auto`. vLLM resolves the largest context supported by its available KV cache, up to 1,048,576 tokens. Settings shows the resolved worker limit next to the independent agent settings. Benchmarks pin each candidate to the worker’s serving limit and restore automatic context selection afterward.

On a request, select a timeline stage to see its duration, outcome, and worker. Use **Chronological steps** to reach closely spaced stages with the keyboard. vLLM queue and prefill durations are measured by the engine. Their placement on the gateway timeline is approximate. Historical requests show the evidence retained at the time.

## Cloud costs and GPU spending limits

In **Settings → Costs → Cloud cost rates**, enter before-tax unit rates and optionally set the tax percentage. A blank tax field shows before-tax estimates. Entering 0% explicitly marks estimates as tax-inclusive at a zero rate. The current rate applies to measured costs across all dates, including benchmark estimates. Provider quotes, offer comparisons, placement, and spot price caps use before-tax prices.

Set either limit in **Settings → Costs → GPU spending limits**. Saving the tax percentage reevaluates both current periods, including their 80% warnings and cutoffs. Daily and monthly periods reset at midnight UTC at the start of the next day and month, respectively. Operators can leave either field blank to disable its limit. Estimates count recorded GPU allocation time, including idle time and shutdown, from the start of the current period. The dashboard identifies gaps in the estimate. Limits use known GPU spend and exclude disk, object storage, transfer, and other provider charges.

At either limit, Inferic rejects new inference with HTTP 503 and code `inferic_spending_limit`. It releases queued requests from the queue, lets requests already running on the worker finish, and stops managed GPU workers. Spend can exceed the limit while requests finish or Nebius releases resources. When both limits allow inference again and cleanup is complete, the next request or active warm schedule can start a worker. Manual pause continues to apply.

## Webhook notifications

Add a destination in **Settings → Webhooks**, enter a public HTTPS URL, select its events, and save the signing secret in the receiver. Each destination can be enabled independently. You can rotate its secret at any time. Disabling, deleting, or changing the URL discards pending deliveries for that destination.

Select spending warnings at 80%, limit hits, unblocking, changes to limits, or estimate coverage changes. Worker events include readiness, stop, confirmed spot interruption, exhausted provisioning attempts, unexpected loss, serving capacity and its recovery, and cleanup delayed for two minutes. Cleanup keeps retrying after an alert. Checkpoint events cover failed saves and restores that trigger fallback or fail a request. Aggregate inference health uses completed five-minute UTC windows with at least 20 eligible request outcomes. A 20% failure rate opens an incident, and two consecutive eligible windows below 10% close it. Client cancellations, invalid requests, and spending-limit rejections are excluded.

The gateway sends an HTTPS POST with a JSON body containing `version` (currently `1`), `id`, `type`, `timestamp` (UTC), and `data`. Incident and recovery events share `data.incident_id`. Verify each delivery as follows.

1. Read the Unix timestamp in seconds from `Inferic-Timestamp` and reject timestamps outside your replay tolerance.
2. Compute HMAC-SHA256 with the signing secret as literal UTF-8 bytes over the timestamp as sent, a period, and the raw body bytes. Compare `sha256=<hex digest>` to `Inferic-Signature` using a constant-time comparison.
3. Deduplicate using `Inferic-Event-Id`, which matches the body’s `id` and stays the same across retry attempts. Return a 2xx status after accepting the event.

Delivery runs concurrently across destinations with a five-second timeout per attempt. Connection errors, timeouts, HTTP 408, 429, and 5xx retry for up to 24 hours with backoff and applicable `Retry-After` headers. The gateway supports 32 destinations and queues up to 128 events per destination. Delivery status appears in Settings and queue overflow or expiry appears in gateway diagnostics.

## Benchmarks

Open **Settings → Benchmarks** while a worker is idle and ready. Simple and Deep runs target 30 and 120 minutes, respectively. A run reserves the worker and restores the original serving profile after testing. The run page offers JSON summaries, CSV comparisons, and compressed JSON Lines evidence.

The authenticated dashboard API uses `POST /api/benchmarks` with `{"mode":"simple"}` or `{"mode":"deep"}`. Use `GET /api/benchmarks` to list runs, `GET /api/benchmarks/{id}` for details, and `POST /api/benchmarks/{id}/cancel` to cancel a run. Read committed events from `GET /api/benchmarks/{id}/events?after=<cursor>&kind=<kind>` and advance to the returned `next_cursor`. Use `GET /api/benchmarks/{id}/export?format=evidence` to export a fixed evidence snapshot. The export also accepts `json` and `csv`.
